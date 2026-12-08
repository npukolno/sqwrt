//! Wire protocol between the sqwrt core and its clients (TUI, IDE, headless).
//!
//! Clients send [`Op`]s, the core answers with a stream of [`Event`]s. Every
//! event carries the [`SessionId`] it belongs to, so subagent sessions (hyphae)
//! stream through the same bus as their parent and a client can render the tree.

use serde::{Deserialize, Serialize};
use serde_json::Value;
pub use sqwrt_llm::{Effort, Limits, Tokens};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SessionId(pub Uuid);

impl SessionId {
    pub fn new() -> Self {
        Self(Uuid::now_v7())
    }
}

impl Default for SessionId {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Display for SessionId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

/// Client → core.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Op {
    UserInput {
        text: String,
        /// Pictures sent with the prompt.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        images: Vec<sqwrt_llm::Image>,
    },
    Approval { call_id: String, decision: ApprovalDecision },
    Interrupt,
    /// Switch to another `provider/model`. History is kept; it is provider-agnostic.
    SetModel { model: String },
    /// Change how tool calls are approved from the next call on.
    SetMode { mode: Mode },
    /// Change how hard the model thinks from the next request on; None
    /// leaves it to the model's default.
    SetEffort { effort: Option<Effort> },
    /// Summarize the conversation now and continue from the summary;
    /// `focus` says what the summary should keep in particular.
    Compact { focus: Option<String> },
    /// Go back to how things stood at checkpoint `id`, before its prompt:
    /// forget the conversation from that prompt on, put the project's files
    /// back as they were, or both.
    Rewind { id: u32, conversation: bool, files: bool },
}

/// How tool calls get permission.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    /// Reading is free; writing and running commands ask.
    #[default]
    Default,
    /// Runs what looks safe, asks before anything risky.
    Auto,
    /// Read-only: the agent investigates and proposes, changes nothing.
    Plan,
    /// Everything runs without asking.
    Bypass,
}

impl Mode {
    pub fn name(self) -> &'static str {
        match self {
            Mode::Default => "default",
            Mode::Auto => "auto",
            Mode::Plan => "plan",
            Mode::Bypass => "bypass permissions",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalDecision {
    Approve,
    /// Approve this call and, from now on, the calls `rules` allow (see
    /// `sqwrt_core::rules`), usually the request's `suggested`. They hold
    /// for the rest of the session at once; `save` says the client keeps
    /// them in the user's settings too, which is the client's to write.
    /// No rules and no `save` allow the whole tool for the session.
    Always {
        #[serde(default)]
        rules: Vec<String>,
        #[serde(default)]
        save: bool,
    },
    Deny,
}

/// Core → client.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Event {
    pub session: SessionId,
    #[serde(flatten)]
    pub kind: EventKind,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum EventKind {
    SessionStarted {
        parent: Option<SessionId>,
        /// The parent's tool call that started this subagent.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        call_id: Option<String>,
    },
    TextDelta {
        text: String,
    },
    /// A piece of what the model shows of its thinking. It ends when
    /// anything else of the response comes.
    Thinking {
        text: String,
    },
    ApprovalRequest {
        call_id: String,
        tool: String,
        input: Value,
        /// Why it needs a yes, when a rule flagged it (auto mode).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
        /// The rules "always" would add: what lets this call, and calls
        /// like it, run without asking. Empty when no rule could.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        suggested: Vec<String>,
        /// Asked whatever the rules say, and every time: the call leaves
        /// the sandbox, or a subagent's call could send out a secret the
        /// session read. "Always" lifts nothing here, so a client offers
        /// only a yes for this call and a no.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        forced: bool,
    },
    ToolCallBegin {
        call_id: String,
        tool: String,
        input: Value,
    },
    /// Pictures a tool call hands over with its result, said just before
    /// the call ends: a screenshot, an image that was read.
    ToolImages {
        call_id: String,
        images: Vec<sqwrt_llm::Image>,
    },
    ToolCallEnd {
        call_id: String,
        output: String,
        is_error: bool,
    },
    TurnComplete,
    TurnAborted {
        reason: String,
    },
    ModelChanged {
        model: String,
    },
    ModeChanged {
        mode: Mode,
    },
    /// A different account of the provider answered than the last time.
    AccountUsed {
        account: String,
    },
    /// The effort requests now go out with; None is the model's default.
    EffortChanged {
        effort: Option<Effort>,
    },
    /// How full the context is after a response, in tokens.
    Usage {
        used: u64,
        window: u64,
    },
    /// Tokens one model response took, as the provider counted them; sent
    /// once per response, summaries included, by the session that made it
    /// (a subagent on its own id). `input` is the whole prompt, the cache
    /// counts are parts of it.
    Tokens {
        input: u64,
        output: u64,
        cache_read: u64,
        cache_write: u64,
    },
    /// What is left of the account's rate limit after a response, when
    /// the provider says.
    Limits(Limits),
    /// The response broke off or the server failed; the same request goes
    /// out again shortly. What it had streamed is discarded.
    Retrying {
        attempt: u32,
        of: u32,
        reason: String,
    },
    /// A prompt is about to join the conversation; [`Op::Rewind`] can come
    /// back to this point by `id`.
    Checkpoint {
        id: u32,
        /// Whether the project's files were saved with it.
        files: bool,
        /// What they were saved as: the name the saver gave them, which
        /// tells what changed since.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        saved: Option<String>,
        /// Why they were not, when saving them failed.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
    },
    /// The session went back to a checkpoint.
    Rewound {
        id: u32,
        /// The conversation from that prompt on is gone.
        conversation: bool,
        /// The files that were put back; None when files were not asked for.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        files: Option<Vec<String>>,
        /// A checkpoint of the files as they were just before, when any
        /// changed: going back to it undoes this.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        undo: Option<u32>,
    },
    /// The conversation is being summarized to free context.
    Compacting,
    /// The summary that now stands in for the conversation.
    Compacted {
        summary: String,
    },
    /// The model named the conversation after its first prompt.
    Titled {
        title: String,
    },
    /// A hook said something for the user, or failed.
    HookNote {
        event: String,
        text: String,
        is_error: bool,
    },
    /// Something went wrong outside a turn (e.g. an unknown model).
    Error {
        message: String,
    },
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn approvals_on_the_wire() {
        let always = ApprovalDecision::Always { rules: vec!["bash(npm test *)".into()], save: true };
        assert_eq!(serde_json::to_value(&always).unwrap(), json!({ "always": { "rules": ["bash(npm test *)"], "save": true } }));
        assert_eq!(serde_json::to_value(ApprovalDecision::Approve).unwrap(), json!("approve"));
        let bare: ApprovalDecision = serde_json::from_value(json!({ "always": {} })).unwrap();
        assert_eq!(bare, ApprovalDecision::Always { rules: vec![], save: false }, "the whole tool, for the session");

        let asked = EventKind::ApprovalRequest { call_id: "c".into(), tool: "bash".into(), input: json!({}), reason: None, suggested: vec![], forced: false };
        let wire = serde_json::to_value(&asked).unwrap();
        assert!(wire.get("suggested").is_none() && wire.get("forced").is_none(), "{wire}");
        assert_eq!(serde_json::from_value::<EventKind>(wire).unwrap(), asked);
    }
}
