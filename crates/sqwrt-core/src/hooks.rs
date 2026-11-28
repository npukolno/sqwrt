//! Hook points of the agent loop. The core says what happened and acts on
//! the outcome; running user commands is the frontend's business.

use futures::future::BoxFuture;
use serde_json::Value;
use sqwrt_protocol::SessionId;

/// Something the session is about to do or just did.
#[derive(Debug, Clone, Copy)]
pub enum HookEvent<'a> {
    /// `source` is `startup` or `resume`.
    SessionStart { source: &'a str },
    UserPromptSubmit { prompt: &'a str },
    PreToolUse { tool: &'a str, input: &'a Value },
    PostToolUse { tool: &'a str, input: &'a Value, output: &'a str, is_error: bool },
    /// The model finished its turn. `active` when a Stop hook already kept
    /// it going this turn.
    Stop { active: bool },
    /// A subagent finished; same meaning of `active`.
    SubagentStop { active: bool },
    /// `trigger` is `manual` or `auto`.
    PreCompact { trigger: &'a str, focus: Option<&'a str> },
}

impl HookEvent<'_> {
    pub fn name(&self) -> &'static str {
        match self {
            HookEvent::SessionStart { .. } => "SessionStart",
            HookEvent::UserPromptSubmit { .. } => "UserPromptSubmit",
            HookEvent::PreToolUse { .. } => "PreToolUse",
            HookEvent::PostToolUse { .. } => "PostToolUse",
            HookEvent::Stop { .. } => "Stop",
            HookEvent::SubagentStop { .. } => "SubagentStop",
            HookEvent::PreCompact { .. } => "PreCompact",
        }
    }
}

/// A permission answer from a PreToolUse hook.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Permission {
    Allow,
    Ask(Option<String>),
    Deny(String),
}

/// What the hooks for one event said, merged.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct HookOutcome {
    /// Refuse what was about to happen (or, for Stop, keep going); the
    /// reason goes to the model, or to the user for a blocked prompt.
    pub block: Option<String>,
    /// PreToolUse only.
    pub permission: Option<Permission>,
    /// PreToolUse only: the input to run the tool with instead.
    pub updated_input: Option<Value>,
    /// Text for the model: added to the prompt, the tool result or the
    /// session's first prompt.
    pub context: Vec<String>,
    /// Notes for the user: hook errors and `systemMessage`s.
    pub notes: Vec<(String, bool)>,
    /// `continue: false`: end the turn now, with this reason.
    pub halt: Option<String>,
}

pub trait Hooks: Send + Sync {
    fn run<'a>(&'a self, session: SessionId, event: HookEvent<'a>) -> BoxFuture<'a, HookOutcome>;
}
