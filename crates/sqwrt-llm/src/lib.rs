//! Provider-agnostic model types and the [`Provider`] trait.
//!
//! Providers translate these types to their wire format and back. They are
//! responsible for assembling streamed tool-call JSON fragments, so the core
//! only ever sees complete [`StreamEvent::ToolUse`] events.

use futures::stream::BoxStream;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    User,
    Assistant,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Message {
    pub role: Role,
    pub content: Vec<ContentBlock>,
}

impl Message {
    pub fn user_text(text: impl Into<String>) -> Self {
        Self {
            role: Role::User,
            content: vec![ContentBlock::Text { text: text.into() }],
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ContentBlock {
    Text {
        text: String,
    },
    ToolUse {
        id: String,
        name: String,
        input: Value,
    },
    ToolResult {
        tool_use_id: String,
        content: String,
        is_error: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Request {
    pub model: String,
    pub system: Option<String>,
    pub messages: Vec<Message>,
    pub tools: Vec<ToolSpec>,
    pub max_tokens: u32,
    /// How hard the model should think. None sends nothing, so the model
    /// runs at its own default.
    pub effort: Option<Effort>,
}

/// How much work a model puts into a response: thinking, tool calls and
/// text. Each protocol maps it to its own knob; not every model takes
/// every level.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Effort {
    Low,
    Medium,
    High,
    #[serde(rename = "xhigh")]
    XHigh,
    Max,
}

impl Effort {
    pub const ALL: [Effort; 5] = [Effort::Low, Effort::Medium, Effort::High, Effort::XHigh, Effort::Max];

    pub fn name(self) -> &'static str {
        match self {
            Effort::Low => "low",
            Effort::Medium => "medium",
            Effort::High => "high",
            Effort::XHigh => "xhigh",
            Effort::Max => "max",
        }
    }

    /// The output limit for a request at this level. Thinking counts toward
    /// it, so the top levels need more room than `base` or they stop
    /// mid-thought.
    pub fn max_tokens(self, base: u32) -> u32 {
        match self {
            Effort::Low | Effort::Medium | Effort::High => base,
            Effort::XHigh => base.max(32_768),
            Effort::Max => base.max(65_536),
        }
    }

    /// The closest level `levels` offers: this one, else the highest below
    /// it, else the lowest there is. None when `levels` is empty.
    pub fn within(self, levels: &[Effort]) -> Option<Effort> {
        levels.iter().copied().filter(|l| *l <= self).max().or_else(|| levels.iter().copied().min())
    }
}

impl std::fmt::Display for Effort {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.name())
    }
}

impl std::str::FromStr for Effort {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Effort::ALL
            .into_iter()
            .find(|e| e.name().eq_ignore_ascii_case(s.trim()))
            .ok_or_else(|| format!("unknown effort `{s}` (expected low, medium, high, xhigh or max)"))
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum StreamEvent {
    TextDelta(String),
    ToolUse { id: String, name: String, input: Value },
    /// Tokens the request took in (prompt, cached or not) and gave out.
    /// Providers report it once per response, when the API tells them.
    Usage { input: u64, output: u64 },
    /// The account of a pool that took the request, by its label.
    Account(String),
    Done { stop: StopReason },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StopReason {
    EndTurn,
    ToolUse,
    MaxTokens,
    Other(String),
}

#[derive(Debug, thiserror::Error)]
pub enum LlmError {
    #[error("transport error: {0}")]
    Transport(String),
    #[error("api error {status}: {body}")]
    Api { status: u16, body: String },
    #[error("failed to decode response: {0}")]
    Decode(String),
}

pub trait Provider: Send + Sync {
    fn name(&self) -> &str;

    /// Start a streamed completion. The stream ends after [`StreamEvent::Done`]
    /// or the first error.
    fn stream(&self, request: Request) -> BoxStream<'static, Result<StreamEvent, LlmError>>;
}
