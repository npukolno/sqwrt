//! Provider-agnostic model types and the [`Provider`] trait.
//!
//! Providers translate these types to their wire format and back. They are
//! responsible for assembling streamed tool-call JSON fragments, so the core
//! only ever sees complete [`StreamEvent::ToolUse`] events.

use std::sync::Arc;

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

    /// A prompt with pictures after its text.
    pub fn user(text: impl Into<String>, images: Vec<Image>) -> Self {
        let mut m = Self::user_text(text);
        m.content.extend(images.into_iter().map(ContentBlock::Image));
        m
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
    /// What the model thought before it answered, kept to be sent back.
    Reasoning(Reasoning),
    /// A picture the user attached, e.g. a screenshot.
    Image(Image),
}

/// An image as the APIs take it inline: its type and its bytes in base64.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Image {
    /// `image/png`, `image/jpeg`, `image/gif` or `image/webp`.
    pub media_type: String,
    pub data: String,
}

impl Image {
    /// The largest image sent; Anthropic refuses more than 5 MB.
    pub const MAX_BYTES: usize = 5 * 1024 * 1024;

    /// The kinds every API takes.
    pub const KINDS: [&'static str; 4] = ["image/png", "image/jpeg", "image/gif", "image/webp"];

    /// The kind of image `bytes` are, going by how they begin, when it is
    /// one of [`Image::KINDS`].
    pub fn kind(bytes: &[u8]) -> Option<&'static str> {
        Some(match bytes {
            [0x89, b'P', b'N', b'G', ..] => "image/png",
            [0xFF, 0xD8, 0xFF, ..] => "image/jpeg",
            [b'G', b'I', b'F', b'8', ..] => "image/gif",
            [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => "image/webp",
            _ => return None,
        })
    }

    /// An image from its bytes, when they are one of the kinds every API
    /// takes. The type comes from the bytes, not a file name.
    pub fn from_bytes(bytes: &[u8]) -> Result<Image, String> {
        use base64::Engine;
        let Some(media_type) = Self::kind(bytes) else { return Err("not a PNG, JPEG, GIF or WebP image".into()) };
        if bytes.len() > Self::MAX_BYTES {
            return Err(format!("the image is {} MB; at most 5 MB go to the model", bytes.len() / (1024 * 1024)));
        }
        Ok(Image { media_type: media_type.into(), data: base64::engine::general_purpose::STANDARD.encode(bytes) })
    }

    /// `data:` URL, as the OpenAI formats take it.
    pub fn data_url(&self) -> String {
        format!("data:{};base64,{}", self.media_type, self.data)
    }
}

/// A model's reasoning, kept so it can go back to the model unchanged: it
/// then keeps its train of thought across tool calls, and some APIs refuse
/// a conversation that lost it (DeepSeek with tools, Anthropic thinking).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Reasoning {
    pub format: ReasoningFormat,
    /// The model that produced it. Signatures only hold for that model, so
    /// after a switch it is dropped instead of sent.
    pub model: String,
    /// What the model showed of its thinking (a summary on the Responses
    /// API); may be empty.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub text: String,
    /// What the API must get back verbatim: Anthropic's `signature` or
    /// redacted `data`, the Responses `encrypted_content`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<String>,
    /// The Responses item id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// Who returned it, as `provider/account`, when a pool did. Encrypted
    /// reasoning and signatures only hold for the caller they were issued
    /// to, so another account must not be sent them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issuer: Option<String>,
}

impl Reasoning {
    /// Whether this can be sent back as `format` to `model`.
    pub fn replays_as(&self, format: ReasoningFormat, model: &str) -> bool {
        self.format == format && self.model == model
    }
}

/// The wire shape a [`Reasoning`] came in; each protocol takes back only its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReasoningFormat {
    /// An Anthropic `thinking` block.
    AnthropicThinking,
    /// An Anthropic `redacted_thinking` block.
    AnthropicRedacted,
    /// A Responses `reasoning` output item.
    Responses,
    /// Chat completions' `reasoning_content` (or OpenRouter's `reasoning`).
    ChatCompletions,
    /// Kiro's `reasoningContent`: thinking text with a signature that only
    /// the Kiro Runtime Service verifies.
    Kiro,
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
    /// Shared with the session's history, so that a request, and every
    /// retry or failover of it, costs a pointer rather than a copy of the
    /// whole conversation.
    pub messages: Arc<Vec<Message>>,
    pub tools: Vec<ToolSpec>,
    pub max_tokens: u32,
    /// How hard the model should think. None sends nothing, so the model
    /// runs at its own default.
    pub effort: Option<Effort>,
    /// The same for a whole conversation, so an API that routes by it
    /// (the Responses `prompt_cache_key`) keeps its prompt cache warm.
    pub cache_key: Option<String>,
    /// Give the model the provider's own web search, which runs on the
    /// provider's side; what it read comes back as [`StreamEvent::Source`].
    /// Only for a provider that [`Provider::searches`].
    pub web_search: bool,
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
    /// A piece of what the model shows of its thinking, as it comes, for
    /// those who watch; the finished [`StreamEvent::Reasoning`] follows.
    ReasoningDelta(String),
    /// A finished piece of reasoning, in the order the model produced it.
    Reasoning(Reasoning),
    /// What the response cost in tokens. Providers report it once per
    /// response, when the API tells them.
    Usage(Tokens),
    /// The account of a pool that took the request, by its label.
    Account(String),
    /// What is left of the account's rate limit, when the response said.
    Limits(Limits),
    /// A page the provider's own web search found or the answer cites.
    Source(Source),
    Done { stop: StopReason },
}

/// A web page behind an answer. The same page may come more than once, as
/// a result and again as each passage cited from it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Source {
    pub url: String,
    pub title: String,
    /// What the answer took from it, when the provider says.
    pub snippet: String,
}

/// What is left of a rate limit, as a response's headers tell it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Limits {
    /// Requests in the current window.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requests: Option<Quota>,
    /// Tokens in the current window.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens: Option<Quota>,
}

/// How much is left of how much.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Quota {
    pub left: u64,
    pub of: u64,
}

impl Limits {
    /// The share that is left, in percent, of whichever runs out first.
    pub fn percent_left(&self) -> Option<u8> {
        [self.requests, self.tokens]
            .into_iter()
            .flatten()
            .filter(|q| q.of > 0)
            .map(|q| (q.left.min(q.of) * 100 / q.of) as u8)
            .min()
    }
}

/// Tokens one or more responses took. `input` is the whole prompt, cached
/// or not; `cache_read` and `cache_write` are the parts of it read from and
/// written to the provider's prompt cache.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tokens {
    pub input: u64,
    pub output: u64,
    #[serde(default)]
    pub cache_read: u64,
    #[serde(default)]
    pub cache_write: u64,
}

impl std::ops::AddAssign for Tokens {
    fn add_assign(&mut self, other: Tokens) {
        self.input += other.input;
        self.output += other.output;
        self.cache_read += other.cache_read;
        self.cache_write += other.cache_write;
    }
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

    /// Whether `model` can be sent [`Request::web_search`].
    fn searches(&self, _model: &str) -> bool {
        false
    }
}
