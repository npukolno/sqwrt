//! Providers as data.
//!
//! There are only a handful of wire protocols ([`Protocol`]); each is
//! implemented once. A provider is just a protocol, a base URL and a pool of
//! accounts, discovered and stored at runtime — no code per vendor.

mod anthropic;
mod catalog;
pub mod chatgpt;
mod discover;
pub mod google;
mod openai;
mod pool;
mod responses;
mod store;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub use catalog::{CATALOG, Preset};
pub use discover::{Discovered, discover, list_models};
pub use pool::Pool;
pub use store::{Config, Credentials, ModelInfo, ProviderConfig, Secret, Store, Strategy};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Protocol {
    /// OpenAI chat completions and everything that copies it
    /// (OpenRouter, Groq, DeepSeek, ollama, llama.cpp, vLLM, LM Studio…).
    #[serde(rename = "openai")]
    OpenAi,
    Anthropic,
    /// OpenAI's Responses API: OpenAI, ChatGPT plans and gateways that copy it.
    Responses,
    /// Gemini's `contents`/`parts`, wrapped for Google's Cloud Code Assist
    /// backend: what signed-in Gemini CLI and Antigravity accounts speak.
    Google,
}

impl std::fmt::Display for Protocol {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Protocol::OpenAi => "openai-compatible",
            Protocol::Anthropic => "anthropic",
            Protocol::Responses => "openai-responses",
            Protocol::Google => "google-code-assist",
        })
    }
}

impl std::str::FromStr for Protocol {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "openai" | "openai-compatible" => Ok(Protocol::OpenAi),
            "anthropic" => Ok(Protocol::Anthropic),
            "responses" | "openai-responses" => Ok(Protocol::Responses),
            "google" | "google-code-assist" => Ok(Protocol::Google),
            other => Err(format!("unknown protocol `{other}` (expected openai, responses, anthropic or google)")),
        }
    }
}

const ANTHROPIC_VERSION: &str = "2023-06-01";

/// The efforts `model` can be sent over `protocol`, lowest first, for a
/// model whose list did not declare its own: every level, except that
/// Cloud Code Assist maps them for Gemini only. A level the model refuses
/// comes back as the API's error.
pub fn efforts(protocol: Protocol, model: &str) -> &'static [sqwrt_llm::Effort] {
    match protocol {
        Protocol::Google => google::efforts(model),
        Protocol::OpenAi | Protocol::Anthropic | Protocol::Responses => &sqwrt_llm::Effort::ALL,
    }
}

/// Attach auth for `protocol`. An empty key (local servers) sends no auth.
fn authorize(rb: reqwest::RequestBuilder, protocol: Protocol, key: &str) -> reqwest::RequestBuilder {
    match protocol {
        Protocol::OpenAi | Protocol::Responses | Protocol::Google if key.is_empty() => rb,
        Protocol::OpenAi | Protocol::Responses | Protocol::Google => rb.bearer_auth(key),
        Protocol::Anthropic => {
            let rb = rb.header("anthropic-version", ANTHROPIC_VERSION);
            if key.is_empty() { rb } else { rb.header("x-api-key", key) }
        }
    }
}

/// Assemble a streamed tool call. Malformed JSON is passed through as a string
/// so the tool reports a readable input error to the model instead of the
/// whole turn failing.
fn finish_tool_call(id: String, name: String, args: &str, fallback_index: u64) -> sqwrt_llm::StreamEvent {
    let input = if args.trim().is_empty() {
        json!({})
    } else {
        serde_json::from_str(args).unwrap_or_else(|_| Value::String(args.to_owned()))
    };
    let id = if id.is_empty() { format!("call_{fallback_index}") } else { id };
    sqwrt_llm::StreamEvent::ToolUse { id, name, input }
}
