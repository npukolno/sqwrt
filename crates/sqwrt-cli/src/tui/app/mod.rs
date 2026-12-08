//! TUI state and everything that changes it. Rendering lives in `view`.

mod approval;
mod aside;
mod attach;
mod clipboard;
mod discover;
mod events;
mod export;
mod keys;
mod lang;
mod mention;
mod mouse;
mod overlays;
mod permissions;
mod providers;
mod screens;
mod session;
mod usage;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use crossterm::event::{
    Event as TermEvent, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::{Position, Rect, Size};
use ratatui::text::Line;
use serde_json::Value;
use sqwrt_core::SessionHandle;
use sqwrt_llm::{ContentBlock, Effort, Image, Message, Role, Tokens};
use sqwrt_mcp::{Mcp, Status};
use sqwrt_protocol::{Event, EventKind, Mode, Op, SessionId};
use sqwrt_providers::{Discovered, ModelInfo, Store};
use tokio::sync::mpsc::UnboundedSender;

use clipboard::{clipboard_image, copy};
use mention::Suggesting;
pub use approval::{Asked, RulesEdit};
pub use mouse::Selection;
pub use sqwrt_tools::builtin::TodoStatus;
pub use usage::{Answer, Plans};

use super::dialog::{self, EffortPicker, Palette, PaletteItem, Pick, Picker, Providers, Risk, Row, SignIn, View};
use super::input::Input;
use super::keymap::{self, Action, Place};
use super::mascot::{Clock, Fullness, Look, Mood, POKE_TICKS, Pace};
use super::memo::Memo;
use super::pictures::Pictures;
use super::screen::{Screen, Tab, Target};
use crate::agent::{self, StoreResolver};
use crate::context::{Context, Scope};
use crate::hooks::HookRunner;
use crate::i18n::{plural, t, tr};
use crate::skills::Skill;
use crate::trail::{self, Kind};
use crate::providers::{
    client, fetch_models, id_from_url, remove_provider, save_account, save_new_provider, set_strategy,
};

/// What the approval panel's buttons answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Choice {
    Allow,
    /// Allow it and calls like it from now on, kept in the settings.
    Always,
    /// Allow it and calls like it for the rest of this session.
    Session,
    Deny,
}

/// The commands and what each does, in English: shown through `tr_static`.
pub const COMMANDS: [(&str, &str); 25] = [
    ("/model", "switch model"),
    ("/effort", "how hard the model thinks (ctrl+t)"),
    ("/providers", "add and manage providers"),
    ("/resume", "pick up a past session from this folder"),
    ("/new", "start a fresh session"),
    ("/compact", "summarize the conversation to free context"),
    ("/expand", "show full tool output (ctrl+o)"),
    ("/help", "keys and commands"),
    ("/memory", "instructions and remembered facts"),
    ("/trail", "files the agent worked with and what failed"),
    ("/skills", "skills this folder can use"),
    ("/agents", "subagents the model can hand work to"),
    ("/mcp", "MCP servers and their tools"),
    ("/hooks", "commands run at points of the agent loop"),
    ("/discover", "find skills and MCP servers, and install them"),
    ("/permissions", "what calls may do without asking, and the sandbox"),
    ("/rewind", "go back to before a prompt: conversation, files or both"),
    ("/usage", "what your signed-in plans have used of their limits"),
    ("/stats", "prompts by day across every folder's sessions"),
    ("/diff", "what changed in the files since the session began"),
    ("/tasks", "subagents at work and commands in the background"),
    ("/copy", "copy the last reply"),
    ("/export", "write the conversation to a Markdown file"),
    ("/lang", "the language sqwrt speaks: English or Russian"),
    ("/quit", "exit"),
];

const TOAST_TTL: Duration = Duration::from_secs(4);
/// A turn longer than this is one the user has likely looked away from.
const UNATTENDED: Duration = Duration::from_secs(60);
/// How old a provider's model list may get before it is fetched anew.
const MODELS_TTL: Duration = Duration::from_secs(24 * 60 * 60);
/// How long Sqwrtik stays happy or sad after a turn ends.
const MOOD_TTL: Duration = Duration::from_millis(2500);
/// Ticks between the stamps that catch what changes by themselves: a
/// second's worth.
const STAMP_TICKS: usize = 12;

/// Results of background work started by the UI.
pub enum Bg {
    Probed { result: Result<Discovered, String>, key: String, name: String },
    KeyChecked { provider: String, label: String, key: String, result: Result<(), String> },
    Refreshed { provider: String, result: Result<Vec<ModelInfo>, String> },
    /// A list that had gone stale was fetched anew, unasked.
    Listed { provider: String, models: Vec<ModelInfo> },
    /// The sign-in's browser link is ready.
    SignInUrl { url: String, code: Option<String>, polls: bool, paste_only: bool },
    /// A pasted address that did not work; the sign-in goes on.
    SignInBadPaste { error: String },
    SignedIn { result: Result<crate::signin::SignedIn, String> },
    /// One account (or, for None, every account) signed out; whether
    /// OpenAI confirmed it.
    SignedOut { provider: String, label: Option<String>, result: Result<bool, String> },
    /// What changed in the files since a point, as a patch.
    Changed { since: String, result: Result<String, String> },
    /// A `!command` ended: its card, what it printed, whether it went well.
    Ran { call_id: String, output: String, ok: bool },
    /// What the catalogs have for `query`, each or why it did not answer.
    Found {
        query: String,
        skills: Result<Vec<crate::market::skills::Listed>, String>,
        servers: Result<Vec<crate::market::servers::Listed>, String>,
    },
    /// What installing the thing being looked at comes to.
    Offered { result: Result<super::screen::Offer, String> },
    /// What a provider's accounts said of their plans' limits, by label.
    Usage { provider: String, answers: Vec<(String, Result<Option<sqwrt_providers::Usage>, String>)> },
    /// What was done in every folder's sessions.
    Counted(crate::sessions::Activity),
    /// The folder's files, for naming one with `@`.
    Files(Vec<String>),
}

/// Something on screen the mouse can click, recorded by the view each frame.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Hit {
    /// A row of the open popup's list.
    Row(usize),
    /// A tab of the open screen.
    Tab(usize),
    /// A picture waiting to go with the prompt.
    Attachment(usize),
    /// A picture in a tool's card: the entry, and which of its pictures.
    Picture(usize, usize),
    /// One of the sessions the start of a new one lists.
    Recent(usize),
    /// A field of the open popup's form.
    Field(usize),
    Submit,
    Back,
    Close,
    /// A row of the command suggestions.
    Command(usize),
    Approve(Choice),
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
    /// What they were saved as, which tells what changed since.
    pub saved: Option<String>,
}

pub enum EntryKind {
    Welcome,
    User(String),
    Assistant(String),
    /// What the model showed of its thinking before it answered.
    Thought {
        text: String,
        /// When it began, while it goes on.
        since: Option<Instant>,
        /// How long it took, once it ended; a replayed one does not know.
        took: Option<Duration>,
        open: bool,
    },
    Tool {
        call_id: String,
        tool: String,
        input: Value,
        state: ToolState,
        output: String,
        open: bool,
        /// Pictures it handed over with its result.
        images: Vec<Image>,
        /// For a subagent's call: the `task` call it works for.
        owner: Option<String>,
    },
    /// `times` it was said in a row.
    Notice { text: String, level: Level, times: u32 },
}

impl EntryKind {
    /// A tool's card as a call starts it: nothing it printed yet, closed,
    /// no pictures; `owner` is the task of the subagent that made it.
    pub fn card(call_id: impl Into<String>, tool: impl Into<String>, input: Value, state: ToolState, owner: Option<String>) -> Self {
        let (call_id, tool) = (call_id.into(), tool.into());
        EntryKind::Tool { call_id, tool, input, state, output: String::new(), open: false, images: Vec::new(), owner }
    }

    /// The card with what the tool printed.
    pub fn printed(mut self, text: impl Into<String>) -> Self {
        if let EntryKind::Tool { output, .. } = &mut self {
            *output = text.into();
        }
        self
    }

    /// The card opened, its output in full.
    pub fn opened(mut self) -> Self {
        if let EntryKind::Tool { open, .. } = &mut self {
            *open = true;
        }
        self
    }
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
    /// Tabs of lists: what the agent is extended with, what was said and
    /// learned in this folder, or the commands and keys.
    Screen(Screen),
    /// One picture, as big as fits.
    Picture(Image),
    /// One box that finds commands, skills, models and sessions.
    Palette(Palette),
    /// Text to read through: what changed in the files.
    Pager(Pager),
}


/// Text longer than the screen, and where in it the reader is.
pub struct Pager {
    pub title: String,
    pub lines: Vec<String>,
    /// The first line in view.
    pub top: usize,
    /// How many lines the last frame had room for.
    pub rows: std::cell::Cell<usize>,
}

impl Pager {
    pub fn new(title: String, text: &str) -> Self {
        Self { title, lines: text.lines().map(str::to_owned).collect(), top: 0, rows: Default::default() }
    }

    /// Move by `by` lines, no further than leaves the last one at the bottom.
    pub fn scroll(&mut self, by: isize) {
        self.top = self.top.saturating_add_signed(by).min(self.lines.len().saturating_sub(self.rows.get()));
    }
}

/// A search for text in the transcript.
#[derive(Default)]
pub struct Find {
    pub query: String,
    /// Which of the lines that have it is the current one.
    pub at: usize,
    /// How many lines have it, as of the last frame.
    pub count: usize,
    /// The current one is to be scrolled into view.
    pub jump: bool,
}

/// The transcript as the last frame laid it out, for moving about in it.
#[derive(Default)]
pub struct Outline {
    /// Its lines in all, and how many fit in view.
    pub total: usize,
    pub height: usize,
    /// The width they were wrapped to.
    pub width: usize,
    /// The line each of the user's prompts begins at.
    pub prompts: Vec<usize>,
}

#[derive(Default)]
pub struct Cached {
    /// Whether the lines were made at all: a card folded away has none.
    pub drawn: bool,
    pub rev: u64,
    pub width: usize,
    pub expand: bool,
    pub around: Around,
    pub lines: Vec<Line<'static>>,
    /// Pictures that go over blank lines left for them.
    pub pictures: Vec<Placed>,
    /// Lines that answer a click, by their number.
    pub links: Vec<(usize, Hit)>,
}

/// What a tool card's lines show of the cards around it: for a subagent's
/// card whether its task has finished and is open, for a task's card how
/// many calls its subagent made.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct Around {
    pub task: (bool, bool),
    pub uses: usize,
}

/// Where a picture of an entry goes among its lines.
#[derive(Clone, Copy)]
pub struct Placed {
    /// The first of the lines left blank for it.
    pub line: usize,
    /// Which of the entry's pictures it is.
    pub image: usize,
    pub size: Size,
}

/// What a frame writes down of where it put things, for the mouse and the
/// keys that act on what is on screen, and what it is asked to do next.
#[derive(Default)]
pub struct Drawn {
    /// Clickable areas of the last frame, topmost last.
    pub hits: Vec<(Rect, Hit)>,
    /// Where the open popup was drawn.
    pub popup: Option<Rect>,
    /// Where the transcript was drawn and what each of its rows is, for
    /// selecting: an entry and a line of it in `cache`, or a blank between.
    pub transcript: (Rect, Vec<(usize, usize)>),
    /// Where the transcript's lines were at the last frame.
    pub outline: Outline,
    /// The terminal's width at the last frame.
    pub width: u16,
    /// An entry the next frame is to scroll to.
    pub goto: Option<usize>,
}

/// Selecting in the transcript with the mouse.
#[derive(Default)]
pub struct Pointer {
    /// Text being selected with the mouse in the transcript.
    pub selection: Option<Selection>,
    /// A click in the transcript waits for the release: a drag selects instead.
    pending_click: Option<Hit>,
    /// What the last selection (or `/copy`) copied.
    pub copied: Option<String>,
}

/// Sqwrtik's clock, and what his moods began with.
pub struct Sqwrtik {
    pub tick: usize,
    /// Happy or sad for a moment after a turn ends.
    mood_flash: Option<(Mood, Instant)>,
    /// The mood Sqwrtik is in and the tick it began, for his animations.
    mood_start: (Mood, usize),
    /// The tick he was last clicked.
    poked_at: Option<usize>,
}

impl Default for Sqwrtik {
    fn default() -> Self {
        Self { tick: 0, mood_flash: None, mood_start: (Mood::Idle, 0), poked_at: None }
    }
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

    /// Visual lines scrolled up from the bottom; 0 follows new output.
    pub scroll: usize,
    pub expand_tools: bool,
    pub quit: bool,
    /// Sqwrtik's clock and moods.
    pub sqwrtik: Sqwrtik,

    pub has_providers: bool,
    /// Skills visible from this folder, for `/name` and the skills popup.
    pub skills: Vec<Skill>,
    /// Subagents the model can start from this folder, and the project's
    /// that wait for trust, for their tab.
    pub agents: crate::agents::Agents,
    /// MCP servers of this folder, shared by every session.
    pub mcp: Arc<Mcp>,
    /// Hooks of this folder, shared by every session.
    pub hooks: Arc<HookRunner>,
    /// The sandbox commands run in, or why there is none.
    pub sandbox: Result<Arc<sqwrt_tools::Sandbox>, crate::sandbox::Off>,
    /// The same, as the sessions hold it: one put in it reaches them at
    /// their next call.
    confined: sqwrt_tools::SandboxSlot,
    /// Language servers of this folder, shared by every session.
    lsp: Option<Arc<sqwrt_tools::lsp::Lsp>>,
    /// The permission rules saved for this project, shared by every session.
    pub rules: crate::permissions::Saved,
    /// What the core said of each call waiting for a yes, by its id: the
    /// rules "always" would keep, and whether any rule could.
    approval_rules: std::collections::HashMap<String, Asked>,
    /// The rules of an "always" being written before they are kept.
    pub approval_edit: Option<RulesEdit>,
    /// What "this session" allowed, for `/permissions` to show.
    pub session_rules: Vec<String>,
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
    /// What the approval panel shows of the call, for a stamp and a width.
    pub asking: Memo<(u64, u16), std::rc::Rc<[String]>>,
    /// The highlighted row of the command suggestions.
    pub command_choice: usize,
    /// A ChatGPT sign-in in flight and where a pasted address goes.
    sign_in: Option<(tokio::task::JoinHandle<()>, UnboundedSender<String>)>,
    /// Subagents: their session and the `task` call they work for.
    children: crate::front::Family,
    /// Context use of the last response: tokens used, window.
    pub context: Option<(u64, u64)>,
    /// What the last response said is left of the account's rate limit.
    pub limits: Option<sqwrt_protocol::Limits>,
    /// What the signed-in plans said of their limits, for `/usage`.
    pub plans: Plans,
    /// Tokens the session and its subagents have taken since it started,
    /// summaries included; `/clear` and `/resume` start it over.
    pub spent: Tokens,
    /// Pictures waiting to go with the next prompt, with what to call them.
    pub attachments: Vec<(String, Image)>,
    /// How pictures are drawn in this terminal.
    pub pictures: Pictures,
    /// What `spent` cost in USD, when the models' lists gave prices; each
    /// response is priced at the model it came from.
    pub cost: Option<f64>,
    /// Where the last frame put things, for the mouse and the keys.
    pub drawn: Drawn,
    /// What the mouse is doing in the transcript.
    pub pointer: Pointer,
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
    /// The session's background commands, to list and to kill.
    shells: Option<Arc<sqwrt_tools::Shells>>,
    /// The folder's sessions last worked in, for the start of a new one.
    pub recent: Vec<crate::sessions::Summary>,
    /// The git branch the folder is on.
    pub branch: Option<String>,
    /// The folder's files, for naming one with `@`, and when they were listed.
    files: Option<(Instant, Vec<String>)>,
    /// They are being listed, away from the keys.
    listing: bool,
    /// What the panel under the prompt suggests, for the frames and keys
    /// that ask until the prompt or the app changes.
    suggested: Memo<Suggesting, Vec<(String, String)>>,
    /// What `!commands` printed since the last prompt, to go with the next.
    asides: Vec<String>,
    /// How many `!commands` were run, to tell their cards apart.
    ran: usize,
    /// Whether the terminal has the focus, once it has said; None for
    /// one that does not tell.
    pub focused: Option<bool>,
    /// Something to tell the desktop about, for the event loop to send.
    pub notify: Option<String>,
    /// ctrl+g asked for the prompt to be written in the editor, which
    /// takes the terminal: the event loop's to do.
    pub wants_editor: bool,
    /// The search over the transcript, while it is open.
    pub find: Option<Find>,
    /// When the current session began, for its title until the first prompt.
    pub started: SystemTime,
    /// The name the model gave the current session, once it has.
    named: Option<String>,
    /// Bumped by whatever may change what the app shows: every terminal
    /// event, core event and background result, and about once a second
    /// for what changes by itself (files, the clock). What is built from
    /// the app is kept as long as the stamp stays.
    pub stamp: u64,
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
        let lsp = agent::lsp(&store, sandbox.as_deref().ok());
        let rules = crate::permissions::Saved::load(store.dir(), &cwd);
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
            scroll: 0,
            expand_tools: false,
            quit: false,
            sqwrtik: Sqwrtik::default(),
            has_providers: false,
            skills: Vec::new(),
            agents: Default::default(),
            mcp,
            hooks,
            confined: sqwrt_tools::SandboxSlot::new(sandbox.clone().ok()),
            sandbox,
            lsp,
            rules,
            approval_rules: Default::default(),
            approval_edit: None,
            session_rules: Vec::new(),
            mcp_failed: Vec::new(),
            mode: if yolo { Mode::Bypass } else { Mode::Default },
            yolo,
            approval_reason: None,
            approval_choice: 0,
            asking: Memo::default(),
            command_choice: 0,
            drawn: Drawn::default(),
            pointer: Pointer::default(),
            context: None,
            spent: Tokens::default(),
            limits: None,
            plans: Plans::default(),
            attachments: Vec::new(),
            pictures: Pictures::plain(),
            cost: None,
            children: Default::default(),
            sign_in: None,
            side: None,
            folded: Vec::new(),
            marks: Vec::new(),
            marks_from: 1,
            shells: None,
            recent: Vec::new(),
            branch: None,
            files: None,
            listing: false,
            suggested: Memo::default(),
            asides: Vec::new(),
            ran: 0,
            focused: None,
            notify: None,
            wants_editor: false,
            find: None,
            started: SystemTime::now(),
            named: None,
            stamp: 0,
        };

        app.look_around();
        app.skills = crate::skills::discover(app.store.dir(), &app.cwd);
        app.agents = crate::agents::Agents::load(app.store.dir(), &app.cwd);
        let held = [(app.hooks.untrusted(), t!("hooks"), "/hooks"), (app.agents.untrusted(), t!("subagents"), "/agents"), (app.mcp.untrusted(), t!("MCP servers"), "/mcp")];
        let (what, commands): (Vec<_>, Vec<_>) = held.into_iter().filter(|h| h.0).map(|(_, what, command)| (what, command)).unzip();
        if !what.is_empty() {
            app.toast(t!("this project has {} — {} to review and turn them on", and(&what), and(&commands)), Level::Info);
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
        agent::Shared { mcp: self.mcp.clone(), hooks: self.hooks.clone(), sandbox: self.confined.clone(), lsp: self.lsp.clone(), rules: self.rules.clone() }
    }

    #[cfg(test)]
    pub fn session_id(&self) -> Option<SessionId> {
        self.session.as_ref().map(|s| s.id)
    }

    /// The session's background commands, as they stand.
    pub fn shells(&self) -> Vec<sqwrt_tools::Listed> {
        self.shells.as_ref().map_or(Vec::new(), |s| s.list())
    }

    /// What `!commands` printed that the model has not been told yet.
    #[cfg(test)]
    pub fn asides(&self) -> &[String] {
        &self.asides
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
            match self.sqwrtik.mood_flash {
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
        self.children.tasks().filter(|task| !self.task_card(task).0).count()
    }

    /// The session's title, once there is a prompt: the name the model
    /// gave it, and its first prompt until then.
    pub fn title(&self) -> Option<&str> {
        let first = self.entries.iter().find_map(|e| match &e.kind {
            EntryKind::User(text) => text.lines().find(|l| !l.trim().is_empty()).map(str::trim),
            _ => None,
        })?;
        Some(self.named.as_deref().unwrap_or(first))
    }

    /// What a new session starts by showing: where the folder is in git
    /// and what was last worked on in it.
    pub(super) fn look_around(&mut self) {
        self.recent = agent::sessions(&self.store, &self.cwd).list().into_iter().take(3).collect();
        let head = std::fs::read_to_string(crate::trust::project_root(&self.cwd).join(".git/HEAD")).unwrap_or_default();
        self.branch = match head.trim().strip_prefix("ref: refs/heads/") {
            Some(branch) => Some(branch.to_owned()),
            // Not on a branch: the commit, as git abbreviates it.
            None => head.trim().get(..7).filter(|h| h.chars().all(|c| c.is_ascii_hexdigit())).map(str::to_owned),
        };
    }

    /// What the terminal's title says: whether sqwrt needs the user or is
    /// at work, and on what.
    pub fn window_title(&self) -> String {
        let what = self.title().map(str::to_owned).unwrap_or_else(|| self.cwd.file_name().map_or_else(|| "sqwrt".into(), |n| n.to_string_lossy().into_owned()));
        let what: String = what.chars().take(48).collect();
        match self.mood() {
            Mood::Asking => match self.approval() {
                Some((tool, _)) => format!("● {} · sqwrt", crate::front::question(tool)),
                None => "● sqwrt".to_owned(),
            },
            Mood::Working | Mood::Thinking => format!("◌ {what} · sqwrt"),
            Mood::Idle | Mood::Happy | Mood::Sad => format!("{what} · sqwrt"),
        }
    }

    /// Tell the desktop, when the user is not looking at this terminal:
    /// it lost the focus, or it does not say and the turn was a long one.
    pub(super) fn tell_desktop(&mut self, text: String) {
        let long = self.turn_started.is_some_and(|t| t.elapsed() > UNATTENDED);
        if self.focused == Some(false) || (self.focused.is_none() && long) {
            self.notify = Some(text);
        }
    }

    /// Show or hide the side panel for the rest of the run.
    fn toggle_side(&mut self) {
        let show = !super::side::shown(self.side, self.drawn.width);
        self.side = Some(show);
        if show && !super::side::shown(self.side, self.drawn.width) {
            self.toast(t!("too narrow for the side panel"), Level::Info);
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
        self.sqwrtik.mood_flash = Some((mood, Instant::now()));
        self.sqwrtik.mood_start = (mood, self.sqwrtik.tick);
    }

    /// Where Sqwrtik's animations are.
    pub fn mascot_clock(&self) -> Clock {
        let (mood, start) = self.sqwrtik.mood_start;
        let since = if mood == self.mood() { self.sqwrtik.tick.wrapping_sub(start) } else { 0 };
        let poked = self.sqwrtik.poked_at.map(|p| self.sqwrtik.tick.wrapping_sub(p)).filter(|p| *p < POKE_TICKS);
        Clock { tick: self.sqwrtik.tick, since, poked }
    }

    pub fn toast(&mut self, text: impl Into<String>, level: Level) {
        self.toast = Some(Toast { text: text.into(), level, at: Instant::now() });
    }

    /// Sqwrtik is always alive, so every tick redraws; ratatui only sends the cells that changed.
    pub fn on_tick(&mut self) -> bool {
        self.sqwrtik.tick = self.sqwrtik.tick.wrapping_add(1);
        if self.sqwrtik.tick.is_multiple_of(STAMP_TICKS) {
            self.stamp += 1;
        }
        let mood = self.mood();
        if mood != self.sqwrtik.mood_start.0 {
            self.sqwrtik.mood_start = (mood, self.sqwrtik.tick);
        }
        if self.toast.as_ref().is_some_and(|t| t.at.elapsed() > TOAST_TTL) {
            self.toast = None;
        }
        self.report_mcp_failures();
        true
    }
}

pub use super::input::IMAGE_MARK;

/// What the `n`th picture of a prompt is called: `[Image #1]`.
pub fn image_label(n: usize) -> String {
    format!("{IMAGE_MARK}{n}]")
}

/// `a`, `a and b`, `a, b and c`.
fn and(items: &[&str]) -> String {
    match items {
        [] => String::new(),
        [one] => (*one).to_owned(),
        // Not a template: "{} and {}" would match any text with an "and" in it.
        [rest @ .., last] => format!("{}{}{last}", rest.join(", "), t!(" and ")),
    }
}
