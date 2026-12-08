//! Tools the agent can call. Built-ins, MCP servers and subagents all end up
//! behind the same [`Tool`] trait, so the core treats them uniformly.

pub mod builtin;
mod held;
pub mod lsp;
pub mod platform;
mod sandbox;
mod shells;
mod web;
pub mod worktree;

pub use held::{TOOL_SEARCH, ToolSearch};
pub use sandbox::Sandbox;
pub use shells::{Exit, Group, Listed, Shells};
pub use sqwrt_llm::Image;

use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use futures::future::BoxFuture;
use sqwrt_llm::{Provider, ToolSpec};
use sqwrt_protocol::{Event, Mode, Op, SessionId};
use serde_json::Value;
use tokio::sync::mpsc::UnboundedSender;

/// What a tool can do to the world. Approval policies key off this.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Risk {
    ReadOnly,
    /// Reads from the internet. Changes nothing here, but the request
    /// itself (a URL, a query) can carry data out.
    Network,
    /// Looks at the user's screen. Changes nothing, but whatever is on it
    /// goes to the model.
    Screen,
    /// Uses the user's pointer and keyboard: it can do whatever the user
    /// could, in any application.
    Input,
    Write,
    Exec,
}

#[derive(Debug, Clone)]
pub struct ToolContext {
    pub cwd: PathBuf,
    /// The session running the call; set by the core, used by tools that
    /// start sessions of their own (subagents).
    pub session: Option<SessionLink>,
    /// Where shell commands run, when they are confined.
    pub sandbox: Option<Arc<Sandbox>>,
    /// Commands started with `background: true`; they die with the last
    /// clone, that is with the session.
    pub shells: Arc<Shells>,
    /// The language servers that check what is written; None for none.
    pub lsp: Option<Arc<lsp::Lsp>>,
    /// What the session's calls have done that bears on later ones; its
    /// subagents share it.
    pub footprint: Arc<Mutex<Footprint>>,
}

/// What a session's calls have done that bears on what later ones may do,
/// read by the approvals: whether something sensitive was read, so a
/// request out could carry it, and which files the agent wrote itself.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Footprint {
    /// What sensitive the session has read, said for the user.
    pub secret: Option<String>,
    /// The user let calls that could send it out go for the rest of the session.
    pub accepted: bool,
    /// Files the agent's own tools wrote, as absolute paths.
    pub written: HashSet<PathBuf>,
}

impl ToolContext {
    pub fn new(cwd: impl Into<PathBuf>) -> Self {
        Self { cwd: cwd.into(), session: None, sandbox: None, shells: Arc::default(), lsp: None, footprint: Arc::default() }
    }

    /// `path` as the model gave it: relative to the working directory.
    pub fn path(&self, path: &str) -> PathBuf {
        self.cwd.join(path)
    }

    /// What a language server finds wrong in `path` now that it holds
    /// `text`, to go after a tool's result; empty for nothing.
    pub async fn diagnostics(&self, path: &std::path::Path, text: &str, shown_as: &str) -> String {
        match &self.lsp {
            Some(lsp) => lsp.check(path, text, shown_as).await,
            None => String::new(),
        }
    }
}

/// A tool's input as the type it reads, or the error to answer with.
pub fn parse<T: serde::de::DeserializeOwned>(input: Value) -> Result<T, ToolOutput> {
    serde_json::from_value(input).map_err(|e| ToolOutput::err(format!("invalid input: {e}")))
}

/// Op channels of a session's running subagents, so approvals, mode
/// changes and interrupts reach them.
pub type Children = Arc<Mutex<Vec<UnboundedSender<Op>>>>;

/// What a tool knows about the session that called it.
#[derive(Clone)]
pub struct SessionLink {
    pub id: SessionId,
    /// The tool call being run.
    pub call_id: String,
    /// The session's event bus; subagents publish to it too.
    pub events: UnboundedSender<Event>,
    pub mode: Mode,
    pub provider: Arc<dyn Provider>,
    pub model: String,
    /// The session's effort, for subagents on the same model.
    pub effort: Option<sqwrt_llm::Effort>,
    /// What the session knows of its model's window and whether it takes
    /// pictures, for subagents on the same model.
    pub context_window: Option<u64>,
    pub vision: Option<bool>,
    /// Tools the user allowed for the whole session.
    pub approved: Arc<HashSet<String>>,
    pub children: Children,
    /// Where the tool asks the session to run another tool for it; None
    /// for a call that was itself made this way.
    pub calls: Option<UnboundedSender<NestedCall>>,
}

/// A call a running tool asks its session to make.
pub struct NestedCall {
    pub tool: String,
    pub input: Value,
    pub reply: tokio::sync::oneshot::Sender<ToolOutput>,
}

impl SessionLink {
    /// Have the session run another tool and wait for what it answers. The
    /// call goes through the hooks, permissions and approvals the model's
    /// own calls go through, so a tool that composes others (a script, a
    /// macro) can do no more than the model could; a refusal comes back as
    /// an error output.
    pub async fn call(&self, tool: &str, input: Value) -> ToolOutput {
        let Some(calls) = &self.calls else {
            return ToolOutput::err("a tool called by another tool cannot call tools itself");
        };
        let (reply, answer) = tokio::sync::oneshot::channel();
        if calls.send(NestedCall { tool: tool.to_owned(), input, reply }).is_err() {
            return ToolOutput::err("interrupted");
        }
        answer.await.unwrap_or_else(|_| ToolOutput::err("interrupted"))
    }
}

impl std::fmt::Debug for SessionLink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionLink")
            .field("id", &self.id)
            .field("call_id", &self.call_id)
            .field("mode", &self.mode)
            .field("model", &self.model)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ToolOutput {
    pub content: String,
    pub is_error: bool,
    /// Pictures the tool hands the model: a screenshot, an image file. They
    /// follow the tool results in the conversation; `content` should say
    /// they are there.
    pub images: Vec<sqwrt_llm::Image>,
}

impl ToolOutput {
    pub fn ok(content: impl Into<String>) -> Self {
        Self { content: content.into(), is_error: false, images: Vec::new() }
    }

    pub fn err(content: impl Into<String>) -> Self {
        Self { content: content.into(), is_error: true, images: Vec::new() }
    }

    pub fn with_image(mut self, image: sqwrt_llm::Image) -> Self {
        self.images.push(image);
        self
    }
}

pub trait Tool: Send + Sync {
    fn name(&self) -> &str;
    fn description(&self) -> &str;
    fn input_schema(&self) -> Value;
    fn risk(&self) -> Risk;
    fn run<'a>(&'a self, input: Value, ctx: &'a ToolContext) -> BoxFuture<'a, ToolOutput>;
}

/// Tools that come and go at runtime, such as those of MCP servers that
/// connect after the session started. Asked on every request.
pub trait ToolSource: Send + Sync {
    fn tools(&self) -> Vec<Arc<dyn Tool>>;

    /// A number that grows whenever [`Self::tools`] would answer
    /// differently, so what was worked out from them can be kept until
    /// then. None, the default, for a source that cannot tell.
    fn revision(&self) -> Option<u64> {
        None
    }
}

#[derive(Clone, Default)]
pub struct ToolRegistry {
    tools: BTreeMap<String, Arc<dyn Tool>>,
    sources: Vec<Arc<dyn ToolSource>>,
    /// When set, only these tools are offered: exact names, or a prefix
    /// ending in `*` such as `mcp__github__*`.
    only: Option<HashSet<String>>,
    /// The tools of the sources that were held back and then loaded.
    loaded: held::Loaded,
    /// Changes made to the registry itself, for [`Self::revision`].
    edits: u64,
}

impl ToolRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Registry with every built-in tool.
    pub fn builtins() -> Self {
        let mut reg = Self::new();
        reg.register(Arc::new(builtin::ReadFile));
        reg.register(Arc::new(builtin::WriteFile));
        reg.register(Arc::new(builtin::Edit));
        reg.register(Arc::new(builtin::Grep));
        reg.register(Arc::new(builtin::GlobTool));
        reg.register(Arc::new(builtin::Bash));
        reg.register(Arc::new(builtin::BashOutput));
        reg.register(Arc::new(builtin::KillShell));
        reg.register(Arc::new(builtin::TodoWrite));
        reg.register(Arc::new(builtin::WebFetch));
        reg.register(Arc::new(builtin::WebSearch));
        reg.register(Arc::new(builtin::Script));
        reg
    }

    pub fn register(&mut self, tool: Arc<dyn Tool>) {
        self.tools.insert(tool.name().to_owned(), tool);
        self.edits += 1;
    }

    pub fn add_source(&mut self, source: Arc<dyn ToolSource>) {
        self.sources.push(source);
        self.edits += 1;
    }

    pub fn unregister(&mut self, name: &str) {
        self.tools.remove(name);
        self.edits += 1;
    }

    /// Offer only the named tools from now on.
    pub fn restrict(&mut self, names: impl IntoIterator<Item = String>) {
        self.only = Some(names.into_iter().collect());
        self.edits += 1;
    }

    /// A number that grows whenever what [`Self::offer`] gives may change:
    /// the registry, a source's tools, a held-back tool loaded (they are
    /// never unloaded). None when a source cannot tell.
    pub fn revision(&self) -> Option<u64> {
        let own = self.edits + self.loaded.lock().unwrap().len() as u64;
        self.sources.iter().try_fold(own, |sum, s| Some(sum + s.revision()?))
    }

    fn allowed(&self, name: &str) -> bool {
        self.only.as_ref().is_none_or(|only| {
            only.contains(name) || only.iter().any(|p| p.strip_suffix('*').is_some_and(|p| name.starts_with(p)))
        })
    }

    pub fn get(&self, name: &str) -> Option<Arc<dyn Tool>> {
        if name == TOOL_SEARCH && !self.tools.contains_key(name) {
            return Some(Arc::new(ToolSearch { held: self.sourced(), loaded: self.loaded.clone() }));
        }
        if !self.allowed(name) {
            return None;
        }
        self.tools.get(name).cloned().or_else(|| self.sources.iter().flat_map(|s| s.tools()).find(|t| t.name() == name))
    }

    /// Fixed tools first, then whatever the sources offer right now.
    pub fn all(&self) -> Vec<Arc<dyn Tool>> {
        let mut out: Vec<_> = self.tools.values().cloned().collect();
        out.extend(self.sources.iter().flat_map(|s| s.tools()).filter(|t| !self.tools.contains_key(t.name())));
        out.retain(|t| self.allowed(t.name()));
        out
    }

    /// What the sources offer right now, without the fixed tools.
    fn sourced(&self) -> Vec<Arc<dyn Tool>> {
        let out = self.sources.iter().flat_map(|s| s.tools());
        out.filter(|t| !self.tools.contains_key(t.name()) && self.allowed(t.name())).collect()
    }

    pub fn specs(&self) -> Vec<ToolSpec> {
        self.all().iter().map(|t| spec(t.as_ref())).collect()
    }

    /// The tools for a request that may give their definitions `budget`
    /// characters of the context: all of them when they fit; else the
    /// sources' tools are held back, but for those loaded, and
    /// [`TOOL_SEARCH`] names them instead.
    pub fn offer(&self, budget: usize) -> Vec<ToolSpec> {
        let mut out: Vec<ToolSpec> = self.tools.values().filter(|t| self.allowed(t.name())).map(|t| spec(t.as_ref())).collect();
        let sourced: Vec<ToolSpec> = self.sourced().iter().map(|t| spec(t.as_ref())).collect();
        if sourced.iter().map(held::size).sum::<usize>() <= budget {
            out.extend(sourced);
            return out;
        }
        let loaded = self.loaded.lock().unwrap();
        let (shown, held): (Vec<&ToolSpec>, Vec<&ToolSpec>) = sourced.iter().partition(|t| loaded.contains(&t.name));
        out.extend(shown.into_iter().cloned());
        if !held.is_empty() {
            out.push(held::spec(&held));
        }
        out
    }

    /// Count these tools as loaded, as when a resumed conversation used them.
    pub fn load<'a>(&self, names: impl IntoIterator<Item = &'a str>) {
        self.loaded.lock().unwrap().extend(names.into_iter().map(str::to_owned));
    }
}

fn spec(t: &dyn Tool) -> ToolSpec {
    ToolSpec { name: t.name().to_owned(), description: t.description().to_owned(), input_schema: t.input_schema() }
}

/// Cut `s` to at most `max` bytes on a char boundary, noting how much was dropped.
pub(crate) fn truncate(s: String, max: usize) -> String {
    truncate_counting(s, max, 0)
}

/// [`truncate`] for text whose source went on for `unseen` more bytes that were never kept.
pub(crate) fn truncate_counting(mut s: String, max: usize, unseen: usize) -> String {
    if s.len() <= max && unseen == 0 {
        return s;
    }
    let mut cut = max.min(s.len());
    while !s.is_char_boundary(cut) {
        cut -= 1;
    }
    let dropped = s.len() - cut + unseen;
    s.truncate(cut);
    s.push_str(&format!("\n… [truncated {dropped} bytes]"));
    s
}
