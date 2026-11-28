//! Wire protocol between the sqwrt core and its clients (TUI, IDE, headless).
//!
//! Clients send [`Op`]s, the core answers with a stream of [`Event`]s. Every
//! event carries the [`SessionId`] it belongs to, so subagent sessions (hyphae)
//! stream through the same bus as their parent and a client can render the tree.

use serde::{Deserialize, Serialize};
use serde_json::Value;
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
    UserInput { text: String },
    Approval { call_id: String, decision: ApprovalDecision },
    Interrupt,
    /// Switch to another `provider/model`. History is kept; it is provider-agnostic.
    SetModel { model: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalDecision {
    Approve,
    /// Approve this tool for the rest of the session.
    ApproveForSession,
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
    },
    TextDelta {
        text: String,
    },
    ApprovalRequest {
        call_id: String,
        tool: String,
        input: Value,
    },
    ToolCallBegin {
        call_id: String,
        tool: String,
        input: Value,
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
    /// Something went wrong outside a turn (e.g. an unknown model).
    Error {
        message: String,
    },
}
