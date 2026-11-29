//! TUI state and everything that changes it. Rendering lives in `view`.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use crossterm::event::{
    Event as TermEvent, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::{Position, Rect};
use ratatui::text::Line;
use serde_json::Value;
use sqwrt_core::SessionHandle;
use sqwrt_llm::{ContentBlock, Effort, Image, Message, Role, Tokens};
use sqwrt_mcp::{Mcp, Status};
use sqwrt_protocol::{ApprovalDecision, Event, EventKind, Mode, Op, SessionId};
use sqwrt_providers::{Discovered, ModelInfo, Store};
use tokio::sync::mpsc::UnboundedSender;

pub use sqwrt_tools::builtin::TodoStatus;

use super::dialog::{self, EffortPicker, Picker, Providers, Risk, Row, SessionPicker, SignIn, View};
use super::input::Input;
use super::mascot::{Clock, Fullness, Look, Mood, POKE_TICKS, Pace};
use crate::agent::{self, StoreResolver};
use crate::context::{Context, Scope};
use crate::hooks::HookRunner;
use crate::skills::Skill;
use crate::trail::{self, Kind};
use crate::providers::{
    client, fetch_models, id_from_url, remove_provider, save_account, save_new_provider, set_strategy,
};

/// The approval panel's buttons, left to right.
pub const APPROVAL_CHOICES: [ApprovalDecision; 3] =
    [ApprovalDecision::Approve, ApprovalDecision::ApproveForSession, ApprovalDecision::Deny];

pub const COMMANDS: [(&str, &str); 16] = [
    ("/model", "switch model"),
    ("/effort", "how hard the model thinks (ctrl+t)"),
    ("/providers", "add and manage providers"),
    ("/resume", "pick up a past session from this folder"),
    ("/clear", "start a fresh session"),
    ("/compact", "summarize the conversation to free context"),
    ("/expand", "show full tool output (ctrl+o)"),
    ("/help", "keys and commands"),
    ("/memory", "instructions and remembered facts"),
    ("/trail", "files the agent worked with and what failed"),
    ("/skills", "skills this folder can use"),
    ("/agents", "subagents the model can hand work to"),
    ("/mcp", "MCP servers and their tools"),
    ("/hooks", "commands run at points of the agent loop"),
    ("/rewind", "go back to before a prompt: conversation, files or both"),
    ("/quit", "exit"),
];

const TOAST_TTL: Duration = Duration::from_secs(4);
/// How old a provider's model list may get before it is fetched anew.
const MODELS_TTL: Duration = Duration::from_secs(24 * 60 * 60);
/// How long Sqwrtik stays happy or sad after a turn ends.
const MOOD_TTL: Duration = Duration::from_millis(2500);

/// Results of background work started by the UI.
pub enum Bg {
    Probed { result: Result<Discovered, String>, key: String, name: String },
    KeyChecked { provider: String, label: String, key: String, result: Result<(), String> },
    Refreshed { provider: String, result: Result<Vec<ModelInfo>, String> },
    /// A list that had gone stale was fetched anew, unasked.
    Listed { provider: String, models: Vec<ModelInfo> },
    /// The sign-in's browser link is ready.
    SignInUrl { url: String },
    /// A pasted address that did not work; the sign-in goes on.
    SignInBadPaste { error: String },
    SignedIn { result: Result<crate::signin::SignedIn, String> },
    /// One account (or, for None, every account) signed out; whether
    /// OpenAI confirmed it.
    SignedOut { provider: String, label: Option<String>, result: Result<bool, String> },
}

/// Something on screen the mouse can click, recorded by the view each frame.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Hit {
    /// A row of the open popup's list.
    Row(usize),
    /// A field of the open popup's form.
    Field(usize),
    Submit,
    Back,
    Close,
    /// A row of the command suggestions.
    Command(usize),
    Approve(ApprovalDecision),
    /// A tool card in the transcript, by entry index.
    Tool(usize),
    /// The model name in the status line.
    Model,
    /// The effort in the status line.
    Effort,
    /// Sqwrtik himself.
    Mascot,
    /// The permission mode in the status line.
    Mode,
    /// A server's row in the side panel, by index in `Mcp::servers()`.
    McpServer(usize),
    /// A side panel section's header, which folds it.
    Fold(Section),
}

/// Side panel sections that fold.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Section {
    Mcp,
    Todo,
}

pub struct Entry {
    pub kind: EntryKind,
    /// Bumped on every change; the view caches wrapped lines per revision.
    pub rev: u64,
}

/// A point `/rewind` can go back to.
#[derive(Clone)]
pub struct Mark {
    /// The core's name for it.
    pub id: u32,
    /// The prompt it stands before, as an index into the transcript; None
    /// for the files as the last rewind found them.
    pub entry: Option<usize>,
    /// What was typed, to show and to put back in the prompt.
    pub text: String,
    /// The project's files were saved with it.
    pub files: bool,
}

pub enum EntryKind {
    Welcome,
    User(String),
    Assistant(String),
    Tool {
        call_id: String,
        tool: String,
        input: Value,
        state: ToolState,
        output: String,
        open: bool,
        /// For a subagent's call: the `task` call it works for.
        owner: Option<String>,
    },
    Notice { text: String, level: Level },
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ToolState {
    AwaitingApproval,
    Running,
    Done { ok: bool },
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Info,
    Error,
}

pub struct Toast {
    pub text: String,
    pub level: Level,
    pub at: Instant,
}

pub enum Overlay {
    Models(Picker),
    Effort(EffortPicker),
    Providers(Providers),
    Sessions(SessionPicker),
    /// Remembered facts; the selected one and whether it awaits a second `d`.
    Memory { selected: usize, confirm: bool },
    /// The trail: files, then dead ends; the selected one and whether it
    /// awaits a second `d`.
    Trail { selected: usize, confirm: bool },
    /// The skills list; the selected row.
    Skills(usize),
    /// MCP servers; the selected row.
    Mcp(usize),
    /// Subagent definitions and the selected row.
    Agents(Vec<sqwrt_core::AgentDef>, usize),
    /// Hooks; the selected row.
    Hooks(usize),
    /// Points to go back to, newest first; the selected row.
    Rewind(usize),
    /// Keys and commands; the selected command row.
    Help(usize),
}


#[derive(Default)]
pub struct Cached {
    pub rev: u64,
    pub width: usize,
    pub expand: bool,
    pub lines: Vec<Line<'static>>,
}

pub struct App {
    pub store: Store,
    resolver: Arc<StoreResolver>,
    pub cwd: PathBuf,
    pub model: Option<String>,
    /// The effort the session's requests go out with; None is the model's default.
    pub effort: Option<Effort>,
    /// The pool account that answered last.
    account: Option<String>,
    /// What the status line says pays: plan and account, for sign-ins.
    plan: Option<String>,
    session: Option<SessionHandle>,
    events_tx: UnboundedSender<Event>,
    bg_tx: UnboundedSender<Bg>,

    pub entries: Vec<Entry>,
    pub cache: Vec<Cached>,
    pub input: Input,
    pub overlay: Option<Overlay>,
    pub toast: Option<Toast>,

    pub turns_pending: usize,
    pub turn_started: Option<Instant>,
    /// Happy or sad for a moment after a turn ends.
    mood_flash: Option<(Mood, Instant)>,
    /// The mood Sqwrtik is in and the tick it began, for his animations.
    mood_start: (Mood, usize),
    /// The tick he was last clicked.
    poked_at: Option<usize>,

    /// Visual lines scrolled up from the bottom; 0 follows new output.
    pub scroll: usize,
    pub expand_tools: bool,
    pub tick: usize,
    pub quit: bool,

    pub has_providers: bool,
    /// Skills visible from this folder, for `/name` and the skills popup.
    pub skills: Vec<Skill>,
    /// MCP servers of this folder, shared by every session.
    pub mcp: Arc<Mcp>,
    /// Hooks of this folder, shared by every session.
    pub hooks: Arc<HookRunner>,
    /// The sandbox commands run in, or why there is none.
    pub sandbox: Result<Arc<sqwrt_tools::Sandbox>, crate::sandbox::Off>,
    /// Failed servers already reported, so each failure is told once.
    mcp_failed: Vec<String>,
    /// How tool calls get permission; shift+tab cycles it.
    pub mode: Mode,
    /// Started with --yolo, so bypass is one of the modes.
    pub yolo: bool,
    /// Why the pending approval was asked for (auto mode's rules).
    pub approval_reason: Option<String>,
    /// The highlighted button of the approval panel.
    pub approval_choice: usize,
    /// The highlighted row of the command suggestions.
    pub command_choice: usize,
    /// A ChatGPT sign-in in flight and where a pasted address goes.
    sign_in: Option<(tokio::task::JoinHandle<()>, UnboundedSender<String>)>,
    /// Running subagents: their session and the `task` call they work for.
    children: std::collections::HashMap<SessionId, String>,
    /// Context use of the last response: tokens used, window.
    pub context: Option<(u64, u64)>,
    /// What the last response said is left of the account's rate limit.
    pub limits: Option<sqwrt_protocol::Limits>,
    /// Tokens the session and its subagents have taken since it started,
    /// summaries included; `/clear` and `/resume` start it over.
    pub spent: Tokens,
    /// Pictures waiting to go with the next prompt, with what to call them.
    pub attachments: Vec<(String, Image)>,
    /// What `spent` cost in USD, when the models' lists gave prices; each
    /// response is priced at the model it came from.
    pub cost: Option<f64>,
    /// Clickable areas of the last frame, topmost last.
    pub hits: Vec<(Rect, Hit)>,
    /// Where the open popup was drawn.
    pub popup: Option<Rect>,
    /// Where the transcript was drawn and the text of its rows, for selecting.
    pub transcript: (Rect, Vec<String>),
    /// Text being selected with the mouse in the transcript.
    pub selection: Option<Selection>,
    /// A click in the transcript waits for the release: a drag selects instead.
    pending_click: Option<Hit>,
    /// What the last selection copied.
    pub copied: Option<String>,
    /// The side panel as ctrl+b last set it for this run; None follows the
    /// terminal's width.
    pub side: Option<bool>,
    /// Side panel sections folded by a click on their header.
    pub folded: Vec<Section>,
    /// The session's points to go back to, oldest first.
    pub marks: Vec<Mark>,
    /// Where this session's own prompts begin in the transcript: past the
    /// welcome, and past what a resume replayed.
    marks_from: usize,
    /// The terminal's width at the last frame.
    pub width: u16,
    /// When the current session began, for its title until the first prompt.
    pub started: SystemTime,
}

impl App {
    pub fn new(
        store: Store,
        model: Option<String>,
        yolo: bool,
        events_tx: UnboundedSender<Event>,
        bg_tx: UnboundedSender<Bg>,
    ) -> anyhow::Result<Self> {
        let resolver = Arc::new(StoreResolver::new(store.clone()));
        let cwd = std::env::current_dir()?;
        let hooks = agent::hooks(&store, &cwd);
        // Tests run without one: the probe would start the test binary.
        let sandbox = if cfg!(test) { Err(crate::sandbox::Off::Disabled) } else { agent::sandbox(&store, &cwd) };
        let mcp = agent::mcp(&store, &cwd, sandbox.as_deref().ok());
        let input = Input::with_history(store.dir().join("history.jsonl"));
        let mut app = Self {
            store,
            resolver,
            cwd,
            model: None,
            effort: None,
            account: None,
            plan: None,
            session: None,
            events_tx,
            bg_tx,
            entries: vec![Entry { kind: EntryKind::Welcome, rev: 0 }],
            cache: Vec::new(),
            input,
            overlay: None,
            toast: None,
            turns_pending: 0,
            turn_started: None,
            mood_flash: None,
            mood_start: (Mood::Idle, 0),
            poked_at: None,
            scroll: 0,
            expand_tools: false,
            tick: 0,
            quit: false,
            has_providers: false,
            skills: Vec::new(),
            mcp,
            hooks,
            sandbox,
            mcp_failed: Vec::new(),
            mode: if yolo { Mode::Bypass } else { Mode::Default },
            yolo,
            approval_reason: None,
            approval_choice: 0,
            command_choice: 0,
            hits: Vec::new(),
            popup: None,
            transcript: (Rect::default(), Vec::new()),
            selection: None,
            pending_click: None,
            copied: None,
            context: None,
            spent: Tokens::default(),
            limits: None,
            attachments: Vec::new(),
            cost: None,
            children: Default::default(),
            sign_in: None,
            side: None,
            folded: Vec::new(),
            marks: Vec::new(),
            marks_from: 1,
            width: 0,
            started: SystemTime::now(),
        };

        app.skills = crate::skills::discover(app.store.dir(), &app.cwd);
        let waiting = match (app.hooks.untrusted(), app.mcp.untrusted()) {
            (true, true) => Some("this project has hooks and MCP servers — /hooks and /mcp to review and turn them on"),
            (true, false) => Some("this project has hooks — /hooks to review and turn them on"),
            (false, true) => Some("this project has MCP servers — /mcp to review and turn them on"),
            (false, false) => None,
        };
        if let Some(text) = waiting {
            app.toast(text, Level::Info);
        }
        let config = app.store.load_config()?;
        app.has_providers = !config.providers.is_empty();
        if app.has_providers {
            match model.or(config.default_model) {
                Some(m) => {
                    app.start_session(&m);
                }
                None => app.open_models(),
            }
        }
        Ok(app)
    }

    fn shared(&self) -> agent::Shared {
        agent::Shared { mcp: self.mcp.clone(), hooks: self.hooks.clone(), sandbox: self.sandbox.clone().ok() }
    }

    #[cfg(test)]
    pub fn session_id(&self) -> Option<SessionId> {
        self.session.as_ref().map(|s| s.id)
    }

    pub fn busy(&self) -> bool {
        self.turns_pending > 0
    }

    pub fn awaiting_approval(&self) -> Option<usize> {
        self.entries.iter().position(|e| {
            matches!(e.kind, EntryKind::Tool { state: ToolState::AwaitingApproval, .. })
        })
    }

    pub fn running_tool(&self) -> Option<&str> {
        self.entries.iter().rev().find_map(|e| match &e.kind {
            EntryKind::Tool { tool, state: ToolState::Running, .. } => Some(tool.as_str()),
            _ => None,
        })
    }

    pub fn approval(&self) -> Option<(&str, &Value)> {
        self.awaiting_approval().and_then(|i| match &self.entries[i].kind {
            EntryKind::Tool { tool, input, .. } => Some((tool.as_str(), input)),
            _ => None,
        })
    }

    pub fn mood(&self) -> Mood {
        if self.awaiting_approval().is_some() {
            Mood::Asking
        } else if self.running_tool().is_some() {
            Mood::Working
        } else if self.busy() {
            Mood::Thinking
        } else {
            match self.mood_flash {
                Some((mood, at)) if at.elapsed() < MOOD_TTL => mood,
                _ => Mood::Idle,
            }
        }
    }

    /// What Sqwrtik shows besides his mood.
    pub fn look(&self) -> Look {
        let pace = match self.effort {
            Some(Effort::Low) => Pace::Relaxed,
            Some(Effort::XHigh | Effort::Max) => Pace::Hard,
            _ => Pace::Normal,
        };
        Look { fullness: Fullness::of(self.context), pace, drops: self.subagents_running() }
    }

    /// Subagents whose task has not finished yet.
    pub fn subagents_running(&self) -> usize {
        self.children.values().filter(|task| !self.task_card(task).0).count()
    }

    /// The session's title: its first prompt, once there is one.
    pub fn title(&self) -> Option<&str> {
        self.entries.iter().find_map(|e| match &e.kind {
            EntryKind::User(text) => text.lines().find(|l| !l.trim().is_empty()).map(str::trim),
            _ => None,
        })
    }

    /// Show or hide the side panel for the rest of the run.
    fn toggle_side(&mut self) {
        let show = !super::side::shown(self.side, self.width);
        self.side = Some(show);
        if show && !super::side::shown(self.side, self.width) {
            self.toast("too narrow for the side panel", Level::Info);
        }
    }

    fn fold(&mut self, section: Section) {
        match self.folded.iter().position(|s| *s == section) {
            Some(i) => {
                self.folded.remove(i);
            }
            None => self.folded.push(section),
        }
    }

    fn flash(&mut self, mood: Mood) {
        self.mood_flash = Some((mood, Instant::now()));
        self.mood_start = (mood, self.tick);
    }

    /// Where Sqwrtik's animations are.
    pub fn mascot_clock(&self) -> Clock {
        let (mood, start) = self.mood_start;
        let since = if mood == self.mood() { self.tick.wrapping_sub(start) } else { 0 };
        let poked = self.poked_at.map(|p| self.tick.wrapping_sub(p)).filter(|p| *p < POKE_TICKS);
        Clock { tick: self.tick, since, poked }
    }

    pub fn toast(&mut self, text: impl Into<String>, level: Level) {
        self.toast = Some(Toast { text: text.into(), level, at: Instant::now() });
    }

    /// Sqwrtik is always alive, so every tick redraws; ratatui only sends the cells that changed.
    pub fn on_tick(&mut self) -> bool {
        self.tick = self.tick.wrapping_add(1);
        let mood = self.mood();
        if mood != self.mood_start.0 {
            self.mood_start = (mood, self.tick);
        }
        if self.toast.as_ref().is_some_and(|t| t.at.elapsed() > TOAST_TTL) {
            self.toast = None;
        }
        self.report_mcp_failures();
        true
    }

    fn push(&mut self, kind: EntryKind) {
        self.entries.push(Entry { kind, rev: 0 });
    }

    fn notice(&mut self, text: impl Into<String>, level: Level) {
        self.push(EntryKind::Notice { text: text.into(), level });
    }

    /// A notice that is not repeated when it is already the last thing shown.
    fn nudge(&mut self, text: &str) {
        let repeated = matches!(self.entries.last(), Some(Entry { kind: EntryKind::Notice { text: t, .. }, .. }) if t == text);
        if !repeated {
            self.notice(text, Level::Info);
        }
        self.scroll = 0;
    }

    /// The main session's card for `call_id`.
    fn tool_entry(&mut self, call_id: &str) -> Option<&mut Entry> {
        self.owned_entry(None, call_id)
    }

    /// A card by its call id, among the main session's (`owner` None) or one
    /// subagent's; ids are only unique within one session.
    fn owned_entry(&mut self, owner: Option<&str>, call_id: &str) -> Option<&mut Entry> {
        self.entries.iter_mut().rev().find(|e| {
            matches!(&e.kind, EntryKind::Tool { call_id: id, owner: o, .. } if id == call_id && o.as_deref() == owner)
        })
    }

    /// Add a card: the main session's at the end, a subagent's right under
    /// its task's card and the subagent's earlier cards.
    fn place(&mut self, kind: EntryKind) {
        let owner = match &kind {
            EntryKind::Tool { owner: Some(o), .. } => o.clone(),
            _ => return self.push(kind),
        };
        let belongs = |e: &Entry| match &e.kind {
            EntryKind::Tool { owner: Some(o), .. } => *o == owner,
            EntryKind::Tool { call_id, owner: None, .. } => *call_id == owner,
            _ => false,
        };
        match self.entries.iter().rposition(belongs) {
            Some(i) => {
                self.entries.insert(i + 1, Entry { kind, rev: 0 });
                // The view's cache lines up with the entries by index.
                if self.cache.len() > i + 1 {
                    self.cache.insert(i + 1, Cached::default());
                }
            }
            None => self.push(kind),
        }
    }

    /// Whether `task`'s card has finished and whether it is open.
    pub fn task_card(&self, task: &str) -> (bool, bool) {
        self.entries
            .iter()
            .find_map(|e| match &e.kind {
                EntryKind::Tool { call_id, owner: None, state, open, .. } if call_id == task => {
                    Some((matches!(state, ToolState::Done { .. }), *open))
                }
                _ => None,
            })
            .unwrap_or((true, false))
    }

    /// The main session's task list, as its latest `todo_write` set it; for
    /// a panel that keeps it in view.
    /// Count a response's tokens, and their price when the model has one.
    fn add_spent(&mut self, tokens: Tokens) {
        self.spent += tokens;
        let price = self.model.as_deref().and_then(|m| self.store.load_config().ok()?.price(m));
        if let Some(p) = price {
            *self.cost.get_or_insert(0.0) += p.usd(&tokens);
        }
    }

    pub fn todos(&self) -> Vec<(String, TodoStatus)> {
        self.entries
            .iter()
            .rev()
            .find_map(|e| match &e.kind {
                EntryKind::Tool { tool, input, owner: None, state, .. }
                    if tool == "todo_write" && *state != (ToolState::Done { ok: false }) =>
                {
                    sqwrt_tools::builtin::todos(input)
                }
                _ => None,
            })
            .map(|list| list.into_iter().map(|t| (t.content, t.status)).collect())
            .unwrap_or_default()
    }

    /// How many calls the subagent of `task` has made.
    pub fn subagent_calls(&self, task: &str) -> usize {
        self.entries.iter().filter(|e| matches!(&e.kind, EntryKind::Tool { owner: Some(o), .. } if o == task)).count()
    }

    /// Cards of the subagent working for `task`, re-drawn when the task's
    /// card opens, closes or finishes.
    fn touch_owned(&mut self, task: &str) {
        for e in &mut self.entries {
            if matches!(&e.kind, EntryKind::Tool { owner: Some(o), .. } if o == task) {
                e.rev += 1;
            }
        }
    }

    /// Approval requests and tool calls, from the main session (`owner`
    /// None) or a subagent.
    fn tool_event(&mut self, owner: Option<String>, kind: EventKind) {
        match kind {
            EventKind::ApprovalRequest { call_id, tool, input, reason } => {
                self.approval_choice = 0;
                self.approval_reason = reason;
                self.place(EntryKind::Tool {
                    call_id,
                    tool,
                    input,
                    state: ToolState::AwaitingApproval,
                    output: String::new(),
                    open: false,
                    owner,
                })
            }
            EventKind::ToolCallBegin { call_id, tool, input } => match self.owned_entry(owner.as_deref(), &call_id) {
                Some(Entry { kind: EntryKind::Tool { state, .. }, rev }) => {
                    *state = ToolState::Running;
                    *rev += 1;
                }
                _ => self.place(EntryKind::Tool {
                    call_id,
                    tool,
                    input,
                    state: ToolState::Running,
                    output: String::new(),
                    open: false,
                    owner,
                }),
            },
            EventKind::ToolCallEnd { call_id, output: out, is_error } => {
                match self.owned_entry(owner.as_deref(), &call_id) {
                    Some(Entry { kind: EntryKind::Tool { state, output, .. }, rev }) => {
                        *state = ToolState::Done { ok: !is_error };
                        *output = out;
                        *rev += 1;
                    }
                    _ => self.place(EntryKind::Tool {
                        call_id: call_id.clone(),
                        tool: "tool".into(),
                        input: Value::Null,
                        state: ToolState::Done { ok: !is_error },
                        output: out,
                        open: false,
                        owner: owner.clone(),
                    }),
                }
                if owner.is_none() {
                    self.touch_owned(&call_id);
                }
            }
            _ => {}
        }
    }

    /// Events of a subagent: its tool calls show under its task's card,
    /// hook notes and errors as notices; its text is only for its report.
    fn on_child_event(&mut self, task: String, kind: EventKind) {
        match kind {
            k @ (EventKind::ApprovalRequest { .. } | EventKind::ToolCallBegin { .. } | EventKind::ToolCallEnd { .. }) => {
                self.tool_event(Some(task), k)
            }
            EventKind::HookNote { event, text, is_error } => {
                self.notice(format!("{event} hook: {text}"), if is_error { Level::Error } else { Level::Info })
            }
            EventKind::Error { message } => self.notice(message, Level::Error),
            EventKind::Tokens { input, output, cache_read, cache_write } => {
                self.add_spent(Tokens { input, output, cache_read, cache_write })
            }
            _ => {}
        }
    }

    // ── sessions ────────────────────────────────────────────────────────

    fn start_session(&mut self, model_ref: &str) -> bool {
        match agent::build(self.resolver.clone(), &self.shared(), model_ref, self.cwd.clone()) {
            Ok(mut agent) => {
                agent.mode = self.mode;
                self.effort = agent.effort;
                self.session = Some(agent.spawn(self.events_tx.clone(), None));
                self.model = Some(model_ref.to_owned());
                self.account = None;
                self.refresh_plan();
                true
            }
            Err(e) => {
                self.notice(format!("{e:#}"), Level::Error);
                false
            }
        }
    }

    fn new_session(&mut self) {
        self.session = None; // dropping the handle ends the old session
        self.started = SystemTime::now();
        self.entries.truncate(1);
        self.marks.clear();
        self.marks_from = 1;
        self.context = None;
        self.spent = Tokens::default();
        self.limits = None;
        self.cost = None;
        self.cache.clear();
        self.turns_pending = 0;
        self.turn_started = None;
        self.scroll = 0;
        if let Some(model) = self.model.clone() {
            self.start_session(&model);
        }
    }

    fn send(&mut self, op: Op) {
        if let Some(s) = &self.session {
            let _ = s.ops.send(op);
        }
    }

    /// Stop the turn that is running, as esc does.
    pub fn interrupt(&mut self) {
        if self.busy() {
            self.send(Op::Interrupt);
            self.toast("interrupted by `sqwrt stop`", Level::Info);
        }
    }

    fn select_model(&mut self, model_ref: String) {
        if let Err(e) = self.save_default(&model_ref) {
            self.toast(format!("could not save default model: {e:#}"), Level::Error);
        }
        if self.session.is_some() {
            if let Some(note) = self.switch_note(&model_ref) {
                self.notice(note, Level::Info);
            }
            self.send(Op::SetModel { model: model_ref });
        } else if self.start_session(&model_ref) {
            self.toast(format!("model → {model_ref}"), Level::Info);
        }
    }

    /// What changing to `model_ref` in the middle of a conversation costs,
    /// for the transcript; None when nothing was said yet or it is the
    /// model already in use.
    fn switch_note(&self, model_ref: &str) -> Option<String> {
        let (used, _) = self.context.filter(|(used, _)| *used > 0)?;
        if self.model.as_deref() == Some(model_ref) {
            return None;
        }
        let mut note = format!(
            "switching to {model_ref}: it reads the conversation so far (~{} tokens) anew, at full price, since \
             nothing of it is in its prompt cache, and the reasoning the earlier model kept is not passed on.",
            super::side::tokens(used)
        );
        // The same limit the session compacts at, for a reply of the usual size.
        let window = self.store.load_config().ok().and_then(|c| c.context_window(model_ref));
        if window.is_some_and(|w| used > w / 5 * 4) {
            note.push_str(" It is more than the new model's context holds, so it will be compacted first.");
        }
        Some(note)
    }

    fn save_default(&self, model_ref: &str) -> anyhow::Result<()> {
        let mut config = self.store.load_config()?;
        config.default_model = Some(model_ref.to_owned());
        self.store.save_config(&config)
    }

    // ── core events ─────────────────────────────────────────────────────

    pub fn on_event(&mut self, ev: Event) {
        if self.session.as_ref().map(|s| s.id) != Some(ev.session) {
            if let EventKind::SessionStarted { parent: Some(p), call_id: Some(task) } = &ev.kind
                && self.session.as_ref().is_some_and(|s| s.id == *p)
            {
                self.children.insert(ev.session, task.clone());
            }
            if let Some(task) = self.children.get(&ev.session).cloned() {
                self.on_child_event(task, ev.kind);
            }
            return; // or a session we already dropped
        }
        match ev.kind {
            EventKind::SessionStarted { .. } => {}
            EventKind::TextDelta { text } => match self.entries.last_mut() {
                Some(Entry { kind: EntryKind::Assistant(buf), rev }) => {
                    buf.push_str(&text);
                    *rev += 1;
                }
                _ => self.push(EntryKind::Assistant(text)),
            },
            k @ (EventKind::ApprovalRequest { .. } | EventKind::ToolCallBegin { .. } | EventKind::ToolCallEnd { .. }) => {
                self.tool_event(None, k)
            }
            EventKind::TurnComplete => {
                // A Google account's plan is looked up on its first request.
                self.refresh_plan();
                self.turn_finished();
                self.flash(Mood::Happy);
            }
            EventKind::TurnAborted { reason } => {
                self.turn_finished();
                // Say why the turn ended: the user, or what went wrong.
                if reason == "interrupted" {
                    self.notice("■ canceled by user", Level::Info);
                } else {
                    self.flash(Mood::Sad);
                    self.notice(format!("■ stopped · {reason}"), Level::Error);
                }
            }
            EventKind::ModeChanged { mode } => self.mode = mode,
            EventKind::EffortChanged { effort } => self.effort = effort,
            EventKind::AccountUsed { account } => {
                self.account = Some(account);
                // Another account has limits of its own.
                self.limits = None;
                self.refresh_plan();
            }
            EventKind::Limits(limits) => self.limits = Some(limits),
            EventKind::Usage { used, window } => self.context = Some((used, window)),
            EventKind::Tokens { input, output, cache_read, cache_write } => {
                self.add_spent(Tokens { input, output, cache_read, cache_write })
            }
            EventKind::Retrying { attempt, of, reason } => {
                // The broken try's text is not in the history; take it off
                // the screen too. Anything after it is not that try's.
                if matches!(self.entries.last(), Some(Entry { kind: EntryKind::Assistant(_), .. })) {
                    self.entries.pop();
                    self.cache.truncate(self.entries.len());
                }
                self.notice(format!("connection dropped · retrying {attempt}/{of} · {reason}"), Level::Info);
            }
            EventKind::Compacting => self.push(EntryKind::Tool {
                call_id: "compact".into(),
                tool: "compacting context".into(),
                input: Value::Null,
                state: ToolState::Running,
                output: String::new(),
                open: false,
                owner: None,
            }),
            EventKind::Compacted { summary } => {
                if let Some(Entry { kind: EntryKind::Tool { call_id, tool, state, output, .. }, rev }) =
                    self.tool_entry("compact")
                {
                    // Retire the id so the next compaction gets a card of its own.
                    *call_id = "compacted".into();
                    *tool = "context compacted".into();
                    *state = ToolState::Done { ok: true };
                    *output = summary;
                    *rev += 1;
                }
            }
            EventKind::ModelChanged { model } => {
                self.toast(format!("model → {model}"), Level::Info);
                self.model = Some(model);
                self.account = None;
                self.limits = None;
                self.refresh_plan();
            }
            EventKind::HookNote { event, text, is_error } => {
                let level = if is_error { Level::Error } else { Level::Info };
                self.notice(format!("{event} hook: {text}"), level);
            }
            EventKind::Checkpoint { id, files, note } => {
                if let Some(why) = note {
                    self.toast(format!("files not saved for /rewind: {why}"), Level::Error);
                }
                // It stands before the first prompt that has no mark yet.
                let from = self.marks.iter().rev().find_map(|m| m.entry).map_or(self.marks_from, |e| e + 1);
                let prompt = self.entries.iter().enumerate().skip(from).find_map(|(i, e)| match &e.kind {
                    EntryKind::User(text) => Some((i, text.clone())),
                    _ => None,
                });
                if let Some((entry, shown)) = prompt {
                    // Without the lines that name its attachments.
                    let text = shown.lines().filter(|l| !l.starts_with(IMAGE_MARK)).collect::<Vec<_>>().join("\n");
                    self.marks.push(Mark { id, entry: Some(entry), text, files });
                }
            }
            EventKind::Rewound { id, conversation, files, undo } => {
                if conversation {
                    if let Some(Mark { entry: Some(entry), text, .. }) = self.marks.iter().find(|m| m.id == id).cloned() {
                        self.entries.truncate(entry);
                        self.cache.truncate(entry);
                        self.selection = None;
                        self.scroll = 0;
                        // What was asked there is ready to be asked differently.
                        if self.input.is_empty() {
                            self.input.set(text);
                        }
                    }
                    self.marks.retain(|m| m.id < id);
                }
                // One way back from a rewind is enough.
                self.marks.retain(|m| m.entry.is_some());
                if let Some(id) = undo {
                    self.marks.push(Mark { id, entry: None, text: String::new(), files: true });
                }
                self.toast(
                    match files.map(|f| f.len()) {
                        None => "went back · the files are as they were".to_owned(),
                        Some(0) => "went back · no file had changed".to_owned(),
                        Some(1) => "went back · 1 file put back · /rewind undoes it".to_owned(),
                        Some(n) => format!("went back · {n} files put back · /rewind undoes it"),
                    },
                    Level::Info,
                );
            }
            EventKind::Error { message } => {
                self.flash(Mood::Sad);
                self.notice(message, Level::Error);
            }
        }
    }

    fn turn_finished(&mut self) {
        self.turns_pending = self.turns_pending.saturating_sub(1);
        self.turn_started = (self.turns_pending > 0).then(Instant::now);
        // Cards still spinning were cut off by an interrupt or an error.
        for e in &mut self.entries {
            if let EntryKind::Tool { state: state @ (ToolState::Running | ToolState::AwaitingApproval), call_id, .. } = &mut e.kind {
                *state = ToolState::Done { ok: false };
                if call_id == "compact" {
                    *call_id = "compacted".into();
                }
                e.rev += 1;
            }
        }
    }

    pub fn on_bg(&mut self, bg: Bg) {
        // These change the store whether or not the dialog is still open.
        let bg = match bg {
            Bg::SignedIn { result } => return self.signed_in(result),
            Bg::SignedOut { provider, label, result } => return self.signed_out(provider, label, result),
            Bg::Listed { provider, models } => return self.listed(provider, models),
            bg => bg,
        };
        // Results for a dialog that was closed meanwhile are dropped.
        let Some(Overlay::Providers(d)) = &mut self.overlay else { return };
        d.busy = None;
        match bg {
            Bg::Probed { result, key, name } => {
                let found = match result {
                    Ok(found) => found,
                    Err(e) => return d.error = Some(e),
                };
                let id = if name.is_empty() { id_from_url(&found.base_url) } else { name };
                let (protocol, count) = (found.protocol, found.models.len());
                if let Err(e) = save_new_provider(&self.store, &id, found, key) {
                    return d.error = Some(format!("{e:#}"));
                }
                self.has_providers = true;
                self.resolver.forget(&id);
                self.toast(format!("connected {id} · {protocol} · {count} models"), Level::Info);
                if self.model.is_none() {
                    self.open_models();
                    if let Some(Overlay::Models(p)) = &mut self.overlay {
                        p.query = format!("{id}/");
                    }
                } else {
                    self.reload_providers();
                    if let Some(Overlay::Providers(d)) = &mut self.overlay {
                        d.go(View::Detail(id));
                    }
                }
            }
            Bg::KeyChecked { provider, label, key, result } => {
                if let Err(e) = result {
                    return d.error = Some(e);
                }
                match save_account(&self.store, &provider, &label, key) {
                    Ok(n) => {
                        self.resolver.forget(&provider);
                        self.toast(format!("key `{label}` added · {provider} pool has {n}"), Level::Info);
                        self.reload_providers();
                        if let Some(Overlay::Providers(d)) = &mut self.overlay {
                            d.go(View::Detail(provider.clone()));
                            let row = d.rows(&provider).iter().position(|r| *r == Row::Key(label.clone()));
                            d.select(row.unwrap_or(0));
                        }
                    }
                    Err(e) => d.error = Some(format!("{e:#}")),
                }
            }
            Bg::SignInUrl { url } => {
                if let View::SignIn(s) = &mut d.view {
                    s.opened = crate::signin::open_browser(&url);
                    s.url = Some(url);
                }
            }
            Bg::SignInBadPaste { error } => d.error = Some(error),
            Bg::SignedIn { .. } | Bg::SignedOut { .. } | Bg::Listed { .. } => unreachable!("handled above"),
            Bg::Refreshed { provider, result } => {
                let models = match result {
                    Ok(m) => m,
                    Err(e) => return d.error = Some(e),
                };
                let count = models.len();
                let saved = self.store.load_config().and_then(|mut config| {
                    config.set_models(&provider, models);
                    self.store.save_config(&config)
                });
                match saved {
                    Ok(()) => {
                        self.resolver.forget(&provider);
                        self.toast(format!("{provider}: {count} models"), Level::Info);
                        self.reload_providers();
                    }
                    Err(e) => d.error = Some(format!("{e:#}")),
                }
            }
        }
    }

    // ── subscription sign-in ────────────────────────────────────────────

    /// Continue with the provider's account: a new one, or `again` to renew one.
    /// A provider whose sign-in can cost the account shows its notice first.
    fn start_sign_in(&mut self, provider: String, again: Option<String>) {
        if !self.risk_accepted(&provider) {
            if let Some(d) = self.providers() {
                d.go(View::Risk(Risk { provider, again, selected: 0 }));
            }
            return;
        }
        self.begin_sign_in(provider, again);
    }

    /// Has the user already read this provider's sign-in notice?
    pub(super) fn risk_accepted(&self, provider: &str) -> bool {
        dialog::risk_notice(provider).is_none()
            || self.store.load_config().is_ok_and(|c| c.acknowledged.iter().any(|p| p == provider))
    }

    /// Remember that the notice was read, so it is shown once.
    pub(super) fn accept_risk(&mut self, provider: &str) {
        let Ok(mut config) = self.store.load_config() else { return };
        if config.acknowledged.iter().any(|p| p == provider) {
            return;
        }
        config.acknowledged.push(provider.to_owned());
        if let Err(e) = self.store.save_config(&config) {
            self.toast(format!("could not remember the notice: {e:#}"), Level::Error);
        }
    }

    /// Enter on the notice: go on to the sign-in, or back out of it.
    fn activate_risk(&mut self) {
        let Some(d) = self.providers() else { return };
        let View::Risk(r) = &d.view else { return };
        if r.selected != 0 {
            d.back();
            return;
        }
        let (provider, again) = (r.provider.clone(), r.again.clone());
        self.accept_risk(&provider);
        self.begin_sign_in(provider, again);
    }

    fn begin_sign_in(&mut self, provider: String, again: Option<String>) {
        self.cancel_sign_in();
        let previous = again.as_deref().and_then(|l| crate::signin::saved(&self.store, &provider, l));
        let (store, tx) = (self.store.clone(), self.bg_tx.clone());
        let (paste_tx, mut pasted) = tokio::sync::mpsc::unbounded_channel::<String>();
        let who = provider.clone();
        let task = tokio::spawn(async move {
            let run = async {
                let login = crate::signin::Pending::start(&who, store.dir(), previous.as_ref()).await?;
                let _ = tx.send(Bg::SignInUrl { url: login.url().to_owned() });
                let callback = loop {
                    tokio::select! {
                        cb = login.callback() => break cb?,
                        Some(url) = pasted.recv() => match login.pasted(&url) {
                            Ok(cb) => break cb,
                            // A bad paste is not the end: the browser may still come back.
                            Err(e) => { let _ = tx.send(Bg::SignInBadPaste { error: format!("{e:#}") }); }
                        },
                    }
                };
                let secret = login.finish(&client(), callback).await?;
                crate::signin::save(&store, &who, secret).await
            };
            let result = run.await.map_err(|e: anyhow::Error| format!("{e:#}"));
            let _ = tx.send(Bg::SignedIn { result });
        });
        self.sign_in = Some((task, paste_tx));
        if let Some(d) = self.providers() {
            d.go(View::SignIn(SignIn::new(&provider, again)));
        }
    }

    fn cancel_sign_in(&mut self) {
        if let Some((task, _)) = self.sign_in.take() {
            task.abort();
        }
    }

    fn signed_in(&mut self, result: Result<crate::signin::SignedIn, String>) {
        self.sign_in = None;
        let done = match result {
            Ok(done) => done,
            Err(e) => {
                match self.providers() {
                    Some(d) if matches!(d.view, View::SignIn(_)) => d.error = Some(e),
                    _ => self.toast(e, Level::Error),
                }
                return;
            }
        };
        let provider = done.provider.as_str();
        self.has_providers = true;
        self.resolver.forget(provider);
        self.toast(format!("signed in as {} · {} models", done.label, done.models), Level::Info);
        if done.first {
            self.notice(crate::signin::first_time(provider), Level::Info);
        }
        if self.model.is_none() {
            self.open_models();
            if let Some(Overlay::Models(p)) = &mut self.overlay {
                p.query = format!("{provider}/");
            }
            return;
        }
        self.reload_providers();
        if let Some(d) = self.providers() {
            d.go(View::Detail(provider.into()));
            let row = d.rows(provider).iter().position(|r| *r == Row::Key(done.label.clone()));
            d.select(row.unwrap_or(0));
        }
    }

    /// Sign out one account, or all of them when `label` is None.
    fn sign_out(&mut self, provider: String, label: Option<String>) {
        let labels: Vec<String> = match &label {
            Some(l) => vec![l.clone()],
            None => self
                .store
                .load_config()
                .ok()
                .and_then(|c| c.provider(&provider).map(|p| p.accounts.clone()))
                .unwrap_or_default(),
        };
        let (store, tx) = (self.store.clone(), self.bg_tx.clone());
        if let Some(d) = self.providers() {
            d.busy = Some("signing out".into());
        }
        let provider_for_task = provider.clone();
        tokio::spawn(async move {
            let mut all = Ok(true);
            for l in &labels {
                match crate::signin::sign_out(&store, &provider_for_task, l).await {
                    Ok(confirmed) => all = all.map(|a| a && confirmed),
                    Err(e) => all = Err(format!("{e:#}")),
                }
            }
            let _ = tx.send(Bg::SignedOut { provider, label, result: all });
        });
    }

    fn signed_out(&mut self, provider: String, label: Option<String>, result: Result<bool, String>) {
        let provider = provider.as_str();
        self.resolver.forget(provider);
        let who = label.clone().unwrap_or_else(|| format!("every {provider} account"));
        match result {
            Ok(true) => self.toast(format!("signed out {who}"), Level::Info),
            Ok(false) => self.toast(
                format!("signed out {who} here; the vendor did not confirm, disconnect sqwrt in the account's settings to be sure"),
                Level::Error,
            ),
            Err(e) => self.toast(e, Level::Error),
        }
        let gone = self.store.load_config().map(|c| c.provider(provider).is_none()).unwrap_or(false);
        if gone && self.model.as_deref().is_some_and(|m| m.split('/').next() == Some(provider)) {
            self.session = None;
            self.model = None;
        }
        self.reload_providers();
        if let Some(d) = self.providers() {
            d.busy = None;
            if gone && matches!(d.view, View::Detail(_)) {
                d.go(View::List);
            }
            self.has_providers = self.providers().is_some_and(|d| !d.list.is_empty());
        }
    }

    /// Enter on a signed-in account: it becomes the one requests use.
    fn use_account(&mut self, provider: String, label: String) {
        match crate::providers::account_use(&self.store, &provider, &label) {
            Ok(()) => {
                self.resolver.forget(&provider);
                self.account = None;
                self.refresh_plan();
                self.toast(format!("{provider} now uses {label}"), Level::Info);
                self.reload_providers();
                if let Some(d) = self.providers() {
                    d.select(0);
                }
            }
            Err(e) => self.toast(format!("{e:#}"), Level::Error),
        }
    }

    /// The subscription that pays for the current model, if one does.
    pub fn plan(&self) -> Option<&str> {
        self.plan.as_deref()
    }

    /// Work out the plan and account shown in the status line: the account
    /// that answered last, else the one the pool tries first.
    fn refresh_plan(&mut self) {
        self.plan = (|| {
            let provider = self.model.as_deref()?.split('/').next()?;
            if !crate::signin::signs_in(provider) {
                return None;
            }
            let config = self.store.load_config().ok()?;
            let first = config.provider(provider)?.accounts.first()?.clone();
            let label = self.account.clone().filter(|a| config.provider(provider).is_some_and(|p| p.accounts.contains(a)));
            let label = label.unwrap_or(first);
            let plan = match self.store.load_credentials().ok()?.get(provider, &label)? {
                sqwrt_providers::Secret::Google(t) => t.plan().to_owned(),
                sqwrt_providers::Secret::ChatGpt(t) => t.plan(),
                sqwrt_providers::Secret::ApiKey { .. } => return None,
            };
            Some(format!("{plan} ({label})"))
        })();
    }

    // ── terminal input ──────────────────────────────────────────────────

    pub fn on_terminal(&mut self, ev: TermEvent) {
        match ev {
            TermEvent::Key(key) if key.kind != KeyEventKind::Release => self.on_key(key),
            TermEvent::Paste(text) => match &mut self.overlay {
                Some(Overlay::Providers(Providers {
                    view: View::AddProvider(f, _) | View::AddKey(_, f) | View::SignIn(SignIn { paste: f, .. }),
                    ..
                })) => f.paste(&text),
                Some(Overlay::Providers(Providers { view: View::Catalog(q), selected, .. })) => {
                    q.push_str(text.trim());
                    *selected = 0;
                }
                Some(Overlay::Providers(_)) => {}
                Some(Overlay::Models(p)) => {
                    p.query.push_str(text.trim());
                    p.selected = 0;
                }
                Some(Overlay::Sessions(p)) => {
                    p.query.push_str(text.trim());
                    p.selected = 0;
                }
                // A file dropped on the terminal arrives as its path; an image
                // copied with nothing else on the clipboard as an empty paste.
                _ if text.trim().is_empty() => self.attach_clipboard(),
                _ => {
                    if !self.attach_paths(&text) {
                        self.input.insert_str(&text)
                    }
                }
            },
            TermEvent::Mouse(m) => self.on_mouse(m),
            _ => {}
        }
    }

    fn on_key(&mut self, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        self.selection = None;

        // shift+tab cycles the permission mode from anywhere outside a popup,
        // even while a tool waits for approval.
        let shift_tab = key.code == KeyCode::BackTab
            || (key.code == KeyCode::Tab && key.modifiers.contains(KeyModifiers::SHIFT));
        if shift_tab && self.overlay.is_none() {
            return self.cycle_mode();
        }
        // So does ctrl+b for the side panel.
        if ctrl && key.code == KeyCode::Char('b') && self.overlay.is_none() {
            return self.toggle_side();
        }

        if ctrl && key.code == KeyCode::Char('c') {
            if self.overlay.is_some() {
                self.overlay = None;
            } else if self.busy() {
                self.send(Op::Interrupt);
            } else if !self.input.is_empty() {
                self.input.clear();
            } else {
                self.quit = true;
            }
            return;
        }

        if self.overlay.is_some() {
            self.on_overlay_key(key);
            return;
        }

        if self.awaiting_approval().is_some() {
            let n = APPROVAL_CHOICES.len();
            let decision = match key.code {
                KeyCode::Left => return self.approval_choice = (self.approval_choice + n - 1) % n,
                KeyCode::Right | KeyCode::Tab => return self.approval_choice = (self.approval_choice + 1) % n,
                KeyCode::Enter => APPROVAL_CHOICES[self.approval_choice.min(n - 1)],
                KeyCode::Char('y') => ApprovalDecision::Approve,
                KeyCode::Char('a') => ApprovalDecision::ApproveForSession,
                KeyCode::Char('n') | KeyCode::Esc => ApprovalDecision::Deny,
                _ => return,
            };
            return self.decide(decision);
        }

        let shift_or_alt = key.modifiers.intersects(KeyModifiers::SHIFT | KeyModifiers::ALT);
        // While typing a command, the arrows walk the suggestions and enter runs one.
        let suggestions = self.suggestions().len();
        if suggestions > 0 && !shift_or_alt {
            let choice = self.command_choice.min(suggestions - 1);
            match key.code {
                KeyCode::Up => return self.command_choice = (choice + suggestions - 1) % suggestions,
                KeyCode::Down => return self.command_choice = (choice + 1) % suggestions,
                KeyCode::Enter => return self.run_suggestion(choice),
                _ => {}
            }
        }
        match key.code {
            KeyCode::Esc if self.busy() => self.send(Op::Interrupt),
            KeyCode::Enter if shift_or_alt => self.input.newline(),
            KeyCode::Char('j') if ctrl => self.input.newline(),
            KeyCode::Enter => self.submit(),
            KeyCode::Tab => {
                if let Some((cmd, _)) = self.suggestions().into_iter().nth(self.command_choice) {
                    self.input.set(format!("{cmd} "));
                }
            }
            KeyCode::Char('p') if ctrl => self.open_models(),
            KeyCode::Char('v') if ctrl => self.attach_clipboard(),
            KeyCode::Backspace if self.input.is_empty() && !self.attachments.is_empty() => {
                let (name, _) = self.attachments.pop().expect("checked");
                self.toast(format!("removed {name}"), Level::Info);
            }
            KeyCode::Char('t') if ctrl => self.open_effort(),
            KeyCode::Char('o') if ctrl => self.expand_tools = !self.expand_tools,
            KeyCode::Char('d') if ctrl && self.input.is_empty() => self.quit = true,
            KeyCode::PageUp => self.scroll += 10,
            KeyCode::PageDown => self.scroll = self.scroll.saturating_sub(10),
            _ => {
                if self.input.handle(key) {
                    self.command_choice = 0;
                }
            }
        }
    }

    fn run_suggestion(&mut self, i: usize) {
        if let Some((cmd, _)) = self.suggestions().into_iter().nth(i) {
            self.input.submit();
            self.command(&cmd);
        }
    }

    /// The modes shift+tab walks through; bypass only after --yolo.
    pub fn modes(&self) -> Vec<Mode> {
        let mut modes = vec![Mode::Default, Mode::Auto, Mode::Plan];
        if self.yolo {
            modes.push(Mode::Bypass);
        }
        modes
    }

    fn cycle_mode(&mut self) {
        let modes = self.modes();
        let i = modes.iter().position(|m| *m == self.mode).map_or(0, |i| (i + 1) % modes.len());
        self.set_mode(modes[i]);
    }

    fn set_mode(&mut self, mode: Mode) {
        self.mode = mode;
        self.send(Op::SetMode { mode });
        let what = match mode {
            Mode::Default => "asks before writing or running commands",
            Mode::Auto => "runs what looks safe, asks before risky commands",
            Mode::Plan => "read-only: the agent investigates and proposes a plan",
            Mode::Bypass => "everything runs without asking",
        };
        self.toast(format!("{} · {what}", mode.name()), Level::Info);
    }

    fn decide(&mut self, decision: ApprovalDecision) {
        let Some(i) = self.awaiting_approval() else { return };
        let entry = &mut self.entries[i];
        if let EntryKind::Tool { call_id, state, .. } = &mut entry.kind {
            *state = match decision {
                ApprovalDecision::Deny => ToolState::Done { ok: false },
                _ => ToolState::Running,
            };
            entry.rev += 1;
            let call_id = call_id.clone();
            self.send(Op::Approval { call_id, decision });
        }
    }

    /// Commands matching what is typed, while typing the command word.
    /// Built-in commands, then skills.
    pub fn suggestions(&self) -> Vec<(String, String)> {
        let text = self.input.text();
        // A command recalled from history is walked past, not completed.
        if !text.starts_with('/') || text.contains(char::is_whitespace) || self.overlay.is_some() || self.input.browsing() {
            return Vec::new();
        }
        let builtins = COMMANDS.iter().map(|(c, d)| (c.to_string(), d.to_string()));
        let skills = self.skills.iter().map(|s| (format!("/{}", s.name), s.description.clone()));
        builtins.chain(skills).filter(|(c, _)| c.starts_with(text)).collect()
    }

    fn submit(&mut self) {
        let text = self.input.text().trim().to_owned();
        if text.is_empty() {
            return;
        }
        if text.starts_with('/') {
            self.input.submit();
            self.command(&text);
            return;
        }
        // `# fact` remembers for this folder, `## fact` everywhere.
        if let Some(rest) = text.strip_prefix('#') {
            let (scope, fact) = match rest.strip_prefix('#') {
                Some(f) => (Scope::Global, f),
                None => (Scope::Project, rest),
            };
            match self.context().remember(scope, fact) {
                Ok(()) => {
                    self.input.submit();
                    self.toast(format!("remembered ({}) · next session sees it · /memory", scope.name()), Level::Info);
                }
                Err(e) => self.toast(format!("{e:#}"), Level::Error),
            }
            return;
        }
        if self.session.is_none() {
            // Keep what was typed; it can be sent once a model is there.
            if self.has_providers {
                self.nudge("pick a model first — /model");
                self.open_models();
            } else {
                self.nudge("add a provider first — /providers");
            }
            return;
        }
        let text = self.input.submit();
        self.send_input(text.clone(), text);
    }

    /// Show `display` in the transcript and send `text` to the model.
    fn compact(&mut self, focus: &str) {
        if self.session.is_none() {
            return self.nudge("nothing to compact yet");
        }
        let focus = (!focus.is_empty()).then(|| focus.to_owned());
        self.send(Op::Compact { focus });
        self.turns_pending += 1;
        self.turn_started.get_or_insert_with(Instant::now);
    }

    fn send_input(&mut self, display: String, text: String) {
        if self.session.is_none() {
            return self.nudge(if self.has_providers { "pick a model first — /model" } else { "add a provider first — /providers" });
        }
        let attached = std::mem::take(&mut self.attachments);
        let mut display = display;
        for (name, _) in &attached {
            display.push_str(&format!("\n{IMAGE_MARK} {name}"));
        }
        let images = attached.into_iter().map(|(_, i)| i).collect();
        self.push(EntryKind::User(display));
        self.send(Op::UserInput { text, images });
        self.turns_pending += 1;
        self.turn_started.get_or_insert_with(Instant::now);
        self.scroll = 0;
    }

    fn command(&mut self, line: &str) {
        let (cmd, arg) = line.split_once(' ').map_or((line, ""), |(c, a)| (c, a.trim()));
        // Built-ins and skills, by full name or a unique prefix: `/mo` → `/model`.
        let names: Vec<String> =
            COMMANDS.iter().map(|(c, _)| c.to_string()).chain(self.skills.iter().map(|s| format!("/{}", s.name))).collect();
        let prefixed: Vec<&String> = names.iter().filter(|n| n.starts_with(cmd)).collect();
        let resolved = match prefixed.as_slice() {
            _ if names.iter().any(|n| n == cmd) => cmd.to_owned(),
            [one] => (*one).clone(),
            _ => return self.toast(format!("unknown command {cmd} — /help"), Level::Error),
        };
        if let Some(skill) = self.skills.iter().find(|s| resolved.strip_prefix('/') == Some(s.name.as_str())).cloned() {
            let shown = if arg.is_empty() { resolved.clone() } else { format!("{resolved} {arg}") };
            return self.run_skill(&skill, &shown, arg);
        }
        let Some(cmd) = COMMANDS.iter().map(|(c, _)| *c).find(|c| *c == resolved) else { return };
        match cmd {
            "/model" if !arg.is_empty() => self.select_model(arg.to_owned()),
            "/model" => self.open_models(),
            "/effort" if !arg.is_empty() => self.effort_command(arg),
            "/effort" => self.open_effort(),
            "/providers" => self.open_providers(),
            "/clear" => self.new_session(),
            "/compact" => self.compact(arg),
            "/resume" => self.open_sessions(),
            "/rewind" => self.open_rewind(),
            "/expand" => self.expand_tools = !self.expand_tools,
            "/help" => self.overlay = Some(Overlay::Help(0)),
            "/memory" => self.open_memory(),
            "/trail" => self.overlay = Some(Overlay::Trail { selected: 0, confirm: false }),
            "/skills" => self.open_skills(),
            "/mcp" => self.open_mcp(),
            "/agents" => self.overlay = Some(Overlay::Agents(crate::agents::discover(self.store.dir(), &self.cwd), 0)),
            "/hooks" => self.open_hooks(),
            "/quit" => self.quit = true,
            _ => {}
        }
    }

    // ── models ──────────────────────────────────────────────────────────

    fn open_models(&mut self) {
        let config = match self.store.load_config() {
            Ok(c) => c,
            Err(e) => return self.toast(format!("{e:#}"), Level::Error),
        };
        // Chains first: they are few, and the user made them.
        let chains = config.combos.iter().map(|(name, models)| (format!("{}/{name}", sqwrt_providers::COMBO), Some(models.join(" → "))));
        let items: Vec<_> = chains
            .chain(config.providers.iter().flat_map(|p| p.models.iter().map(move |m| (format!("{}/{}", p.id, m.id), m.name.clone()))))
            .collect();
        if items.is_empty() {
            let text = if config.providers.is_empty() { "add a provider first — /providers" } else { "no models yet — refresh them in /providers" };
            return self.toast(text, Level::Error);
        }
        let selected = self.model.as_ref().and_then(|m| items.iter().position(|(id, _)| id == m)).unwrap_or(0);
        self.overlay = Some(Overlay::Models(Picker { query: String::new(), items, selected }));
    }

    fn pick_model(&mut self) {
        let Some(Overlay::Models(p)) = &self.overlay else { return };
        let choice = p.filtered().get(p.selected).map(|(id, _)| id.clone());
        if let Some(model) = choice {
            self.overlay = None;
            self.select_model(model);
        }
    }

    fn on_models_key(&mut self, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let Some(Overlay::Models(p)) = &mut self.overlay else { return };
        let count = p.filtered().len();
        match key.code {
            KeyCode::Esc => self.overlay = None,
            KeyCode::Enter => self.pick_model(),
            KeyCode::Up => p.selected = p.selected.saturating_sub(1),
            KeyCode::Char('p') if ctrl => p.selected = p.selected.saturating_sub(1),
            KeyCode::Down => p.selected += 1,
            KeyCode::Char('n') if ctrl => p.selected += 1,
            KeyCode::PageUp => p.selected = p.selected.saturating_sub(10),
            KeyCode::PageDown => p.selected += 10,
            KeyCode::Char('u') if ctrl => {
                p.query.clear();
                p.selected = 0;
            }
            KeyCode::Backspace => {
                p.query.pop();
                p.selected = 0;
            }
            KeyCode::Char(c) if !ctrl => {
                p.query.push(c);
                p.selected = 0;
            }
            _ => {}
        }
        if let Some(Overlay::Models(p)) = &mut self.overlay {
            let count = if matches!(key.code, KeyCode::Backspace | KeyCode::Char(_)) { p.filtered().len() } else { count };
            p.selected = p.selected.min(count.saturating_sub(1));
        }
    }

    // ── images ──────────────────────────────────────────────────────────

    /// Attach the image on the clipboard, if there is one.
    fn attach_clipboard(&mut self) {
        match clipboard_image() {
            Some(bytes) => {
                let n = self.attachments.len() + 1;
                self.attach(format!("pasted image {n}"), &bytes);
            }
            None => self.toast("no image on the clipboard (wl-paste or xclip reads it)", Level::Error),
        }
    }

    /// Attach pasted paths that are image files; false when the paste is
    /// anything else, which then goes in as text.
    fn attach_paths(&mut self, text: &str) -> bool {
        let lines: Vec<&str> = text.split('\n').map(str::trim).filter(|l| !l.is_empty()).collect();
        let paths: Vec<PathBuf> = lines.iter().filter_map(|l| dropped_path(l)).collect();
        if paths.is_empty() || paths.len() != lines.len() {
            return false;
        }
        let mut read = Vec::new();
        for p in &paths {
            match std::fs::read(p) {
                Ok(bytes) if Image::from_bytes(&bytes).is_ok() => read.push((p, bytes)),
                _ => return false,
            }
        }
        for (p, bytes) in read {
            let name = p.file_name().map_or_else(|| p.display().to_string(), |n| n.to_string_lossy().into_owned());
            self.attach(name, &bytes);
        }
        true
    }

    fn attach(&mut self, name: String, bytes: &[u8]) {
        match Image::from_bytes(bytes) {
            Ok(image) => {
                let kb = bytes.len().div_ceil(1024);
                self.toast(format!("attached {name} · {kb} KB · backspace on an empty prompt removes it"), Level::Info);
                self.attachments.push((name, image));
            }
            Err(e) => self.toast(format!("{name}: {e}"), Level::Error),
        }
    }

    // ── effort ──────────────────────────────────────────────────────────

    fn open_effort(&mut self) {
        let Some(model) = self.model.clone() else {
            self.nudge("pick a model first — /model");
            return self.open_models();
        };
        let (levels, default) = match self.store.load_config() {
            Ok(c) => (c.efforts(&model), c.default_effort(&model)),
            Err(e) => return self.toast(format!("{e:#}"), Level::Error),
        };
        self.overlay = Some(Overlay::Effort(EffortPicker::new(model, levels, default, self.effort)));
    }

    /// `/effort high`, `/effort auto`.
    fn effort_command(&mut self, arg: &str) {
        let Some(model) = self.model.clone() else {
            return self.nudge("pick a model first — /model");
        };
        let levels = self.store.load_config().map(|c| c.efforts(&model)).unwrap_or_default();
        if matches!(arg, "auto" | "default") {
            return self.set_effort(None);
        }
        match arg.parse::<Effort>() {
            Ok(e) if levels.contains(&e) => self.set_effort(Some(e)),
            Ok(e) if levels.is_empty() => self.toast(format!("{model} takes no effort setting ({e})"), Level::Error),
            Ok(e) => {
                let names: Vec<_> = levels.iter().map(|l| l.name()).collect();
                self.toast(format!("{model} has no {e} · auto, {}", names.join(", ")), Level::Error)
            }
            Err(e) => self.toast(e, Level::Error),
        }
    }

    /// Use `effort` from the next request on and keep it for this model.
    fn set_effort(&mut self, effort: Option<Effort>) {
        let Some(model) = self.model.clone() else { return };
        let saved = self.store.load_config().and_then(|mut config| {
            match effort {
                Some(e) => config.effort.insert(model.clone(), e),
                None => config.effort.remove(&model),
            };
            self.store.save_config(&config)
        });
        self.effort = effort;
        self.send(Op::SetEffort { effort });
        match saved {
            Err(e) => self.toast(format!("could not save the effort: {e:#}"), Level::Error),
            Ok(()) => {
                let what = effort.map_or("auto, the model's default", |e| e.name());
                self.toast(format!("effort → {what} · kept for {model}"), Level::Info);
            }
        }
    }

    fn pick_effort(&mut self) {
        if let Some(Overlay::Effort(p)) = self.overlay.take() {
            self.set_effort(p.effort());
        }
    }

    fn on_effort_key(&mut self, key: KeyEvent) {
        let Some(Overlay::Effort(p)) = &mut self.overlay else { return };
        match key.code {
            KeyCode::Esc => self.overlay = None,
            KeyCode::Enter => self.pick_effort(),
            KeyCode::Left | KeyCode::Char('h') | KeyCode::BackTab => p.step(-1),
            KeyCode::Right | KeyCode::Char('l') | KeyCode::Tab => p.step(1),
            KeyCode::Home => p.choice = 0,
            KeyCode::End => p.choice = p.stops() - 1,
            _ => {}
        }
    }

    // ── memory ──────────────────────────────────────────────────────────

    pub fn context(&self) -> Context {
        Context::new(self.store.dir(), &self.cwd)
    }

    /// Every remembered fact, global first.
    pub fn memories(&self) -> Vec<(Scope, String)> {
        let ctx = self.context();
        [Scope::Global, Scope::Project].into_iter().flat_map(|s| ctx.memories(s).into_iter().map(move |m| (s, m))).collect()
    }

    fn open_memory(&mut self) {
        self.overlay = Some(Overlay::Memory { selected: 0, confirm: false });
    }

    fn on_memory_key(&mut self, key: KeyEvent) {
        let n = self.memories().len();
        let Some(Overlay::Memory { selected, confirm }) = &mut self.overlay else { return };
        match key.code {
            KeyCode::Esc => self.overlay = None,
            KeyCode::Up => (*selected, *confirm) = (selected.saturating_sub(1), false),
            KeyCode::Down => (*selected, *confirm) = ((*selected + 1).min(n.saturating_sub(1)), false),
            KeyCode::Char('d') | KeyCode::Delete => self.forget_selected(),
            _ => {}
        }
    }

    /// Asks once, then forgets the selected fact.
    fn forget_selected(&mut self) {
        let memories = self.memories();
        let Some(Overlay::Memory { selected, confirm }) = &mut self.overlay else { return };
        let Some((scope, fact)) = memories.get(*selected).cloned() else { return };
        if !*confirm {
            *confirm = true;
            return;
        }
        *confirm = false;
        *selected = selected.saturating_sub(usize::from(*selected + 1 >= memories.len()));
        match self.context().forget(scope, &fact) {
            Ok(()) => self.toast(format!("forgot: {fact}"), Level::Info),
            Err(e) => self.toast(format!("{e:#}"), Level::Error),
        }
    }

    // ── trail ───────────────────────────────────────────────────────────

    /// The trail as `/trail` lists it: files, then failures, then notes.
    pub fn trail(&self) -> trail::Data {
        let mut data = agent::trail(&self.store, &self.cwd).load();
        data.dead_ends.sort_by_key(|d| d.kind == Kind::Note);
        data
    }

    fn on_trail_key(&mut self, key: KeyEvent) {
        let data = self.trail();
        let n = data.files.len() + data.dead_ends.len();
        let Some(Overlay::Trail { selected, confirm }) = &mut self.overlay else { return };
        match key.code {
            KeyCode::Esc => self.overlay = None,
            KeyCode::Up => (*selected, *confirm) = (selected.saturating_sub(1), false),
            KeyCode::Down => (*selected, *confirm) = ((*selected + 1).min(n.saturating_sub(1)), false),
            KeyCode::Char('d') | KeyCode::Delete => self.forget_trail_selected(),
            _ => {}
        }
    }

    /// Asks once, then takes the selected file or dead end off the trail.
    fn forget_trail_selected(&mut self) {
        let data = self.trail();
        let n = data.files.len() + data.dead_ends.len();
        let Some(Overlay::Trail { selected, confirm }) = &mut self.overlay else { return };
        let i = *selected;
        if i >= n {
            return;
        }
        if !*confirm {
            *confirm = true;
            return;
        }
        *confirm = false;
        *selected = selected.saturating_sub(usize::from(i + 1 >= n));
        let trail = agent::trail(&self.store, &self.cwd);
        let (shown, result) = match data.files.get(i) {
            Some(f) => (f.path.clone(), trail.update(|d, _| d.forget_file(&f.path))),
            None => {
                let d = &data.dead_ends[i - data.files.len()];
                (d.what.clone(), trail.update(|t, _| t.forget_dead_end(d.kind, &d.what)))
            }
        };
        match result {
            Ok(()) => self.toast(format!("forgot: {shown}"), Level::Info),
            Err(e) => self.toast(format!("{e:#}"), Level::Error),
        }
    }

    // ── skills ──────────────────────────────────────────────────────────

    fn open_skills(&mut self) {
        self.skills = crate::skills::discover(self.store.dir(), &self.cwd);
        if self.skills.is_empty() {
            return self.toast("no skills — add folders with a SKILL.md to .sqwrt/skills or ~/.config/sqwrt/skills", Level::Info);
        }
        self.overlay = Some(Overlay::Skills(0));
    }

    fn on_skills_key(&mut self, key: KeyEvent) {
        let n = self.skills.len();
        let Some(Overlay::Skills(sel)) = &mut self.overlay else { return };
        match key.code {
            KeyCode::Esc => self.overlay = None,
            KeyCode::Up => *sel = sel.saturating_sub(1),
            KeyCode::Down => *sel = (*sel + 1).min(n.saturating_sub(1)),
            KeyCode::Enter => {
                let i = *sel;
                self.pick_skill(i);
            }
            _ => {}
        }
    }

    /// Put `/name ` in the prompt so the user can add what it is for.
    fn pick_skill(&mut self, i: usize) {
        if let Some(s) = self.skills.get(i) {
            self.input.set(format!("/{} ", s.name));
            self.overlay = None;
        }
    }

    /// `/name args`: send the skill's instructions with the request, so the
    /// model needs no extra round trip to load them.
    fn run_skill(&mut self, skill: &Skill, line: &str, args: &str) {
        let body = match skill.prompt() {
            Ok(b) => b,
            Err(e) => return self.toast(e, Level::Error),
        };
        let request = if args.is_empty() { "Follow the skill now." } else { args };
        let text = format!("<skill name=\"{}\">\n{body}\n</skill>\n\n{request}", skill.name);
        self.send_input(line.to_owned(), text);
    }

    // ── hooks ───────────────────────────────────────────────────────────

    fn open_hooks(&mut self) {
        self.hooks.reload();
        if self.hooks.hooks().is_empty() && self.hooks.errors().is_empty() {
            return self.toast("no hooks — add them to .sqwrt/settings.json or ~/.config/sqwrt/settings.json", Level::Info);
        }
        self.overlay = Some(Overlay::Hooks(0));
    }

    fn on_hooks_key(&mut self, key: KeyEvent) {
        let n = self.hooks.hooks().len();
        let Some(Overlay::Hooks(sel)) = &mut self.overlay else { return };
        match key.code {
            KeyCode::Esc => self.overlay = None,
            KeyCode::Up => *sel = sel.saturating_sub(1),
            KeyCode::Down => *sel = (*sel + 1).min(n.saturating_sub(1)),
            KeyCode::Char('t') => self.trust_hooks(),
            _ => {}
        }
    }

    fn trust_hooks(&mut self) {
        if !self.hooks.untrusted() {
            return;
        }
        match self.hooks.trust_project() {
            Ok(()) => self.toast("project hooks are on", Level::Info),
            Err(e) => self.toast(format!("could not save trust: {e:#}"), Level::Error),
        }
    }

    fn on_agents_key(&mut self, key: KeyEvent) {
        let Some(Overlay::Agents(defs, sel)) = &mut self.overlay else { return };
        match key.code {
            KeyCode::Up => *sel = sel.saturating_sub(1),
            KeyCode::Down => *sel = (*sel + 1).min(defs.len().saturating_sub(1)),
            _ => self.overlay = None,
        }
    }

    // ── rewind ──────────────────────────────────────────────────────────

    fn open_rewind(&mut self) {
        if self.busy() {
            return self.toast("wait for the turn to end, or stop it with esc, then /rewind", Level::Info);
        }
        if self.marks.is_empty() {
            return self.toast("nothing to go back to yet", Level::Info);
        }
        self.overlay = Some(Overlay::Rewind(0));
    }

    fn on_rewind_key(&mut self, key: KeyEvent) {
        let n = self.marks.len();
        let Some(Overlay::Rewind(sel)) = &mut self.overlay else { return };
        match key.code {
            KeyCode::Esc => self.overlay = None,
            KeyCode::Up => *sel = sel.saturating_sub(1),
            KeyCode::Down => *sel = (*sel + 1).min(n.saturating_sub(1)),
            KeyCode::Enter => self.rewind(true, true),
            KeyCode::Char('c') => self.rewind(true, false),
            KeyCode::Char('f') => self.rewind(false, true),
            _ => {}
        }
    }

    /// Go back to the selected point, as far as it allows of what was asked.
    fn rewind(&mut self, conversation: bool, files: bool) {
        let Some(Overlay::Rewind(sel)) = self.overlay else { return };
        let Some(mark) = self.marks.iter().rev().nth(sel) else { return };
        let (conversation, files) = (conversation && mark.entry.is_some(), files && mark.files);
        if !conversation && !files {
            let missing = if mark.entry.is_some() { "the files were not saved at that point" } else { "that point holds files only" };
            return self.toast(missing, Level::Info);
        }
        let checkpoint = mark.id;
        self.overlay = None;
        self.send(Op::Rewind { checkpoint, conversation, files });
    }

    // ── mcp ─────────────────────────────────────────────────────────────

    fn open_mcp(&mut self) {
        if self.mcp.servers().is_empty() && self.mcp.config_errors().is_empty() {
            return self.toast("no MCP servers — add them to .mcp.json or ~/.config/sqwrt/mcp.json", Level::Info);
        }
        self.overlay = Some(Overlay::Mcp(0));
    }

    fn on_mcp_key(&mut self, key: KeyEvent) {
        let n = self.mcp.servers().len();
        let Some(Overlay::Mcp(sel)) = &mut self.overlay else { return };
        match key.code {
            KeyCode::Esc => self.overlay = None,
            KeyCode::Up => *sel = sel.saturating_sub(1),
            KeyCode::Down => *sel = (*sel + 1).min(n.saturating_sub(1)),
            KeyCode::Enter | KeyCode::Char('r') => {
                let i = *sel;
                self.reconnect_mcp(i);
            }
            KeyCode::Char('t') => self.trust_mcp(),
            _ => {}
        }
    }

    /// Start the project's servers, and remember its `.mcp.json` as trusted.
    fn trust_mcp(&mut self) {
        let mcp = self.mcp.clone();
        let Some(file) = mcp.project_file().filter(|_| mcp.untrusted()) else { return };
        let trust = crate::trust::Trust::new(self.store.dir(), crate::trust::project_root(&self.cwd));
        match trust.grant(crate::trust::Kind::Mcp, file) {
            Ok(()) => {
                mcp.trust_project();
                self.toast("project MCP servers are on", Level::Info);
            }
            Err(e) => self.toast(format!("could not save trust: {e:#}"), Level::Error),
        }
    }

    fn reconnect_mcp(&mut self, i: usize) {
        if let Some(s) = self.mcp.servers().get(i) {
            self.mcp_failed.retain(|n| *n != s.name);
            self.mcp.reconnect(&s.name);
        }
    }

    /// A toast the first time a server fails; /mcp has the details.
    fn report_mcp_failures(&mut self) {
        let failed: Vec<String> =
            self.mcp.servers().into_iter().filter(|s| matches!(s.status, Status::Failed(_))).map(|s| s.name).collect();
        let new: Vec<&String> = failed.iter().filter(|n| !self.mcp_failed.contains(n)).collect();
        if !new.is_empty() {
            let names = new.iter().map(|n| n.as_str()).collect::<Vec<_>>().join(", ");
            self.toast(format!("MCP server {names} failed · /mcp"), Level::Error);
        }
        self.mcp_failed = failed;
    }

    // ── sessions ────────────────────────────────────────────────────────

    fn open_sessions(&mut self) {
        let current = self.session.as_ref().map(|s| s.id);
        let items: Vec<_> =
            agent::sessions(&self.store, &self.cwd).list().into_iter().filter(|s| Some(s.id) != current).collect();
        if items.is_empty() {
            return self.toast("no saved sessions in this folder yet", Level::Info);
        }
        self.overlay = Some(Overlay::Sessions(SessionPicker { query: String::new(), items, selected: 0 }));
    }

    fn on_sessions_key(&mut self, key: KeyEvent) {
        let Some(Overlay::Sessions(p)) = &mut self.overlay else { return };
        match key.code {
            KeyCode::Esc => self.overlay = None,
            KeyCode::Enter => self.pick_session(),
            KeyCode::Up => p.selected = p.selected.saturating_sub(1),
            KeyCode::Down => p.selected = (p.selected + 1).min(p.filtered().len().saturating_sub(1)),
            _ => {
                if dialog::edit_query(&mut p.query, key) {
                    p.selected = 0;
                }
            }
        }
    }

    fn pick_session(&mut self) {
        let Some(Overlay::Sessions(p)) = &self.overlay else { return };
        if let Some(id) = p.filtered().get(p.selected).map(|s| s.id) {
            self.overlay = None;
            self.resume(id);
        }
    }

    /// Load a saved session, show it, and carry on talking in it.
    fn resume(&mut self, id: SessionId) {
        let Some(model) = self.model.clone() else {
            self.nudge("pick a model first — /model");
            return self.open_models();
        };
        let history = match agent::sessions(&self.store, &self.cwd).load(id) {
            Ok(h) => h,
            Err(e) => return self.toast(format!("{e:#}"), Level::Error),
        };
        let mut agent = match agent::build(self.resolver.clone(), &self.shared(), &model, self.cwd.clone()) {
            Ok(a) => a,
            Err(e) => return self.toast(format!("{e:#}"), Level::Error),
        };
        agent.mode = self.mode;
        self.effort = agent.effort;
        self.session = Some(agent.resume(self.events_tx.clone(), id, history.clone()));
        self.entries.truncate(1);
        self.context = None;
        self.spent = Tokens::default();
        self.limits = None;
        self.cost = None;
        self.cache.clear();
        self.turns_pending = 0;
        self.turn_started = None;
        self.scroll = 0;
        for kind in replay(&history) {
            self.push(kind);
        }
        self.marks.clear();
        self.marks_from = self.entries.len();
        let prompts = history.iter().filter_map(crate::sessions::prompt).count();
        let s = if prompts == 1 { "" } else { "s" };
        self.toast(format!("resumed · {prompts} prompt{s}"), Level::Info);
    }

    // ── providers ───────────────────────────────────────────────────────

    fn open_providers(&mut self) {
        match Providers::open(&self.store) {
            Ok(mut d) => {
                if d.list.is_empty() {
                    d.add_provider();
                }
                self.overlay = Some(Overlay::Providers(d));
            }
            Err(e) => self.toast(format!("{e:#}"), Level::Error),
        }
    }

    fn providers(&mut self) -> Option<&mut Providers> {
        match &mut self.overlay {
            Some(Overlay::Providers(d)) => Some(d),
            _ => None,
        }
    }

    /// Fetch anew, in the background, the model lists that are older than
    /// a day: new models show up without a visit to /providers. A provider
    /// that cannot be reached keeps the list it has.
    pub fn refresh_stale_models(&self) {
        let (Ok(config), Ok(creds)) = (self.store.load_config(), self.store.load_credentials()) else { return };
        let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        for p in config.stale(now, MODELS_TTL.as_secs()).into_iter().cloned() {
            let (store, creds, tx) = (self.store.clone(), creds.clone(), self.bg_tx.clone());
            tokio::spawn(async move {
                if let Ok(models) = fetch_models(&store, &p, &creds).await {
                    let _ = tx.send(Bg::Listed { provider: p.id, models });
                }
            });
        }
    }

    /// Keep a list fetched in the background.
    fn listed(&mut self, provider: String, models: Vec<ModelInfo>) {
        let saved = self.store.load_config().and_then(|mut config| {
            config.set_models(&provider, models);
            self.store.save_config(&config)
        });
        if saved.is_ok() {
            self.resolver.forget(&provider);
            self.reload_providers();
        }
    }

    fn reload_providers(&mut self) {
        let store = self.store.clone();
        if let Some(d) = self.providers()
            && let Err(e) = d.reload(&store)
        {
            d.error = Some(format!("{e:#}"));
        }
    }

    fn on_providers_key(&mut self, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let Some(d) = self.providers() else { return };
        d.info = None;
        if key.code == KeyCode::Esc {
            if matches!(d.view, View::SignIn(_)) {
                self.cancel_sign_in();
            }
            let Some(d) = self.providers() else { return };
            if !d.back() {
                self.overlay = None;
            }
            return;
        }
        if d.busy.is_some() {
            return;
        }
        if matches!(d.view, View::Risk(_)) {
            match key.code {
                KeyCode::Left | KeyCode::Right | KeyCode::Tab | KeyCode::BackTab => {
                    if let View::Risk(r) = &mut d.view {
                        r.selected = 1 - r.selected;
                    }
                }
                KeyCode::Enter => self.activate_risk(),
                _ => {}
            }
            return;
        }
        if let View::SignIn(s) = &mut d.view {
            match key.code {
                KeyCode::Enter => {
                    let url = s.paste.value(0);
                    if !url.is_empty()
                        && let Some((_, tx)) = &self.sign_in
                    {
                        let _ = tx.send(url);
                    }
                }
                KeyCode::Char('y') if ctrl => {
                    if let Some(url) = s.url.clone() {
                        copy(&url);
                        self.toast("link copied", Level::Info);
                    }
                }
                _ => {
                    s.paste.handle(key);
                }
            }
            return;
        }
        if let View::Detail(id) = &d.view
            && Providers::signs_in(id)
        {
            let provider = id.clone();
            let row = d.rows(&provider).get(d.selected).cloned();
            match (key.code, row) {
                (KeyCode::Enter, Some(Row::Key(label))) => return self.use_account(provider, label),
                (KeyCode::Char('s'), Some(Row::Key(label))) => return self.start_sign_in(provider, Some(label)),
                (KeyCode::Char('a'), _) => return self.start_sign_in(provider, None),
                _ => {}
            }
        }
        if matches!(d.view, View::Catalog(_)) {
            match key.code {
                KeyCode::Up => d.select(d.selected.saturating_sub(1)),
                KeyCode::Down => d.select(d.selected + 1),
                KeyCode::Enter => self.activate_row(),
                _ => {
                    if let View::Catalog(q) = &mut d.view
                        && dialog::edit_query(q, key)
                    {
                        d.select(0);
                    }
                }
            }
            return;
        }
        if let View::AddProvider(form, _) | View::AddKey(_, form) = &mut d.view {
            if key.code == KeyCode::Enter {
                self.submit_form();
            } else {
                form.handle(key);
            }
            return;
        }
        let detail = matches!(d.view, View::Detail(_));
        match key.code {
            KeyCode::Up => d.select(d.selected.saturating_sub(1)),
            KeyCode::Char('p') if ctrl => d.select(d.selected.saturating_sub(1)),
            KeyCode::Down => d.select(d.selected + 1),
            KeyCode::Char('n') if ctrl => d.select(d.selected + 1),
            KeyCode::Enter => self.activate_row(),
            KeyCode::Left | KeyCode::Right if detail && d.selected == 0 => self.toggle_strategy(),
            KeyCode::Char('a') if detail => {
                if let View::Detail(id) = &d.view {
                    let id = id.clone();
                    d.add_key(id);
                }
            }
            KeyCode::Char('a') => d.add_provider(),
            KeyCode::Char('r') if detail => self.refresh_models(),
            KeyCode::Char('d') | KeyCode::Delete => self.remove_selected(),
            _ => {}
        }
    }

    /// Enter (or a click) on the selected row.
    fn activate_row(&mut self) {
        let Some(d) = self.providers() else { return };
        match &d.view {
            View::List => match d.list.get(d.selected) {
                Some(p) => {
                    let id = p.id.clone();
                    d.go(View::Detail(id));
                }
                None => d.add_provider(),
            },
            View::Detail(id) => {
                let id = id.clone();
                match d.rows(&id).get(d.selected).cloned() {
                    Some(Row::Strategy) => self.toggle_strategy(),
                    Some(Row::AddKey) if Providers::signs_in(&id) => self.start_sign_in(id, None),
                    Some(Row::Key(label)) if Providers::signs_in(&id) => self.use_account(id, label),
                    Some(Row::AddKey) => d.add_key(id),
                    Some(Row::Refresh) => self.refresh_models(),
                    Some(Row::Remove) => self.remove_selected(),
                    Some(Row::Key(_)) | None => {}
                }
            }
            View::Catalog(q) => {
                let preset = dialog::catalog(q).get(d.selected).map(|p| **p);
                if let Some(p) = preset.filter(|p| p.sign_in) {
                    return self.start_sign_in(p.id.to_owned(), None);
                }
                d.choose(preset);
            }
            View::AddProvider(..) | View::AddKey(..) => self.submit_form(),
            View::SignIn(_) => {}
            View::Risk(_) => self.activate_risk(),
        }
    }

    fn toggle_strategy(&mut self) {
        let store = self.store.clone();
        let Some(d) = self.providers() else { return };
        let View::Detail(id) = &d.view else { return };
        let Some(p) = d.provider(id) else { return };
        let (id, next) = (p.id.clone(), dialog::other_strategy(p.strategy));
        match set_strategy(&store, &id, next) {
            Ok(()) => {
                self.resolver.forget(&id);
                self.reload_providers();
            }
            Err(e) => d.error = Some(format!("{e:#}")),
        }
    }

    /// `d` on a provider or a key, and the remove button: asks once, then removes.
    fn remove_selected(&mut self) {
        let store = self.store.clone();
        let Some(d) = self.providers() else { return };
        let target = match &d.view {
            View::List => d.list.get(d.selected).map(|p| (p.id.clone(), None)),
            View::Detail(id) => match d.rows(id).get(d.selected) {
                Some(Row::Key(label)) => Some((id.clone(), Some(label.clone()))),
                Some(Row::Remove) => Some((id.clone(), None)),
                _ => None,
            },
            _ => None,
        };
        let Some((id, account)) = target else { return };
        if d.confirm != Some(d.selected) {
            d.confirm = Some(d.selected);
            return;
        }
        d.confirm = None;
        // Signed-in accounts are signed out at the vendor too.
        if Providers::signs_in(&id) {
            return self.sign_out(id, account);
        }
        let result = match &account {
            Some(label) => crate::providers::account_remove(&store, &id, label),
            None => remove_provider(&store, &id),
        };
        if let Err(e) = result {
            d.error = Some(format!("{e:#}"));
            return;
        }
        if account.is_none() && matches!(d.view, View::Detail(_)) {
            d.back();
        }
        self.resolver.forget(&id);
        self.reload_providers();
        match account {
            Some(label) => self.toast(format!("removed key `{label}` from {id}"), Level::Info),
            None => {
                self.toast(format!("removed {id}"), Level::Info);
                self.has_providers = self.providers().is_some_and(|d| !d.list.is_empty());
                if self.model.as_deref().is_some_and(|m| m.split('/').next() == Some(id.as_str())) {
                    self.session = None;
                    self.model = None;
                }
            }
        }
    }

    fn refresh_models(&mut self) {
        let creds = match self.store.load_credentials() {
            Ok(c) => c,
            Err(e) => return self.toast(format!("{e:#}"), Level::Error),
        };
        let tx = self.bg_tx.clone();
        let store = self.store.clone();
        let Some(d) = self.providers() else { return };
        let View::Detail(id) = &d.view else { return };
        let Some(p) = d.provider(id).cloned() else { return };
        d.busy = Some("fetching models".into());
        d.error = None;
        tokio::spawn(async move {
            let result = fetch_models(&store, &p, &creds).await.map_err(|e| format!("{e:#}"));
            let _ = tx.send(Bg::Refreshed { provider: p.id, result });
        });
    }

    fn submit_form(&mut self) {
        let tx = self.bg_tx.clone();
        let Some(d) = self.providers() else { return };
        match &mut d.view {
            View::AddProvider(form, preset) => {
                let preset = *preset;
                // What the form asks depends on the provider; see `Providers::choose`.
                let (url, key, name, protocol) = match preset {
                    None => (form.value(0), form.value(1), form.value(2), None),
                    Some(p) if p.local() => (form.value(0), String::new(), form.value(1), Some(p.protocol)),
                    Some(p) => (p.url.to_owned(), form.value(0), form.value(1), Some(p.protocol)),
                };
                let name = match (name.is_empty(), preset) {
                    (true, Some(p)) => p.id.to_owned(),
                    _ => name,
                };
                let missing = match preset {
                    Some(p) if !p.local() && key.is_empty() => Some("paste your API key"),
                    _ if url.is_empty() => Some("endpoint URL is required"),
                    _ => None,
                };
                if let Some(e) = missing {
                    form.focus = 0;
                    d.error = Some(e.into());
                    return;
                }
                d.busy = Some("probing the endpoint, fetching models".into());
                d.error = None;
                let store = self.store.clone();
                tokio::spawn(async move {
                    let mut result =
                        sqwrt_providers::discover(&client(), &url, &key, protocol).await.map_err(|e| format!("{e:#}"));
                    if let Ok(found) = &mut result {
                        crate::providers::enrich(&store, true, &found.base_url, &mut found.models).await;
                    }
                    let _ = tx.send(Bg::Probed { result, key, name });
                });
            }
            View::AddKey(id, form) => {
                let key = form.value(0);
                let label = Some(form.value(1)).filter(|l| !l.is_empty()).unwrap_or_else(|| form.fields[1].placeholder.clone());
                let Some(p) = d.list.iter().find(|p| &p.id == id) else { return };
                let error = if key.is_empty() {
                    Some("paste a key".to_owned())
                } else if p.accounts.contains(&label) {
                    Some(format!("`{id}` already has a key `{label}`"))
                } else {
                    None
                };
                if let Some(e) = error {
                    d.error = Some(e);
                    return;
                }
                let (protocol, base_url, provider) = (p.protocol, p.base_url.clone(), id.clone());
                d.busy = Some("checking the key".into());
                d.error = None;
                tokio::spawn(async move {
                    let result = sqwrt_providers::list_models(&client(), protocol, &base_url, &key, "")
                        .await
                        .map(|_| ())
                        .map_err(|e| format!("key rejected: {e}"));
                    let _ = tx.send(Bg::KeyChecked { provider, label, key, result });
                });
            }
            _ => {}
        }
    }

    fn on_overlay_key(&mut self, key: KeyEvent) {
        match &self.overlay {
            Some(Overlay::Help(_)) => self.on_help_key(key),
            Some(Overlay::Models(_)) => self.on_models_key(key),
            Some(Overlay::Effort(_)) => self.on_effort_key(key),
            Some(Overlay::Providers(_)) => self.on_providers_key(key),
            Some(Overlay::Sessions(_)) => self.on_sessions_key(key),
            Some(Overlay::Memory { .. }) => self.on_memory_key(key),
            Some(Overlay::Trail { .. }) => self.on_trail_key(key),
            Some(Overlay::Skills(_)) => self.on_skills_key(key),
            Some(Overlay::Mcp(_)) => self.on_mcp_key(key),
            Some(Overlay::Agents(..)) => self.on_agents_key(key),
            Some(Overlay::Hooks(_)) => self.on_hooks_key(key),
            Some(Overlay::Rewind(_)) => self.on_rewind_key(key),
            None => {}
        }
    }

    fn on_help_key(&mut self, key: KeyEvent) {
        let Some(Overlay::Help(sel)) = &mut self.overlay else { return };
        let n = COMMANDS.len();
        match key.code {
            KeyCode::Up => *sel = (*sel + n - 1) % n,
            KeyCode::Down | KeyCode::Tab => *sel = (*sel + 1) % n,
            KeyCode::Enter => {
                let i = *sel;
                self.help_run(i);
            }
            _ => self.overlay = None,
        }
    }

    fn help_run(&mut self, i: usize) {
        self.overlay = None;
        if let Some((cmd, _)) = COMMANDS.get(i) {
            self.command(cmd);
        }
    }

    // ── mouse ───────────────────────────────────────────────────────────

    fn hit_at(&self, x: u16, y: u16) -> Option<Hit> {
        self.hits.iter().rev().find(|(r, _)| r.contains(Position { x, y })).map(|(_, h)| *h)
    }

    fn on_mouse(&mut self, m: MouseEvent) {
        let in_popup = self.popup.is_some_and(|r| r.contains(Position { x: m.column, y: m.row }));
        let popup_open = self.overlay.is_some();
        // Under a popup only the popup itself is live.
        let hit = self.hit_at(m.column, m.row).filter(|_| in_popup || !popup_open);
        let scroll = match m.kind {
            MouseEventKind::ScrollUp => -1,
            MouseEventKind::ScrollDown => 1,
            _ => 0,
        };
        if scroll != 0 {
            // What was selected scrolls away from under the highlight.
            self.selection = None;
            match &mut self.overlay {
                Some(Overlay::Models(p)) => {
                    let n = p.filtered().len();
                    p.selected = p.selected.saturating_add_signed(scroll).min(n.saturating_sub(1));
                }
                Some(Overlay::Effort(p)) => p.step(scroll),
                Some(Overlay::Providers(d)) => d.select(d.selected.saturating_add_signed(scroll)),
                Some(Overlay::Help(sel)) => {
                    *sel = sel.saturating_add_signed(scroll).min(COMMANDS.len() - 1);
                }
                Some(Overlay::Skills(sel)) => {
                    *sel = sel.saturating_add_signed(scroll).min(self.skills.len().saturating_sub(1));
                }
                Some(Overlay::Rewind(sel)) => {
                    *sel = sel.saturating_add_signed(scroll).min(self.marks.len().saturating_sub(1));
                }
                Some(Overlay::Mcp(sel)) => {
                    *sel = sel.saturating_add_signed(scroll).min(self.mcp.servers().len().saturating_sub(1));
                }
                Some(Overlay::Hooks(sel)) => {
                    *sel = sel.saturating_add_signed(scroll).min(self.hooks.hooks().len().saturating_sub(1));
                }
                Some(Overlay::Agents(defs, sel)) => *sel = sel.saturating_add_signed(scroll).min(defs.len().saturating_sub(1)),
                Some(Overlay::Sessions(p)) => {
                    let n = p.filtered().len();
                    p.selected = p.selected.saturating_add_signed(scroll).min(n.saturating_sub(1));
                }
                Some(Overlay::Memory { .. }) => {
                    let n = self.memories().len();
                    if let Some(Overlay::Memory { selected, confirm }) = &mut self.overlay {
                        (*selected, *confirm) = (selected.saturating_add_signed(scroll).min(n.saturating_sub(1)), false);
                    }
                }
                Some(Overlay::Trail { .. }) => {
                    let data = self.trail();
                    let n = data.files.len() + data.dead_ends.len();
                    if let Some(Overlay::Trail { selected, confirm }) = &mut self.overlay {
                        (*selected, *confirm) = (selected.saturating_add_signed(scroll).min(n.saturating_sub(1)), false);
                    }
                }
                None if matches!(hit, Some(Hit::Command(_))) => {
                    let n = self.suggestions().len();
                    self.command_choice = self.command_choice.min(n.saturating_sub(1)).saturating_add_signed(scroll).min(n.saturating_sub(1));
                }
                None => self.scroll = self.scroll.saturating_add_signed(-scroll * 3),
            }
            return;
        }
        match m.kind {
            // Hovering a row selects it, like a menu.
            MouseEventKind::Moved => {
                if let Some(Hit::Command(i)) = hit {
                    self.command_choice = i;
                }
                if let Some(Hit::Approve(d)) = hit {
                    self.approval_choice = APPROVAL_CHOICES.iter().position(|c| *c == d).unwrap_or(0);
                }
                if let Some(Hit::Row(i)) = hit {
                    match &mut self.overlay {
                        Some(Overlay::Models(p)) => p.selected = i,
                        Some(Overlay::Effort(p)) => p.choice = i.min(p.stops() - 1),
                        Some(Overlay::Providers(d)) if d.selected != i => d.select(i),
                        Some(Overlay::Help(sel))
                        | Some(Overlay::Skills(sel))
                        | Some(Overlay::Mcp(sel))
                        | Some(Overlay::Hooks(sel))
                        | Some(Overlay::Rewind(sel))
                        | Some(Overlay::Agents(_, sel)) => *sel = i,
                        Some(Overlay::Sessions(p)) => p.selected = i,
                        Some(Overlay::Memory { selected, confirm }) if *selected != i => (*selected, *confirm) = (i, false),
                        Some(Overlay::Trail { selected, confirm }) if *selected != i => (*selected, *confirm) = (i, false),
                        _ => {}
                    }
                }
            }
            MouseEventKind::Down(MouseButton::Left) => {
                self.selection = None;
                if popup_open && !in_popup {
                    self.overlay = None;
                    return;
                }
                let at = Position { x: m.column, y: m.row };
                if !popup_open && self.transcript.0.contains(at) {
                    // Pressing in the transcript may start a selection; the
                    // click it would be happens on release if nothing moved.
                    self.selection = Some(Selection { anchor: (m.column, m.row), head: (m.column, m.row), dragged: false });
                    self.pending_click = hit;
                    return;
                }
                if let Some(hit) = hit {
                    self.click(hit);
                }
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                let area = self.transcript.0;
                if let Some(s) = &mut self.selection {
                    let x = m.column.clamp(area.x, area.right().saturating_sub(1));
                    let y = m.row.clamp(area.y, area.bottom().saturating_sub(1));
                    s.head = (x, y);
                    s.dragged |= s.head != s.anchor;
                }
            }
            MouseEventKind::Up(MouseButton::Left) => match self.selection {
                Some(s) if s.dragged => {
                    self.pending_click = None;
                    let text = s.text(&self.transcript);
                    if !text.trim().is_empty() {
                        if !cfg!(test) {
                            copy(&text);
                        }
                        let n = text.chars().count();
                        self.toast(format!("copied {n} character{}", if n == 1 { "" } else { "s" }), Level::Info);
                        self.copied = Some(text);
                    }
                }
                Some(_) => {
                    self.selection = None;
                    if let Some(hit) = self.pending_click.take() {
                        self.click(hit);
                    }
                }
                None => {}
            },
            _ => {}
        }
    }

    fn click(&mut self, hit: Hit) {
        match hit {
            Hit::Row(i) => match &mut self.overlay {
                Some(Overlay::Help(_)) => self.help_run(i),
                Some(Overlay::Skills(_)) => self.pick_skill(i),
                Some(Overlay::Mcp(_)) => self.reconnect_mcp(i),
                Some(Overlay::Sessions(p)) => {
                    p.selected = i;
                    self.pick_session();
                }
                // A click selects; a second click on the same fact asks to forget it.
                Some(Overlay::Memory { selected, confirm }) => {
                    if *selected == i {
                        self.forget_selected();
                    } else {
                        (*selected, *confirm) = (i, false);
                    }
                }
                Some(Overlay::Trail { selected, confirm }) => {
                    if *selected == i {
                        self.forget_trail_selected();
                    } else {
                        (*selected, *confirm) = (i, false);
                    }
                }
                Some(Overlay::Models(p)) => {
                    p.selected = i;
                    self.pick_model();
                }
                Some(Overlay::Effort(p)) => {
                    p.choice = i.min(p.stops() - 1);
                    self.pick_effort();
                }
                Some(Overlay::Providers(d)) => {
                    if d.busy.is_some() {
                        return;
                    }
                    // Keep a pending confirmation when the same row is clicked again.
                    if d.selected != i {
                        d.select(i);
                    }
                    self.activate_row();
                }
                _ => {}
            },
            Hit::Field(i) => {
                if let Some(Providers { view: View::AddProvider(f, _) | View::AddKey(_, f), .. }) = self.providers() {
                    f.focus = i;
                }
            }
            Hit::Submit if matches!(self.overlay, Some(Overlay::Hooks(_))) => self.trust_hooks(),
            Hit::Submit if matches!(self.overlay, Some(Overlay::Mcp(_))) => self.trust_mcp(),
            Hit::Submit => {
                if self.providers().is_some_and(|d| matches!(d.view, View::Risk(_))) {
                    self.activate_risk();
                } else if self.providers().is_some_and(|d| d.busy.is_none()) {
                    self.submit_form();
                }
            }
            Hit::Back => {
                if let Some(d) = self.providers() {
                    d.back();
                }
            }
            Hit::Close => self.overlay = None,
            Hit::Command(i) => self.run_suggestion(i),
            Hit::Approve(decision) => self.decide(decision),
            Hit::Tool(i) => {
                if let Some(Entry { kind: EntryKind::Tool { open, call_id, owner: None, .. }, rev }) = self.entries.get_mut(i) {
                    *open = !*open;
                    *rev += 1;
                    let task = call_id.clone();
                    self.touch_owned(&task);
                } else if let Some(Entry { kind: EntryKind::Tool { open, .. }, rev }) = self.entries.get_mut(i) {
                    *open = !*open;
                    *rev += 1;
                }
            }
            Hit::Mascot => self.poked_at = Some(self.tick),
            Hit::Mode => self.cycle_mode(),
            Hit::McpServer(i) => self.overlay = Some(Overlay::Mcp(i)),
            Hit::Fold(section) => self.fold(section),
            Hit::Effort => self.open_effort(),
            Hit::Model => {
                if self.has_providers {
                    self.open_models();
                } else {
                    self.open_providers();
                }
            }
        }
    }
}

/// A stretch of the transcript between where the mouse was pressed and
/// where it is now, in screen cells, in reading order once normalised.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Selection {
    pub anchor: (u16, u16),
    pub head: (u16, u16),
    /// Whether the mouse moved; a press and release in place is a click.
    pub dragged: bool,
}

impl Selection {
    /// Start and end, start first (row, then column).
    pub fn ordered(&self) -> ((u16, u16), (u16, u16)) {
        let key = |p: (u16, u16)| (p.1, p.0);
        if key(self.anchor) <= key(self.head) { (self.anchor, self.head) } else { (self.head, self.anchor) }
    }

    /// Whether the cell at `(x, y)` is selected.
    pub fn covers(&self, x: u16, y: u16) -> bool {
        let ((sx, sy), (ex, ey)) = self.ordered();
        (sy..=ey).contains(&y) && (y != sy || x >= sx) && (y != ey || x <= ex)
    }

    /// The selected text of the transcript's rows, without the indent the
    /// transcript adds and without trailing blanks.
    pub fn text(&self, (area, rows): &(Rect, Vec<String>)) -> String {
        let ((sx, sy), (ex, ey)) = self.ordered();
        let mut lines = Vec::new();
        for y in sy..=ey {
            let row = rows.get(y.saturating_sub(area.y) as usize).map_or("", String::as_str);
            let from = if y == sy { (sx - area.x) as usize } else { 0 };
            let to = if y == ey { (ex - area.x) as usize + 1 } else { usize::MAX };
            // The first row counts from its own column, so the indent below
            // is measured against where the text really starts.
            let lead = " ".repeat(from.min(columns(row, 0, from).len()));
            lines.push(format!("{lead}{}", columns(row, from, to)).trim_end().to_owned());
        }
        let indent = lines.iter().filter(|l| !l.is_empty()).map(|l| l.len() - l.trim_start().len()).min().unwrap_or(0);
        lines.iter().map(|l| l.get(indent..).unwrap_or("")).collect::<Vec<_>>().join("\n")
    }
}

/// The part of `s` between display columns `from` and `to`.
fn columns(s: &str, from: usize, to: usize) -> String {
    use unicode_width::UnicodeWidthChar;
    let mut out = String::new();
    let mut col = 0;
    for ch in s.chars() {
        if col >= to {
            break;
        }
        if col >= from {
            out.push(ch);
        }
        col += ch.width().unwrap_or(0);
    }
    out
}

/// Transcript entries for a saved conversation: prompts, replies, and tool
/// cards with their results.
fn replay(history: &[Message]) -> Vec<EntryKind> {
    let mut out: Vec<EntryKind> = Vec::new();
    for m in history {
        for block in &m.content {
            match (m.role, block) {
                (Role::User, ContentBlock::Text { text }) => out.push(EntryKind::User(text.clone())),
                (Role::Assistant, ContentBlock::Text { text }) => out.push(EntryKind::Assistant(text.clone())),
                (_, ContentBlock::ToolUse { id, name, input }) => out.push(EntryKind::Tool {
                    call_id: id.clone(),
                    tool: name.clone(),
                    input: input.clone(),
                    // Until its result shows up it never finished.
                    state: ToolState::Done { ok: false },
                    output: "interrupted".into(),
                    open: false,
                    owner: None,
                }),
                // Kept for the model, not shown.
                (_, ContentBlock::Reasoning(_)) => {}
                // A picture a tool handed over is told by its card, not attached by the user.
                (_, ContentBlock::Image(_)) if m.content.iter().any(|b| matches!(b, ContentBlock::ToolResult { .. })) => {}
                (_, ContentBlock::Image(_)) => match out.last_mut() {
                    Some(EntryKind::User(text)) => text.push_str(&format!("\n{IMAGE_MARK} image")),
                    _ => out.push(EntryKind::User(format!("{IMAGE_MARK} image"))),
                },
                (_, ContentBlock::ToolResult { tool_use_id, content, is_error }) => {
                    let card = out.iter_mut().rev().find_map(|e| match e {
                        EntryKind::Tool { call_id, state, output, .. } if call_id == tool_use_id => Some((state, output)),
                        _ => None,
                    });
                    if let Some((state, output)) = card {
                        *state = ToolState::Done { ok: !is_error };
                        *output = content.clone();
                    }
                }
            }
        }
    }
    out
}

/// Put `text` on the clipboard through the terminal (OSC 52), which works
/// over SSH too where the terminal supports it.
/// How an attached picture shows in the transcript and on the prompt.
pub const IMAGE_MARK: &str = "▣";

/// A path from a paste: as typed, quoted, `~/`, or a `file://` URL as file
/// managers drop them. None unless it names a file that exists.
fn dropped_path(line: &str) -> Option<PathBuf> {
    let line = line.trim().trim_matches(|c| c == '\'' || c == '"');
    let line = line.strip_prefix("file://").map_or_else(|| line.to_owned(), percent_decode);
    // A shell-escaped drop: `my\ shot.png`.
    let line = line.replace("\\ ", " ");
    let path = match line.strip_prefix("~/") {
        Some(rest) => PathBuf::from(std::env::var_os("HOME")?).join(rest),
        None => PathBuf::from(line),
    };
    path.is_file().then_some(path)
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = bytes.get(i + 1..i + 3).and_then(|h| u8::from_str_radix(std::str::from_utf8(h).ok()?, 16).ok());
        match (bytes[i], hex) {
            (b'%', Some(b)) => {
                out.push(b);
                i += 3;
            }
            (b, _) => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The image on the desktop's clipboard, through its own tool.
fn clipboard_image() -> Option<Vec<u8>> {
    if cfg!(test) {
        return None;
    }
    use std::process::{Command, Stdio};
    let tries: [(&str, &[&str]); 3] = [
        ("wl-paste", &["--no-newline", "--type", "image/png"]),
        ("xclip", &["-selection", "clipboard", "-t", "image/png", "-o"]),
        ("pngpaste", &["-"]),
    ];
    tries.iter().find_map(|(tool, args)| {
        let out = Command::new(tool).args(*args).stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
        (out.status.success() && Image::from_bytes(&out.stdout).is_ok()).then_some(out.stdout)
    })
}

fn copy(text: &str) {
    use base64::Engine;
    use std::io::Write;
    use std::process::{Command, Stdio};
    // A terminal that does not speak OSC 52 drops it silently, which leaves
    // the old clipboard in place, so the desktop's own tool is asked too.
    for (tool, args) in [
        ("wl-copy", &[][..]),
        ("xclip", &["-selection", "clipboard"][..]),
        ("xsel", &["--clipboard", "--input"][..]),
    ] {
        let Ok(mut child) = Command::new(tool).args(args).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null()).spawn()
        else {
            continue;
        };
        if let Some(mut pipe) = child.stdin.take() {
            let _ = pipe.write_all(text.as_bytes());
        }
        break;
    }
    let b64 = base64::engine::general_purpose::STANDARD.encode(text);
    let mut out = std::io::stdout();
    let _ = write!(out, "\x1b]52;c;{b64}\x07");
    let _ = out.flush();
}
