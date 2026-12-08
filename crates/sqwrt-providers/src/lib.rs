//! Providers as data.
//!
//! There are only a handful of wire protocols ([`Protocol`]); each is
//! implemented once. A provider is just a protocol, a base URL and a pool of
//! accounts, discovered and stored at runtime — no code per vendor.

mod anthropic;
mod catalog;
mod chain;
pub mod chatgpt;
pub mod devin;
mod discover;
pub mod metadata;
pub mod google;
pub mod kiro;
pub mod oauth;
mod openai;
mod pool;
mod responses;
mod signin;
mod store;
pub mod usage;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub use catalog::{CATALOG, Preset};
pub use chain::{Chain, Link};
pub use discover::{Discovered, discover, list_models};
pub use pool::Pool;
pub use usage::{Limit, Usage};
pub use store::{COMBO, Config, Credentials, ModelInfo, Price, ProviderConfig, Secret, Store, Strategy};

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
    /// Gemini's own API, with an AI Studio key: the same `contents`/`parts`
    /// as they are.
    Gemini,
    /// The Kiro Runtime Service: JSON in, an AWS binary event stream out.
    /// What a signed-in Kiro subscription speaks.
    Kiro,
    /// The Agent Client Protocol on stdio, to the Devin CLI's own agent:
    /// what a signed-in Devin account speaks.
    Acp,
}

impl std::fmt::Display for Protocol {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Protocol::OpenAi => "openai-compatible",
            Protocol::Anthropic => "anthropic",
            Protocol::Responses => "openai-responses",
            Protocol::Google => "google-code-assist",
            Protocol::Gemini => "gemini",
            Protocol::Kiro => "kiro-runtime",
            Protocol::Acp => "devin-acp",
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
            "gemini" => Ok(Protocol::Gemini),
            "kiro" | "kiro-runtime" => Ok(Protocol::Kiro),
            "acp" | "devin-acp" => Ok(Protocol::Acp),
            other => Err(format!("unknown protocol `{other}` (expected openai, responses, anthropic, gemini, google, kiro or acp)")),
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
        Protocol::Google | Protocol::Gemini => google::efforts(model),
        Protocol::Kiro => kiro::efforts(model),
        // The effort is part of the model's id.
        Protocol::Acp => &[],
        Protocol::OpenAi | Protocol::Anthropic | Protocol::Responses => &sqwrt_llm::Effort::ALL,
    }
}

/// Attach auth for `protocol`. An empty key (local servers) sends no auth.
fn authorize(rb: reqwest::RequestBuilder, protocol: Protocol, key: &str) -> reqwest::RequestBuilder {
    match protocol {
        Protocol::OpenAi | Protocol::Responses | Protocol::Google | Protocol::Kiro | Protocol::Acp if key.is_empty() => rb,
        Protocol::OpenAi | Protocol::Responses | Protocol::Google | Protocol::Kiro | Protocol::Acp => rb.bearer_auth(key),
        Protocol::Anthropic => {
            let rb = rb.header("anthropic-version", ANTHROPIC_VERSION);
            if key.is_empty() { rb } else { rb.header("x-api-key", key) }
        }
        Protocol::Gemini if key.is_empty() => rb,
        Protocol::Gemini => rb.header("x-goog-api-key", key),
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
    // Unique beyond the response: approvals find their call by its id, and
    // a subagent's first call would otherwise share its parent's.
    let id = if id.is_empty() { format!("call_{fallback_index}_{}", &uuid::Uuid::new_v4().simple().to_string()[..8]) } else { id };
    sqwrt_llm::StreamEvent::ToolUse { id, name, input }
}

/// A tool call whose arguments are still streaming in.
#[derive(Default)]
struct PartialCall {
    id: String,
    name: String,
    args: String,
}

impl PartialCall {
    /// The call, once its last fragment has arrived.
    fn finish(self, index: u64) -> sqwrt_llm::StreamEvent {
        finish_tool_call(self.id, self.name, &self.args, index)
    }
}

/// One server-sent event of a streamed answer.
enum Sse {
    /// The event's name (`message` when it has none) and its data.
    Event(String, Value),
    /// `data: [DONE]`: the server says the answer is over.
    Done,
}

/// The server-sent events of `resp`, their data decoded as JSON. A broken
/// connection is a transport error, data that is not JSON a decode error.
fn events(resp: reqwest::Response) -> futures::stream::BoxStream<'static, Result<Sse, sqwrt_llm::LlmError>> {
    use eventsource_stream::Eventsource;
    use futures::StreamExt;
    use sqwrt_llm::LlmError;

    Box::pin(resp.bytes_stream().eventsource().map(|ev| {
        let ev = ev.map_err(|e| LlmError::Transport(e.to_string()))?;
        if ev.data == "[DONE]" {
            return Ok(Sse::Done);
        }
        let data = serde_json::from_str(&ev.data).map_err(|e| LlmError::Decode(e.to_string()))?;
        Ok(Sse::Event(ev.event, data))
    }))
}

/// A response that streams `body` as server-sent events, from a one-shot
/// local server, for the parsers' tests.
#[cfg(test)]
pub(crate) async fn sse(body: &str) -> reqwest::Response {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let reply = format!("HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\n\r\n{body}", body.len());
    tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        let mut seen = Vec::new();
        let mut buf = [0u8; 1024];
        while !seen.windows(4).any(|w| w == b"\r\n\r\n") {
            match sock.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => seen.extend_from_slice(&buf[..n]),
            }
        }
        sock.write_all(reply.as_bytes()).await.unwrap();
        sock.shutdown().await.ok();
    });
    reqwest::get(format!("http://{addr}/")).await.unwrap()
}

/// A response whose body is `body`, served once from a local server, for
/// the parsers of streams that are not server-sent events.
#[cfg(test)]
pub(crate) async fn bytes(body: &[u8]) -> reqwest::Response {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let mut reply =
        format!("HTTP/1.1 200 OK\r\ncontent-type: application/vnd.amazon.eventstream\r\ncontent-length: {}\r\n\r\n", body.len())
            .into_bytes();
    reply.extend_from_slice(body);
    tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        let mut seen = Vec::new();
        let mut buf = [0u8; 1024];
        while !seen.windows(4).any(|w| w == b"\r\n\r\n") {
            match sock.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => seen.extend_from_slice(&buf[..n]),
            }
        }
        sock.write_all(&reply).await.unwrap();
        sock.shutdown().await.ok();
    });
    reqwest::get(format!("http://{addr}/")).await.unwrap()
}

/// Every event a parsed stream yields, up to and including the first error.
#[cfg(test)]
pub(crate) async fn collect(
    mut stream: futures::stream::BoxStream<'static, Result<sqwrt_llm::StreamEvent, sqwrt_llm::LlmError>>,
) -> Vec<Result<sqwrt_llm::StreamEvent, String>> {
    use futures::StreamExt;
    let mut out = Vec::new();
    while let Some(ev) = stream.next().await {
        let failed = ev.is_err();
        out.push(ev.map_err(|e| e.to_string()));
        if failed {
            break;
        }
    }
    out
}
