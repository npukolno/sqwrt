use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use futures::StreamExt;
use futures::future::{BoxFuture, join_all};
use sqwrt_llm::{ContentBlock, Effort, LlmError, Message, Provider, Request, Role, StopReason, StreamEvent, Tokens};
use sqwrt_protocol::{ApprovalDecision, Event, EventKind, Mode, Op, SessionId};
use sqwrt_tools::{Children, NestedCall, Risk, SessionLink, Tool, ToolContext, ToolOutput, ToolRegistry};
use serde_json::Value;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::task::JoinHandle;

use crate::compact;
use crate::hooks::{HookEvent, HookOutcome, Hooks, Permission};
use crate::policy::{Policy, Verdict};
use crate::rules::{List, Rule, Rules};
use crate::risk;
use crate::title;

/// What the id of a call made by a running tool starts with, so that
/// those who listen can tell it from the model's own calls.
pub const NESTED: &str = "nested_";

/// Turns a `provider/model` reference into something that can serve it.
pub trait ModelResolver: Send + Sync {
    fn resolve(&self, model_ref: &str) -> Result<(Arc<dyn Provider>, String), String>;

    /// The effort the user chose for this model, when they chose one.
    fn effort(&self, _model_ref: &str) -> Option<Effort> {
        None
    }

    /// The model's context window in tokens, when known.
    fn context_window(&self, _model_ref: &str) -> Option<u64> {
        None
    }

    /// Whether the model takes pictures, when known.
    fn vision(&self, _model_ref: &str) -> Option<bool> {
        None
    }
}

/// Where a session's conversation is kept: every message is handed over the
/// moment it joins the history, so a session can be resumed after a crash.
pub trait Journal: Send + Sync {
    fn record(&self, session: SessionId, message: &Message);

    /// The history was compacted: from now on it is `history`.
    fn compacted(&self, _session: SessionId, _history: &[Message]) {}

    /// A turn ended early because of the work itself (the output limit, the
    /// model stopping, a hook halting it), not an interrupt or a provider
    /// error. Nothing joins the history for it, so this is the only trace.
    fn aborted(&self, _session: SessionId, _reason: &str) {}

    /// The conversation went back: only its first `len` messages remain.
    fn rewound(&self, _session: SessionId, _len: usize) {}

    /// The model named the conversation.
    fn titled(&self, _session: SessionId, _title: &str) {}

    /// A response cost `tokens` on `model` (`provider/model`): the turn's
    /// own, a title's, a summary's, a subagent's.
    fn spent(&self, _session: SessionId, _model: &str, _tokens: Tokens) {}
}

/// Keeps the project's files as they were at each prompt, so that
/// [`Op::Rewind`] can put them back.
pub trait Checkpoints: Send + Sync {
    /// Save the files as they are now and name what was saved. Ok(None)
    /// when files are not saved here; an error is told to the user.
    fn save(&self) -> BoxFuture<'_, Result<Option<String>, String>>;

    /// Put the files back as `saved` has them.
    fn restore<'a>(&'a self, saved: &'a str) -> BoxFuture<'a, Result<Restored, String>>;
}

/// What [`Checkpoints::restore`] did.
pub struct Restored {
    /// The files as they were just before, saved so this can be undone.
    pub before: String,
    /// The paths that changed.
    pub changed: Vec<String>,
}

/// Everything needed to start a session.
pub struct Agent {
    pub provider: Arc<dyn Provider>,
    pub model: String,
    /// Enables [`Op::SetModel`]. Without it model switches are rejected.
    pub resolver: Option<Arc<dyn ModelResolver>>,
    pub tools: ToolRegistry,
    pub policy: Policy,
    pub system: Option<String>,
    pub ctx: ToolContext,
    pub max_tokens: u32,
    /// How hard the model thinks; None leaves it to the model.
    /// [`Op::SetEffort`] changes it.
    pub effort: Option<Effort>,
    pub journal: Option<Arc<dyn Journal>>,
    /// How tool calls get permission; [`Op::SetMode`] changes it.
    pub mode: Mode,
    /// Context window of the model in tokens; None assumes 128k.
    pub context_window: Option<u64>,
    /// User commands run at the loop's hook points.
    pub hooks: Option<Arc<dyn Hooks>>,
    /// Rules allowed for the whole session, as written (a subagent
    /// inherits its parent's); a tool's name allows all of it.
    pub approved: Vec<String>,
    /// Saves the project's files at each prompt; without it only the
    /// conversation can be rewound.
    pub checkpoints: Option<Arc<dyn Checkpoints>>,
    /// Whether the model takes pictures. Only a known no keeps them from
    /// it; the API would refuse the whole conversation for one.
    pub vision: Option<bool>,
    /// Whether the model names the conversation after its first prompt,
    /// which costs a small request beside the first turn.
    pub titles: bool,
}

/// Told to the model with its next prompt when the files went back but
/// the conversation did not.
const FILES_REWOUND: &str = "The user put the project's files back to how they were at an earlier point of this \
conversation. What you read or wrote since then may no longer be there: read files again before relying on them.";

/// Sent when the model answered with nothing at all.
const EMPTY_NUDGE: &str = "Your last reply was empty. Carry on from where you were: answer, or call the next tool.";

/// Seconds to wait before each new try of a response that broke off or
/// that the server failed; one try per entry.
const RETRY_DELAYS: [u64; 3] = [1, 2, 4];

/// The most tokens the tools of MCP servers may take of a request, and of
/// its window at most a tenth; past that they are held back until loaded.
const TOOL_TOKENS: u64 = 25_000;

/// How many times Stop hooks may send the model back to work in one turn.
const MAX_STOP_CONTINUES: usize = 8;

/// Told to the model while plan mode is on.
const PLAN_NOTE: &str = "Plan mode is on. Only read-only tools will run; anything that writes or \
executes is refused. Investigate, then answer with a concrete step-by-step plan and wait for the user \
to switch modes before changing anything.";

/// Told to the model while commands run confined: what the sandbox lets
/// them do, as it is at the request.
fn sandbox_note(sandbox: &sqwrt_tools::Sandbox) -> String {
    format!(
        "Shell commands run in a sandbox: {}. When one fails because of it, retry with \
         `\"sandbox\": false` only if it really needs more; the user is asked.",
        sandbox.describe()
    )
}

pub struct SessionHandle {
    pub id: SessionId,
    pub ops: UnboundedSender<Op>,
    pub task: JoinHandle<()>,
}

impl Agent {
    /// Spawn a session task. Events go to `events`, which may be shared by
    /// many sessions (a parent and its subagents).
    pub fn spawn(self, events: UnboundedSender<Event>, parent: Option<SessionId>) -> SessionHandle {
        self.start(events, parent, None, SessionId::new(), Vec::new())
    }

    /// A subagent session started by `parent`'s tool call `call_id`.
    pub fn spawn_child(self, events: UnboundedSender<Event>, parent: SessionId, call_id: String) -> SessionHandle {
        self.start(events, Some(parent), Some(call_id), SessionId::new(), Vec::new())
    }

    /// Continue a saved conversation under its old id; new messages go to the
    /// same journal entry.
    pub fn resume(self, events: UnboundedSender<Event>, id: SessionId, history: Vec<Message>) -> SessionHandle {
        self.start(events, None, None, id, history)
    }

    fn start(
        mut self,
        events: UnboundedSender<Event>,
        parent: Option<SessionId>,
        call_id: Option<String>,
        id: SessionId,
        history: Vec<Message>,
    ) -> SessionHandle {
        let (ops_tx, ops_rx) = unbounded_channel();
        let approved = std::mem::take(&mut self.approved);
        let mut rules = Rules::default();
        for rule in approved.iter().filter_map(|r| Rule::parse(r).ok()) {
            rules.add(List::Allow, rule);
        }
        // What the conversation called before stays loaded.
        self.tools.load(history.iter().flat_map(|m| &m.content).filter_map(|b| match b {
            ContentBlock::ToolUse { name, .. } => Some(name.as_str()),
            _ => None,
        }));
        let session = Session {
            id,
            agent: self,
            events,
            history: Arc::new(history),
            approved: Arc::new(approved),
            rules,
            call_id,
            children: Children::default(),
            queued: VecDeque::new(),
            usage: None,
            parent,
            pending_context: Vec::new(),
            halted: None,
            account: None,
            tool_images: Vec::new(),
            nested_calls: 0,
            checkpoints: Vec::new(),
            next_checkpoint: 0,
            tool_tokens: None,
        };
        let task = tokio::spawn(session.run(ops_rx));
        SessionHandle { id, ops: ops_tx, task }
    }
}

#[derive(Debug)]
enum TurnError {
    Interrupted,
    Llm(LlmError),
    /// A hook ended the turn.
    Halted(String),
    /// The model stopped short of finishing, and said why.
    Stopped(String),
}

impl From<LlmError> for TurnError {
    fn from(e: LlmError) -> Self {
        Self::Llm(e)
    }
}

struct ToolCall {
    id: String,
    name: String,
    input: Value,
}

/// A call that passed hooks and permissions, or the result that stopped it.
enum Prepared {
    Done(ContentBlock),
    Ready(ToolCall, Arc<dyn Tool>),
}

struct Session {
    id: SessionId,
    agent: Agent,
    events: UnboundedSender<Event>,
    /// Handed to each request as it is. A request's stream is dropped
    /// before the reply joins, so the history is ours alone again by then
    /// and grows in place instead of being copied.
    history: Arc<Vec<Message>>,
    /// The rules allowed for this session, as written: shared with the
    /// calls' contexts, and copied only when it changes while one still
    /// holds it.
    approved: Arc<Vec<String>>,
    /// The same, read.
    rules: Rules,
    /// Ops that arrived mid-turn and wait for the turn to finish.
    queued: VecDeque<Op>,
    /// Tokens the last request used as the provider counted them, and the
    /// history length they cover.
    usage: Option<(u64, usize)>,
    parent: Option<SessionId>,
    /// The parent's tool call that started this session, for a subagent.
    call_id: Option<String>,
    /// Running subagents' op channels.
    children: Children,
    /// SessionStart hook output, added to the first prompt.
    pending_context: Vec<String>,
    /// A PostToolUse hook asked to stop once the tool results are in.
    halted: Option<String>,
    /// The pool account that answered last, to tell the client when it changes.
    account: Option<String>,
    /// Pictures the tools of the calls being run handed over; they join
    /// the message that carries the results.
    tool_images: Vec<sqwrt_llm::Image>,
    /// Calls tools made through the session so far, to name the next one.
    nested_calls: u64,
    /// The prompts of this session that can be gone back to, oldest first.
    checkpoints: Vec<Checkpoint>,
    next_checkpoint: u32,
    /// About how many tokens the tools a request offers take, and what
    /// they were measured for ([`Self::tools_key`]): their schemas are long
    /// to write out, and asked for several times a request.
    tool_tokens: Option<(Option<(u64, u64)>, u64)>,
}

/// How things stood before a prompt.
#[derive(Clone)]
struct Checkpoint {
    id: u32,
    /// The length of the history then; None once a compaction rewrote it.
    len: Option<usize>,
    /// What [`Checkpoints::save`] named the files as.
    files: Option<String>,
}

impl Session {
    fn push(&mut self, message: Message) {
        if let Some(j) = &self.agent.journal {
            j.record(self.id, &message);
        }
        Arc::make_mut(&mut self.history).push(message);
    }

    fn emit(&self, kind: EventKind) {
        // A closed bus means nobody is listening; the session just keeps going
        // until its op channel closes.
        let _ = self.events.send(Event { session: self.id, kind });
    }

    async fn run(mut self, mut ops: UnboundedReceiver<Op>) {
        let parent = self.parent.map_or(String::new(), |p| format!(" for {p}"));
        log::info!("session {}{parent} started · {} · {} messages before", self.id, self.model_ref(), self.history.len());
        self.emit(EventKind::SessionStarted { parent: self.parent, call_id: self.call_id.clone() });
        // Session and prompt hooks are about the user's session; a
        // subagent's task is not a prompt the user typed.
        let source = if self.history.is_empty() { "startup" } else { "resume" };
        if self.parent.is_none()
            && let Some(out) = self.hook(HookEvent::SessionStart { source }).await
        {
            self.pending_context = out.context;
        }
        loop {
            let op = match self.queued.pop_front() {
                Some(op) => op,
                None => match ops.recv().await {
                    Some(op) => op,
                    None => break,
                },
            };
            let (text, images) = match op {
                Op::UserInput { text, images } => (text, images),
                Op::SetModel { model } => {
                    self.set_model(model);
                    continue;
                }
                Op::SetMode { mode } => {
                    self.set_mode(mode);
                    continue;
                }
                Op::SetEffort { effort } => {
                    self.set_effort(effort);
                    continue;
                }
                Op::Compact { focus } => {
                    match self.compact(focus, false, &mut ops).await {
                        Ok(()) => self.emit(EventKind::TurnComplete),
                        Err(e) => self.abort(e),
                    }
                    continue;
                }
                Op::Rewind { id, conversation, files } => {
                    self.rewind(id, conversation, files).await;
                    continue;
                }
                // Approvals and interrupts outside a turn are stale.
                Op::Approval { .. } | Op::Interrupt => continue,
            };

            // The prompt a conversation starts with names it, as it was
            // typed: before the hooks add to it.
            let typed = (self.agent.titles && self.parent.is_none() && self.history.is_empty()).then(|| text.clone());
            let text = match self.prompt_hook(text, &mut ops).await {
                Ok(Some(text)) => text,
                Ok(None) => continue,
                Err(e) => {
                    self.abort(e);
                    continue;
                }
            };
            // A subagent's task is part of its parent's turn, not a point to go back to.
            if self.parent.is_none() {
                self.checkpoint().await;
            }
            if let Some(typed) = typed {
                self.name(&typed);
            }
            self.push(Message::user(text, images));
            log::debug!("session {}: a turn starts · {}", self.id, self.model_ref());
            match self.turn(&mut ops).await {
                Ok(()) => {
                    log::debug!("session {}: the turn finished", self.id);
                    self.emit(EventKind::TurnComplete)
                }
                Err(e) => self.abort(e),
            }
        }
        log::info!("session {} ended", self.id);
    }

    /// Have the model name the conversation `prompt` starts. The request
    /// goes beside the turn, which neither waits for it nor minds it
    /// failing: the session is then known by its first prompt, as before.
    fn name(&self, prompt: &str) {
        let mut stream = self.agent.provider.stream(title::request(&self.agent.model, prompt, self.agent.max_tokens));
        let (session, events, journal, spent) = (self.id, self.events.clone(), self.agent.journal.clone(), self.spender());
        tokio::spawn(async move {
            let mut reply = String::new();
            loop {
                match stream.next().await {
                    None | Some(Ok(StreamEvent::Done { .. })) => break,
                    Some(Ok(StreamEvent::TextDelta(delta))) => reply.push_str(&delta),
                    Some(Ok(StreamEvent::Usage(t))) => spent(t),
                    Some(Ok(_)) => {}
                    Some(Err(_)) => return,
                }
            }
            let Some(title) = title::clean(&reply) else { return };
            if let Some(j) = &journal {
                j.titled(session, &title);
            }
            let _ = events.send(Event { session, kind: EventKind::Titled { title } });
        });
    }

    /// Mark the point before a prompt, saving the project's files with it.
    async fn checkpoint(&mut self) {
        let (files, note) = match &self.agent.checkpoints {
            Some(saver) => match saver.save().await {
                Ok(saved) => (saved, None),
                Err(why) => (None, Some(why)),
            },
            None => (None, None),
        };
        let id = self.next_checkpoint;
        self.next_checkpoint += 1;
        self.emit(EventKind::Checkpoint { id, files: files.is_some(), saved: files.clone(), note });
        self.checkpoints.push(Checkpoint { id, len: Some(self.history.len()), files });
    }

    /// Go back to how things stood before a prompt.
    async fn rewind(&mut self, id: u32, conversation: bool, files: bool) {
        let fail = |message: &str| EventKind::Error { message: message.to_owned() };
        let Some(at) = self.checkpoints.iter().position(|c| c.id == id) else {
            return self.emit(fail("that point of the conversation can no longer be gone back to"));
        };
        let point = self.checkpoints[at].clone();
        if conversation && point.len.is_none() {
            return self.emit(fail("the conversation was compacted since then; only the files can be put back"));
        }
        let mut restored = None;
        if files {
            let (Some(saver), Some(saved)) = (&self.agent.checkpoints, &point.files) else {
                return self.emit(fail("the files were not saved at that point"));
            };
            match saver.restore(saved).await {
                Ok(done) => restored = Some(done),
                // The conversation stays too: half a rewind would mislead.
                Err(why) => return self.emit(fail(&format!("could not put the files back: {why}"))),
            }
        }
        if let (true, Some(len)) = (conversation, point.len) {
            Arc::make_mut(&mut self.history).truncate(len);
            if let Some(j) = &self.agent.journal {
                j.rewound(self.id, len);
            }
            self.usage = None;
            self.checkpoints.truncate(at);
        } else if restored.as_ref().is_some_and(|r| !r.changed.is_empty()) {
            // The model still remembers the files as they were a moment ago.
            self.pending_context.push(FILES_REWOUND.into());
        }
        // What the files were until now is a point to go back to as well.
        let mut undo = None;
        if let Some(Restored { before, changed }) = &restored
            && !changed.is_empty()
        {
            undo = Some(self.next_checkpoint);
            self.checkpoints.push(Checkpoint { id: self.next_checkpoint, len: None, files: Some(before.clone()) });
            self.next_checkpoint += 1;
        }
        self.emit(EventKind::Rewound { id, conversation, files: restored.map(|r| r.changed), undo });
        self.report_usage();
    }

    fn abort(&self, e: TurnError) {
        let reason = match e {
            TurnError::Interrupted => "interrupted".into(),
            TurnError::Llm(e) => e.to_string(),
            TurnError::Halted(why) | TurnError::Stopped(why) => {
                if let Some(j) = &self.agent.journal {
                    j.aborted(self.id, &why);
                }
                why
            }
        };
        log::debug!("session {}: the turn was cut short: {reason}", self.id);
        self.emit(EventKind::TurnAborted { reason });
    }

    /// Run the hooks for `event`, if there are any, and pass on their notes.
    async fn hook(&self, event: HookEvent<'_>) -> Option<HookOutcome> {
        let hooks = self.agent.hooks.clone()?;
        let name = event.name();
        let out = hooks.run(self.id, event).await;
        self.notes(name, &out);
        Some(out)
    }

    fn notes(&self, event: &str, out: &HookOutcome) {
        for (text, is_error) in &out.notes {
            self.emit(EventKind::HookNote { event: event.into(), text: text.clone(), is_error: *is_error });
        }
    }

    /// Like [`Self::hook`], but an interrupt or `continue: false` ends the turn.
    async fn hook_in_turn(
        &mut self,
        event: HookEvent<'_>,
        ops: &mut UnboundedReceiver<Op>,
    ) -> Result<HookOutcome, TurnError> {
        let Some(hooks) = self.agent.hooks.clone() else { return Ok(HookOutcome::default()) };
        let name = event.name();
        let out = self.watch(hooks.run(self.id, event), ops, None).await?;
        self.notes(name, &out);
        match &out.halt {
            Some(why) => Err(TurnError::Halted(why.clone())),
            None => Ok(out),
        }
    }

    /// Wait for `fut` while still answering ops, and the calls a running
    /// tool makes through `nested`. An interrupt ends the wait.
    async fn watch<T>(
        &mut self,
        fut: impl Future<Output = T>,
        ops: &mut UnboundedReceiver<Op>,
        mut nested: Option<&mut UnboundedReceiver<NestedCall>>,
    ) -> Result<T, TurnError> {
        tokio::pin!(fut);
        loop {
            tokio::select! {
                out = &mut fut => return Ok(out),
                op = ops.recv() => self.midturn(op)?,
                // The tool waits for the answer, so nothing is lost by
                // not polling it meanwhile.
                Some(call) = async { nested.as_mut()?.recv().await }, if nested.is_some() => {
                    Box::pin(self.nested(call, ops)).await?
                }
            }
        }
    }

    /// The prompt as the model will get it, or None when a hook refused it.
    async fn prompt_hook(&mut self, text: String, ops: &mut UnboundedReceiver<Op>) -> Result<Option<String>, TurnError> {
        if self.parent.is_some() {
            return Ok(Some(text));
        }
        let out = self.hook_in_turn(HookEvent::UserPromptSubmit { prompt: &text }, ops).await?;
        if let Some(why) = out.block {
            self.emit(EventKind::TurnAborted { reason: format!("prompt blocked by a hook: {why}") });
            return Ok(None);
        }
        let mut extra = std::mem::take(&mut self.pending_context);
        extra.extend(out.context);
        Ok(Some(with_context(text, &extra)))
    }

    fn window(&self) -> u64 {
        self.agent.context_window.unwrap_or(compact::DEFAULT_WINDOW)
    }

    /// The system prompt of the next request: the agent's, what the
    /// sandbox is now, and the plan-mode note while it is on.
    fn system(&self) -> Option<String> {
        let sandbox = self.agent.ctx.sandbox.get().map(|s| sandbox_note(&s));
        let plan = (self.agent.mode == Mode::Plan).then(|| PLAN_NOTE.to_owned());
        let parts: Vec<String> = self.agent.system.iter().cloned().chain(sandbox).chain(plan).collect();
        (!parts.is_empty()).then(|| parts.join("\n\n"))
    }

    /// Tokens the next request will take: the provider's count for the
    /// history it saw, plus an estimate for what came after.
    fn context_used(&mut self) -> u64 {
        match self.usage {
            Some((tokens, len)) if len <= self.history.len() => tokens + compact::estimate(&self.history[len..]),
            _ => self.overhead() + compact::estimate(&self.history),
        }
    }

    /// About what every request takes before the conversation: the system
    /// prompt and the tools.
    fn overhead(&mut self) -> u64 {
        let tools = match self.tool_tokens {
            Some((Some(key), tokens)) if Some(key) == self.tools_key() => tokens,
            _ => {
                self.tools();
                self.tool_tokens.map_or(0, |(_, tokens)| tokens)
            }
        };
        self.agent.system.as_ref().map_or(0, |s| s.len() as u64 / 4) + tools
    }

    /// The context size past which to compact.
    fn limit(&self) -> u64 {
        compact::limit(self.window(), self.max_tokens() as u64)
    }

    /// Whether a summary can make room: not when the system prompt and the
    /// tools fill most of the context themselves, where summarizing the
    /// conversation would only lose it, again at every request.
    fn worth_compacting(&mut self) -> bool {
        self.history.len() > 1 && self.overhead() < self.limit() / 2
    }

    /// The tools a request offers: the MCP servers' held back when they
    /// would take more than their share of the window. What they take of
    /// it is measured again when they changed.
    fn tools(&mut self) -> Vec<sqwrt_llm::ToolSpec> {
        // Read before the tools, so that a change in between is caught next time.
        let key = self.tools_key();
        let tools = self.agent.tools.offer((self.window() / 10).min(TOOL_TOKENS) as usize * 4);
        if key.is_none() || self.tool_tokens.map(|(k, _)| k) != Some(key) {
            let tokens = tools.iter().map(|t| (t.description.len() + t.input_schema.to_string().len()) / 4).sum::<usize>();
            self.tool_tokens = Some((key, tokens as u64));
        }
        tools
    }

    /// What the tools a request offers depend on: the registry's revision
    /// and the window. None when a source of tools cannot tell it changed.
    fn tools_key(&self) -> Option<(u64, u64)> {
        Some((self.agent.tools.revision()?, self.window()))
    }

    fn report_usage(&mut self) {
        let used = self.context_used();
        self.emit(EventKind::Usage { used, window: self.window() });
    }

    /// Tell the client what a response cost, and write it down.
    fn spent(&self, t: Tokens) {
        self.spender()(t)
    }

    /// What does [`Self::spent`] for a request that runs beside the
    /// session's own work, or while the session waits on something else.
    fn spender(&self) -> impl Fn(Tokens) + Send + 'static {
        let (session, events, journal, model) = (self.id, self.events.clone(), self.agent.journal.clone(), self.model_ref());
        move |t| {
            if let Some(j) = &journal {
                j.spent(session, &model, t);
            }
            let kind = EventKind::Tokens { input: t.input, output: t.output, cache_read: t.cache_read, cache_write: t.cache_write };
            let _ = events.send(Event { session, kind });
        }
    }

    /// The model as the user names it: `provider/model`, or a chain's own name.
    fn model_ref(&self) -> String {
        match self.agent.provider.name() {
            name if name == self.agent.model || name.is_empty() => self.agent.model.clone(),
            name => format!("{name}/{}", self.agent.model),
        }
    }

    /// Wait out the pause before retry `attempt` (from 1), still taking ops.
    async fn retry_pause(&mut self, attempt: usize, ops: &mut UnboundedReceiver<Op>) -> Result<(), TurnError> {
        let pause = tokio::time::sleep(std::time::Duration::from_secs(RETRY_DELAYS[attempt - 1]));
        self.watch(pause, ops, None).await
    }

    /// Have the model summarize the conversation and replace the history
    /// with the summary.
    async fn compact(
        &mut self,
        focus: Option<String>,
        mid_turn: bool,
        ops: &mut UnboundedReceiver<Op>,
    ) -> Result<(), TurnError> {
        if self.history.is_empty() {
            return Ok(());
        }
        let trigger = if mid_turn { "auto" } else { "manual" };
        self.hook_in_turn(HookEvent::PreCompact { trigger, focus: focus.as_deref() }, ops).await?;
        self.emit(EventKind::Compacting);
        let mut messages = compact::for_summary(&self.history, compact::limit(self.window(), self.max_tokens() as u64));
        let mut prompt = compact::PROMPT.to_owned();
        if let Some(focus) = focus.filter(|f| !f.trim().is_empty()) {
            prompt.push_str(&format!("\n\nPay particular attention to: {focus}"));
        }
        messages.push(Message::user_text(prompt));
        let request = Request {
            model: self.agent.model.clone(),
            system: Some(compact::SYSTEM.into()),
            messages: Arc::new(messages),
            tools: Vec::new(),
            max_tokens: self.max_tokens(),
            effort: self.agent.effort,
            cache_key: Some(self.id.to_string()),
            web_search: false,
        };
        let mut stream = self.agent.provider.stream(request);
        let spent = self.spender();
        let summary = async move {
            let mut summary = String::new();
            loop {
                match stream.next().await {
                    None | Some(Ok(StreamEvent::Done { .. })) => return Ok(summary),
                    Some(Ok(StreamEvent::TextDelta(delta))) => summary.push_str(&delta),
                    Some(Ok(StreamEvent::Usage(tokens))) => spent(tokens),
                    Some(Ok(_)) => {}
                    Some(Err(e)) => return Err(e),
                }
            }
        };
        let summary = self.watch(summary, ops, None).await??;
        if summary.trim().is_empty() {
            return Err(TurnError::Llm(LlmError::Decode("the model returned an empty summary".into())));
        }
        self.history = Arc::new(compact::replacement(&summary, &self.history, mid_turn));
        // The messages the checkpoints counted are gone; their files are not.
        self.checkpoints.iter_mut().for_each(|c| c.len = None);
        if let Some(j) = &self.agent.journal {
            j.compacted(self.id, &self.history);
        }
        self.usage = None;
        self.emit(EventKind::Compacted { summary });
        self.report_usage();
        Ok(())
    }

    fn set_mode(&mut self, mode: Mode) {
        self.agent.mode = mode;
        self.emit(EventKind::ModeChanged { mode });
    }

    fn account_used(&mut self, account: String) {
        if self.account.as_ref() != Some(&account) {
            self.account = Some(account.clone());
            self.emit(EventKind::AccountUsed { account });
        }
    }

    fn set_effort(&mut self, effort: Option<Effort>) {
        self.agent.effort = effort;
        self.emit(EventKind::EffortChanged { effort });
    }

    /// The request limit on output, which the top efforts raise.
    fn max_tokens(&self) -> u32 {
        self.agent.effort.map_or(self.agent.max_tokens, |e| e.max_tokens(self.agent.max_tokens))
    }

    /// An op that arrives mid-turn: mode and effort changes apply at once
    /// (effort from the next request), input and model switches wait for
    /// the turn to end. Subagents get the mode, approvals that are not ours
    /// and interrupts; they keep the effort they started with.
    fn midturn(&mut self, op: Option<Op>) -> Result<(), TurnError> {
        match op {
            Some(Op::SetMode { mode }) => {
                self.set_mode(mode);
                self.tell_children(Op::SetMode { mode });
                Ok(())
            }
            Some(Op::SetEffort { effort }) => {
                self.set_effort(effort);
                Ok(())
            }
            Some(op @ Op::Approval { .. }) => {
                self.tell_children(op);
                Ok(())
            }
            None | Some(Op::Interrupt) => {
                self.tell_children(Op::Interrupt);
                Err(TurnError::Interrupted)
            }
            op => on_midturn(op, &mut self.queued),
        }
    }

    fn tell_children(&self, op: Op) {
        for c in self.children.lock().unwrap().iter() {
            let _ = c.send(op.clone());
        }
    }

    fn set_model(&mut self, model_ref: String) {
        let resolved = match &self.agent.resolver {
            Some(r) => r.resolve(&model_ref),
            None => Err("this session cannot switch models".into()),
        };
        match resolved {
            Ok((provider, model)) => {
                self.agent.provider = provider;
                self.agent.model = model;
                let resolver = self.agent.resolver.as_ref();
                self.agent.context_window = resolver.and_then(|r| r.context_window(&model_ref));
                self.agent.vision = resolver.and_then(|r| r.vision(&model_ref));
                // Each model keeps its own effort; levels mean different things per model.
                let effort = resolver.and_then(|r| r.effort(&model_ref));
                self.emit(EventKind::ModelChanged { model: model_ref });
                self.set_effort(effort);
            }
            Err(message) => self.emit(EventKind::Error { message }),
        }
    }

    /// Sample, run tools, feed results back, repeat until the model stops calling tools.
    async fn turn(&mut self, ops: &mut UnboundedReceiver<Op>) -> Result<(), TurnError> {
        // One compaction per turn in answer to an overflow error; a second
        // overflow right after it would only loop.
        let mut overflowed = false;
        let mut stop_continues = 0;
        // An empty reply gets one nudge before it counts as a failure.
        let mut nudged = false;
        // Tries of the current request that broke off or failed on the server.
        let mut failures = 0;
        loop {
            let mut tools = self.tools();
            if self.context_used() > self.limit() && self.worth_compacting() {
                self.compact(None, true, ops).await?;
                // Servers may have come or gone while it summarized.
                tools = self.tools();
            }
            let request = Request {
                model: self.agent.model.clone(),
                system: self.system(),
                messages: match self.agent.vision {
                    Some(false) => without_pictures(&self.history),
                    _ => Arc::clone(&self.history),
                },
                tools,
                max_tokens: self.max_tokens(),
                effort: self.agent.effort,
                cache_key: Some(self.id.to_string()),
                web_search: false,
            };
            let mut stream = self.agent.provider.stream(request);
            let mut reasoning = Vec::new();
            // Whether the piece of thinking being received was told as it came.
            let mut thought_aloud = false;
            let mut text = String::new();
            let mut calls = Vec::new();
            let mut usage = None;
            let mut retry = false;
            let mut failed = None;
            let mut stop = StopReason::EndTurn;

            loop {
                tokio::select! {
                    ev = stream.next() => match ev {
                        None => break,
                        Some(Ok(StreamEvent::Done { stop: s })) => {
                            stop = s;
                            break;
                        }
                        Some(Ok(StreamEvent::TextDelta(delta))) => {
                            self.emit(EventKind::TextDelta { text: delta.clone() });
                            text.push_str(&delta);
                        }
                        Some(Ok(StreamEvent::ToolUse { id, name, input })) => {
                            calls.push(ToolCall { id, name, input });
                        }
                        Some(Ok(StreamEvent::ReasoningDelta(delta))) => {
                            thought_aloud = true;
                            self.emit(EventKind::Thinking { text: delta });
                        }
                        Some(Ok(StreamEvent::Reasoning(r))) => {
                            // One that came whole is shown whole.
                            if !std::mem::take(&mut thought_aloud) && !r.text.is_empty() {
                                self.emit(EventKind::Thinking { text: r.text.clone() });
                            }
                            reasoning.push(ContentBlock::Reasoning(r));
                        }
                        Some(Ok(StreamEvent::Usage(tokens))) => usage = Some(tokens),
                        Some(Ok(StreamEvent::Limits(limits))) => self.emit(EventKind::Limits(limits)),
                        Some(Ok(StreamEvent::Account(account))) => self.account_used(account),
                        // Only a request with web_search asks for them.
                        Some(Ok(StreamEvent::Source(_))) => {}
                        Some(Err(e)) if compact::is_overflow(&e) && !overflowed && text.is_empty() && calls.is_empty() && self.worth_compacting() => {
                            (overflowed, retry) = (true, true);
                            break;
                        }
                        Some(Err(e)) if retryable(&e) && failures < RETRY_DELAYS.len() => {
                            failed = Some(e);
                            break;
                        }
                        Some(Err(e)) => return Err(e.into()),
                    },
                    op = ops.recv() => {
                        if let Err(e) = self.midturn(op) {
                            drop(stream);
                            // Keep what the model already said; drop half-formed tool calls.
                            if !text.is_empty() {
                                self.push(Message {
                                    role: Role::Assistant,
                                    content: vec![ContentBlock::Text { text }],
                                });
                            }
                            return Err(e);
                        }
                    }
                }
            }
            // The request goes with its stream, so the history it shared is
            // ours alone again and what follows joins it without a copy.
            drop(stream);

            if let Some(tokens) = usage {
                self.spent(tokens);
            }
            if retry {
                // The request did not fit: compact and send it again.
                self.compact(None, true, ops).await?;
                continue;
            }
            if let Some(e) = failed {
                // Send the same request again; what this try streamed is
                // dropped, the client is told to drop it too.
                failures += 1;
                log::debug!("session {}: retry {failures}/{} in {}s after: {e}", self.id, RETRY_DELAYS.len(), RETRY_DELAYS[failures - 1]);
                self.emit(EventKind::Retrying { attempt: failures as u32, of: RETRY_DELAYS.len() as u32, reason: e.to_string() });
                self.retry_pause(failures, ops).await?;
                continue;
            }
            failures = 0;

            // Reasoning goes first, as the model produced it, so it can be
            // sent back in place; it alone does not make a reply.
            let silent = text.is_empty() && calls.is_empty();
            let mut content = reasoning;
            if !text.is_empty() {
                content.push(ContentBlock::Text { text });
            }
            content.extend(calls.iter().map(|c| ContentBlock::ToolUse {
                id: c.id.clone(),
                name: c.name.clone(),
                input: c.input.clone(),
            }));
            // APIs reject empty messages; a silent reply leaves no trace.
            if !silent {
                self.push(Message { role: Role::Assistant, content });
            }
            if let Some(tokens) = usage.map(|t| t.input + t.output).filter(|t| *t > 0) {
                self.usage = Some((tokens, self.history.len()));
            }
            self.report_usage();

            // A reply cut off, refused or empty would otherwise end the turn
            // as if it were done. Gemini in particular answers tool results
            // with nothing now and then; asked to go on, it does.
            if calls.is_empty() {
                if silent && matches!(stop, StopReason::EndTurn | StopReason::ToolUse) {
                    if nudged {
                        return Err(TurnError::Stopped("the model replied with nothing, twice".into()));
                    }
                    nudged = true;
                    self.push(Message::user_text(EMPTY_NUDGE));
                    continue;
                }
                match stop {
                    StopReason::MaxTokens => {
                        return Err(TurnError::Stopped(format!(
                            "the model hit the output limit ({} tokens) before it finished",
                            self.max_tokens()
                        )));
                    }
                    StopReason::Other(why) => return Err(TurnError::Stopped(format!("the model stopped: {why}"))),
                    StopReason::EndTurn | StopReason::ToolUse => {}
                }
            }

            if calls.is_empty() {
                let active = stop_continues > 0;
                let event = if self.parent.is_some() { HookEvent::SubagentStop { active } } else { HookEvent::Stop { active } };
                let out = self.hook_in_turn(event, ops).await?;
                match out.block {
                    Some(why) if stop_continues < MAX_STOP_CONTINUES => {
                        stop_continues += 1;
                        self.push(Message::user_text(format!("A Stop hook asks you to keep going: {why}")));
                        continue;
                    }
                    _ => return Ok(()),
                }
            }

            // Every tool_use needs a tool_result, even when interrupted,
            // or the next request is malformed.
            let side_by_side = |t: Arc<dyn Tool>| matches!(t.risk(), Risk::ReadOnly | Risk::Network);
            let parallel = calls.len() > 1 && calls.iter().all(|c| self.agent.tools.get(&c.name).is_some_and(side_by_side));
            let (results, interrupted) =
                if parallel { self.execute_parallel(calls, ops).await? } else { self.execute_all(calls, ops).await? };
            // Pictures cannot sit inside a result in every API; after the
            // results they can in all of them.
            let mut results = results;
            results.extend(self.tool_images.drain(..).map(ContentBlock::Image));
            self.push(Message { role: Role::User, content: results });
            if interrupted {
                return Err(TurnError::Interrupted);
            }
            if let Some(why) = self.halted.take() {
                return Err(TurnError::Halted(why));
            }
        }
    }

    /// One call after another; the results, and whether it was interrupted.
    async fn execute_all(
        &mut self,
        calls: Vec<ToolCall>,
        ops: &mut UnboundedReceiver<Op>,
    ) -> Result<(Vec<ContentBlock>, bool), TurnError> {
        let mut results = Vec::with_capacity(calls.len());
        let mut interrupted = false;
        for call in calls {
            if interrupted {
                results.push(tool_result(call.id, "interrupted".into(), true));
                continue;
            }
            let id = call.id.clone();
            match self.execute(call, ops).await {
                Ok(block) => results.push(block),
                Err(TurnError::Interrupted) => {
                    interrupted = true;
                    results.push(tool_result(id, "interrupted".into(), true));
                }
                Err(e) => return Err(e),
            }
        }
        Ok((results, interrupted))
    }

    /// Read-only and web calls of one response (searches, reads, fetches,
    /// subagents) run side by side. Hooks and permissions still go one at a time, first.
    async fn execute_parallel(
        &mut self,
        calls: Vec<ToolCall>,
        ops: &mut UnboundedReceiver<Op>,
    ) -> Result<(Vec<ContentBlock>, bool), TurnError> {
        let ids: Vec<String> = calls.iter().map(|c| c.id.clone()).collect();
        let mut done: HashMap<String, ContentBlock> = HashMap::new();
        let mut ready = Vec::new();
        let mut interrupted = false;
        for call in calls {
            let id = call.id.clone();
            match self.prepare(call, ops).await {
                Ok(Prepared::Done(block)) => {
                    done.insert(id, block);
                }
                Ok(Prepared::Ready(call, tool)) => ready.push((call, tool)),
                Err(TurnError::Interrupted) => {
                    interrupted = true;
                    break;
                }
                Err(e) => return Err(e),
            }
        }
        if !interrupted && !ready.is_empty() {
            let (calls, mut nested) = unbounded_channel();
            let ctxs: Vec<ToolContext> = ready.iter().map(|(c, _)| self.tool_ctx(&c.id, Some(calls.clone()))).collect();
            let all = join_all(ready.iter().zip(&ctxs).map(|((c, t), ctx)| t.run(c.input.clone(), ctx)));
            match self.watch(all, ops, Some(&mut nested)).await {
                Err(TurnError::Interrupted) => interrupted = true,
                Err(e) => return Err(e),
                Ok(outs) => {
                    for ((call, _), out) in ready.into_iter().zip(outs) {
                        let id = call.id.clone();
                        match self.finish_run(call, out, ops).await {
                            Ok(block) => {
                                done.insert(id, block);
                            }
                            Err(TurnError::Interrupted) => {
                                interrupted = true;
                                break;
                            }
                            Err(e) => return Err(e),
                        }
                    }
                }
            }
        }
        let results = ids
            .into_iter()
            .map(|id| done.remove(&id).unwrap_or_else(|| tool_result(id, "interrupted".into(), true)))
            .collect();
        Ok((results, interrupted))
    }

    /// The context a call runs in: the session's, plus a link back to it.
    fn tool_ctx(&self, call_id: &str, calls: Option<UnboundedSender<NestedCall>>) -> ToolContext {
        let mut ctx = self.agent.ctx.clone();
        ctx.session = Some(SessionLink {
            id: self.id,
            call_id: call_id.to_owned(),
            events: self.events.clone(),
            mode: self.agent.mode,
            provider: self.agent.provider.clone(),
            model: self.agent.model.clone(),
            effort: self.agent.effort,
            context_window: self.agent.context_window,
            vision: self.agent.vision,
            approved: self.approved.clone(),
            children: self.children.clone(),
            calls,
        });
        ctx
    }

    async fn execute(&mut self, call: ToolCall, ops: &mut UnboundedReceiver<Op>) -> Result<ContentBlock, TurnError> {
        let (call, tool) = match self.prepare(call, ops).await? {
            Prepared::Done(block) => return Ok(block),
            Prepared::Ready(call, tool) => (call, tool),
        };
        let (calls, mut nested) = unbounded_channel();
        let ctx = self.tool_ctx(&call.id, Some(calls));
        let out = self.watch(tool.run(call.input.clone(), &ctx), ops, Some(&mut nested)).await?;
        self.finish_run(call, out, ops).await
    }

    /// A call a running tool makes: hooks, permission, approval and events
    /// as for the model's own, but the answer goes to the tool, not into
    /// the conversation. It cannot make calls of its own.
    async fn nested(&mut self, call: NestedCall, ops: &mut UnboundedReceiver<Op>) -> Result<(), TurnError> {
        self.nested_calls += 1;
        // Named for the session too: approvals find their call by its id,
        // and a subagent's scripts count from 1 like the parent's.
        let id = format!("{NESTED}{}_{}", self.nested_calls, &self.id.to_string()[24..]);
        let asked = ToolCall { id, name: call.tool, input: call.input };
        let held = self.tool_images.len();
        let block = match self.prepare(asked, ops).await? {
            Prepared::Done(block) => block,
            Prepared::Ready(asked, tool) => {
                let ctx = self.tool_ctx(&asked.id, None);
                let out = self.watch(tool.run(asked.input.clone(), &ctx), ops, None).await?;
                self.finish_run(asked, out, ops).await?
            }
        };
        // Its pictures are the calling tool's to pass on or not.
        let images = self.tool_images.split_off(held);
        if let ContentBlock::ToolResult { content, is_error, .. } = block {
            let _ = call.reply.send(ToolOutput { content, is_error, images });
        }
        Ok(())
    }

    /// Hooks, permission and approval for a call; announces it when it may run.
    async fn prepare(&mut self, mut call: ToolCall, ops: &mut UnboundedReceiver<Op>) -> Result<Prepared, TurnError> {
        let Some(tool) = self.agent.tools.get(&call.name) else {
            let msg = format!("unknown tool `{}`", call.name);
            return Ok(Prepared::Done(self.finish(call.id, msg, true)));
        };

        let pre = self.hook_in_turn(HookEvent::PreToolUse { tool: &call.name, input: &call.input }, ops).await?;
        if let Some(input) = pre.updated_input {
            call.input = input;
        }
        if let Some(why) = pre.block {
            return Ok(Prepared::Done(self.finish(call.id, format!("blocked by a PreToolUse hook: {why}"), true)));
        }

        let (mut decision, leaks) = {
            let seen = self.agent.ctx.footprint.lock().unwrap();
            let (mode, cwd) = (self.agent.mode, &self.agent.ctx.cwd);
            let decision = self.agent.policy.decide(tool.as_ref(), &call.input, mode, cwd, &seen, &self.rules);
            (decision, risk::leak(&seen, &call.name, tool.risk(), &call.input))
        };
        match pre.permission {
            Some(Permission::Deny(why)) => {
                return Ok(Prepared::Done(self.finish(call.id, format!("denied by a PreToolUse hook: {why}"), true)));
            }
            // A hook's yes does not lift plan mode's read-only rule.
            Some(Permission::Allow) if decision.verdict != Verdict::Deny => decision.verdict = Verdict::Allow,
            Some(Permission::Ask(why)) if decision.verdict != Verdict::Deny => {
                decision.verdict = Verdict::Ask;
                decision.reason = why.or(decision.reason);
            }
            _ => {}
        }
        // Leaving the sandbox, and a call that could send out a secret the
        // session read, are asked about every time short of bypass: neither
        // an earlier "always" nor a hook's yes lifts that.
        let escapes = self.agent.ctx.sandbox.get().is_some()
            && tool.risk() == Risk::Exec
            && call.input.get("sandbox") == Some(&Value::Bool(false));
        let forced: Vec<String> = escapes.then(|| "runs outside the sandbox".to_owned()).into_iter().chain(leaks.clone()).collect();
        if !forced.is_empty() && self.agent.mode != Mode::Bypass && decision.verdict != Verdict::Deny {
            decision.verdict = Verdict::Ask;
            let why = forced.join(" · ");
            decision.reason = Some(decision.reason.map_or_else(|| why.clone(), |r| format!("{why} · {r}")));
        }
        match decision.verdict {
            Verdict::Allow => {}
            Verdict::Deny => {
                let why = decision.reason.unwrap_or_else(|| "denied by policy".into());
                return Ok(Prepared::Done(self.finish(call.id, why, true)));
            }
            Verdict::Ask => {
                let suggested = self.agent.policy.suggest(tool.as_ref(), &call.input, &self.agent.ctx.cwd, &self.rules);
                // Nothing lifts leaving the sandbox, nor a subagent's leak:
                // the main session's "always" lets leaks go for the session.
                let forced = self.agent.mode != Mode::Bypass && (escapes || leaks.is_some() && self.parent.is_some());
                self.emit(EventKind::ApprovalRequest {
                    call_id: call.id.clone(),
                    tool: call.name.clone(),
                    input: call.input.clone(),
                    reason: decision.reason,
                    suggested,
                    forced,
                });
                match self.await_approval(&call.id, ops).await? {
                    ApprovalDecision::Approve => {}
                    ApprovalDecision::Always { rules, save } => {
                        // They hold from the next call on whether or not
                        // the client saves them; none, unsaved, is the
                        // whole tool for the session.
                        let rules = if rules.is_empty() && !save { vec![call.name.clone()] } else { rules };
                        for text in rules {
                            if let Ok(rule) = Rule::parse(&text)
                                && !self.approved.contains(&text)
                            {
                                self.rules.add(List::Allow, rule);
                                Arc::make_mut(&mut self.approved).push(text);
                            }
                        }
                        // "Always" for a call that could send out a secret
                        // lets such calls go for the rest of the session.
                        // A subagent's "always" ends with it, as its approvals do.
                        if leaks.is_some() && self.parent.is_none() {
                            self.agent.ctx.footprint.lock().unwrap().accepted = true;
                        }
                    }
                    ApprovalDecision::Deny => {
                        return Ok(Prepared::Done(self.finish(call.id, "denied by user".into(), true)));
                    }
                }
            }
        }

        self.emit(EventKind::ToolCallBegin {
            call_id: call.id.clone(),
            tool: call.name.clone(),
            input: call.input.clone(),
        });
        Ok(Prepared::Ready(call, tool))
    }

    /// PostToolUse hooks, then the result.
    async fn finish_run(
        &mut self,
        call: ToolCall,
        mut out: ToolOutput,
        ops: &mut UnboundedReceiver<Op>,
    ) -> Result<ContentBlock, TurnError> {
        // What it wrote, and whether it reached a secret, bears on the calls after it.
        if let Some(tool) = self.agent.tools.get(&call.name) {
            let mut seen = self.agent.ctx.footprint.lock().unwrap();
            risk::observe(&mut seen, tool.risk(), &call.input, &out.content, out.is_error, &self.agent.ctx.cwd);
        }
        let event =
            HookEvent::PostToolUse { tool: &call.name, input: &call.input, output: &out.content, is_error: out.is_error };
        match self.hook_in_turn(event, ops).await {
            Ok(post) => {
                let mut extra: Vec<String> = post.block.map(|b| format!("PostToolUse hook: {b}")).into_iter().collect();
                extra.extend(post.context);
                out.content = with_context(out.content, &extra);
            }
            // The tool ran; its result must still reach the model.
            Err(TurnError::Halted(why)) => self.halted = Some(why),
            Err(e) => return Err(e),
        }
        if !out.images.is_empty() {
            self.emit(EventKind::ToolImages { call_id: call.id.clone(), images: out.images.clone() });
        }
        self.tool_images.append(&mut out.images);
        Ok(self.finish(call.id, out.content, out.is_error))
    }

    async fn await_approval(
        &mut self,
        call_id: &str,
        ops: &mut UnboundedReceiver<Op>,
    ) -> Result<ApprovalDecision, TurnError> {
        loop {
            match ops.recv().await {
                Some(Op::Approval { call_id: id, decision }) if id == call_id => return Ok(decision),
                op => self.midturn(op)?,
            }
        }
    }

    fn finish(&self, call_id: String, output: String, is_error: bool) -> ContentBlock {
        self.emit(EventKind::ToolCallEnd {
            call_id: call_id.clone(),
            output: output.clone(),
            is_error,
        });
        tool_result(call_id, output, is_error)
    }
}

/// Whether a failed response is worth sending again as it was: the
/// connection broke, or the server failed or was too busy.
fn retryable(e: &LlmError) -> bool {
    match e {
        LlmError::Transport(_) => true,
        LlmError::Api { status, body } => {
            let body = body.to_lowercase();
            *status >= 500
                || ["overloaded", "rate limit", "rate_limit", "unavailable", "internal error", "internal_error", "internal server error"]
                    .iter()
                    .any(|p| body.contains(p))
        }
        LlmError::Decode(_) => false,
    }
}

/// What stands in for a picture sent to a model that takes none.
const NO_PICTURE: &str = "[a picture was here; this model does not take pictures]";

/// The history for a model that cannot see: every picture replaced by a
/// line saying so. The pictures stay in the history for a model that can.
/// A history without any is shared as it is.
fn without_pictures(history: &Arc<Vec<Message>>) -> Arc<Vec<Message>> {
    if !history.iter().flat_map(|m| &m.content).any(|b| matches!(b, ContentBlock::Image(_))) {
        return Arc::clone(history);
    }
    let history = history
        .iter()
        .map(|m| Message {
            role: m.role,
            content: m
                .content
                .iter()
                .map(|b| match b {
                    ContentBlock::Image(_) => ContentBlock::Text { text: NO_PICTURE.into() },
                    b => b.clone(),
                })
                .collect(),
        })
        .collect();
    Arc::new(history)
}

/// Handle an op that arrives while a turn is running.
fn on_midturn(op: Option<Op>, queued: &mut VecDeque<Op>) -> Result<(), TurnError> {
    match op {
        None | Some(Op::Interrupt) => Err(TurnError::Interrupted),
        Some(
            op @ (Op::UserInput { .. }
            | Op::SetModel { .. }
            | Op::SetMode { .. }
            | Op::SetEffort { .. }
            | Op::Compact { .. }
            | Op::Rewind { .. }),
        ) => {
            queued.push_back(op);
            Ok(())
        }
        // Approval for a call we are not waiting on.
        Some(Op::Approval { .. }) => Ok(()),
    }
}

/// `text` with hook output appended, each piece in its own paragraph.
fn with_context(mut text: String, extra: &[String]) -> String {
    for e in extra.iter().map(|e| e.trim()).filter(|e| !e.is_empty()) {
        text.push_str("\n\n");
        text.push_str(e);
    }
    text
}

fn tool_result(tool_use_id: String, content: String, is_error: bool) -> ContentBlock {
    ContentBlock::ToolResult { tool_use_id, content, is_error }
}
