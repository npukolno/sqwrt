//! Tools the agent can call. Built-ins, MCP servers and subagents all end up
//! behind the same [`Tool`] trait, so the core treats them uniformly.

pub mod builtin;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use futures::future::BoxFuture;
use sqwrt_llm::ToolSpec;
use serde_json::Value;

/// What a tool can do to the world. Approval policies key off this.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Risk {
    ReadOnly,
    Write,
    Exec,
}

#[derive(Debug, Clone)]
pub struct ToolContext {
    pub cwd: PathBuf,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ToolOutput {
    pub content: String,
    pub is_error: bool,
}

impl ToolOutput {
    pub fn ok(content: impl Into<String>) -> Self {
        Self { content: content.into(), is_error: false }
    }

    pub fn err(content: impl Into<String>) -> Self {
        Self { content: content.into(), is_error: true }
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
}

#[derive(Clone, Default)]
pub struct ToolRegistry {
    tools: BTreeMap<String, Arc<dyn Tool>>,
    sources: Vec<Arc<dyn ToolSource>>,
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
        reg
    }

    pub fn register(&mut self, tool: Arc<dyn Tool>) {
        self.tools.insert(tool.name().to_owned(), tool);
    }

    pub fn add_source(&mut self, source: Arc<dyn ToolSource>) {
        self.sources.push(source);
    }

    pub fn get(&self, name: &str) -> Option<Arc<dyn Tool>> {
        self.tools.get(name).cloned().or_else(|| self.sources.iter().flat_map(|s| s.tools()).find(|t| t.name() == name))
    }

    /// Fixed tools first, then whatever the sources offer right now.
    pub fn all(&self) -> Vec<Arc<dyn Tool>> {
        let mut out: Vec<_> = self.tools.values().cloned().collect();
        out.extend(self.sources.iter().flat_map(|s| s.tools()).filter(|t| !self.tools.contains_key(t.name())));
        out
    }

    pub fn specs(&self) -> Vec<ToolSpec> {
        self.all()
            .iter()
            .map(|t| ToolSpec {
                name: t.name().to_owned(),
                description: t.description().to_owned(),
                input_schema: t.input_schema(),
            })
            .collect()
    }
}

/// Cut `s` to at most `max` bytes on a char boundary, noting how much was dropped.
pub(crate) fn truncate(mut s: String, max: usize) -> String {
    if s.len() <= max {
        return s;
    }
    let mut cut = max;
    while !s.is_char_boundary(cut) {
        cut -= 1;
    }
    let dropped = s.len() - cut;
    s.truncate(cut);
    s.push_str(&format!("\n… [truncated {dropped} bytes]"));
    s
}
