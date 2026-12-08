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

/// What a refusal's body means for the user, when a plan's vendor says it
/// in words of its own: ChatGPT's error codes, for an account signed in to
/// a plan, Google's spent quota and Kiro's reasons for any.
fn explain(body: &str, signed_in: bool) -> Option<String> {
    let plan = || chatgpt::error_code(body).as_deref().and_then(chatgpt::explain);
    signed_in.then(plan).flatten().or_else(|| google::explain(body)).or_else(|| kiro::explain(body))
}

/// The conversation in turns whose roles alternate, as Anthropic and
/// Gemini insist: an interrupted turn can leave two user messages in a
/// row, and they go as one. The blocks are borrowed, not copied.
fn merge_consecutive(messages: &[sqwrt_llm::Message]) -> Vec<(sqwrt_llm::Role, Vec<&sqwrt_llm::ContentBlock>)> {
    let mut out: Vec<(sqwrt_llm::Role, Vec<&sqwrt_llm::ContentBlock>)> = Vec::with_capacity(messages.len());
    for m in messages {
        match out.last_mut() {
            Some((role, blocks)) if *role == m.role => blocks.extend(&m.content),
            _ => out.push((m.role, m.content.iter().collect())),
        }
    }
    out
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

/// The HTTP status an error sent inside a stream stands for. The stream
/// was answered 200 before it failed, but a rate limit, a spent plan or an
/// outage said there is as much a reason for a chain to move on as one
/// said before it; a request the server calls wrong is still the request's.
/// `err` is the error object: Anthropic's `type`, OpenAI's `code` or
/// `type`, Google's `code` and `status`.
fn stream_status(err: &Value) -> u16 {
    if let Some(code) = err["code"].as_u64().filter(|c| (400..600).contains(c)) {
        return code as u16;
    }
    // An event's own type says only that it is an error.
    let named = ["type", "code", "status"]
        .iter()
        .filter_map(|k| err[*k].as_str())
        .filter(|n| *n != "error" && !n.starts_with("response."))
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();
    let says = |words: &[&str]| words.iter().any(|w| named.contains(w));
    if says(&["insufficient_quota", "billing", "payment"]) {
        402
    } else if says(&["rate_limit", "too_many_requests", "usage_limit", "resource_exhausted", "throttl", "quota"]) {
        429
    } else if says(&["overloaded"]) {
        529
    } else if says(&["authentication", "unauthenticated", "unauthorized", "invalid_api_key", "invalid_user"]) {
        401
    } else if says(&["permission", "forbidden", "not_eligible", "not_authorized", "invalid_authorization"]) {
        403
    } else if says(&["not_found"]) {
        404
    } else if says(&["too_large"]) {
        413
    } else if says(&["unavailable"]) {
        503
    } else if says(&["server_error", "api_error", "internal", "timeout", "deadline"]) {
        500
    } else if named.is_empty() {
        // Nothing but words: only the plainest of them are trusted.
        let message = err["message"].as_str().unwrap_or_default().to_lowercase();
        match message {
            m if ["rate limit", "too many requests", "usage limit"].iter().any(|p| m.contains(p)) => 429,
            m if m.contains("overloaded") => 529,
            _ => 400,
        }
    } else {
        400
    }
}

/// The most of a body the trace log keeps.
const TRACED: usize = 64 * 1024;

/// `body` cut to what the trace log keeps, on a character's edge.
fn traced(body: &str) -> std::borrow::Cow<'_, str> {
    if body.len() <= TRACED {
        return body.into();
    }
    let mut end = TRACED;
    while !body.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}… ({} bytes in all)", &body[..end], body.len()).into()
}

/// Send `rb`, logging it: the method and URL with `about` (the model, the
/// account…) before, the status and the time it took after, at `debug`;
/// the headers and the body sent at `trace`. Every request to a vendor
/// goes through here, so that the log tells them all; the logger redacts
/// what is secret in them.
pub(crate) async fn send(rb: reqwest::RequestBuilder, about: &str) -> reqwest::Result<reqwest::Response> {
    let (client, request) = rb.build_split();
    let request = request?;
    let (method, url) = (request.method().clone(), request.url().clone());
    log::debug!("{method} {url}{about}");
    if log::log_enabled!(log::Level::Trace) {
        let headers: String = request.headers().iter().map(|(k, v)| format!("\n{k}: {}", v.to_str().unwrap_or("…"))).collect();
        let body = request.body().and_then(|b| b.as_bytes()).map(String::from_utf8_lossy).unwrap_or_default();
        log::trace!("{method} {url} sends:{headers}\n{}", traced(&body));
    }
    let started = std::time::Instant::now();
    let answered = client.execute(request).await;
    let ms = started.elapsed().as_millis();
    match &answered {
        Ok(resp) => log::debug!("{} from {method} {url} in {ms} ms", resp.status()),
        Err(e) => log::debug!("{method} {url} failed after {ms} ms: {e}"),
    }
    answered
}

/// The body of `resp` as text, which the trace log keeps.
pub(crate) async fn text(resp: reqwest::Response) -> reqwest::Result<String> {
    let url = resp.url().clone();
    let text = resp.text().await?;
    log::trace!("{url} answered: {}", traced(&text));
    Ok(text)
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
        let ev = ev.map_err(|e| {
            log::debug!("the stream broke: {e}");
            LlmError::Transport(e.to_string())
        })?;
        log::trace!("event {}: {}", ev.event, traced(&ev.data));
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

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{explain, stream_status};

    #[test]
    fn a_refusal_is_explained_by_the_vendor_that_knows_it() {
        let limit = r#"{"error":{"code":"subscription_sharing_usage_limit_exceeded","message":"limit"}}"#;
        assert!(explain(limit, true).unwrap().contains(crate::chatgpt::USAGE_URL));
        assert_eq!(explain(limit, false), None, "an API key has no plan");
        let quota = r#"{"error":{"code":429,"status":"RESOURCE_EXHAUSTED"}}"#;
        assert!(explain(quota, false).unwrap().contains(crate::google::USAGE_URL));
        assert!(explain(r#"{"reason":"MONTHLY_REQUEST_COUNT"}"#, true).unwrap().contains(crate::kiro::USAGE_URL));
        assert_eq!(explain("slow down", true), None);
    }

    #[test]
    fn an_error_inside_a_stream_keeps_the_status_it_stands_for() {
        let cases = [
            // Anthropic names a type.
            (json!({ "type": "rate_limit_error", "message": "slow down" }), 429),
            (json!({ "type": "overloaded_error", "message": "Overloaded" }), 529),
            (json!({ "type": "api_error", "message": "Internal server error" }), 500),
            (json!({ "type": "authentication_error", "message": "invalid x-api-key" }), 401),
            (json!({ "type": "permission_error", "message": "no" }), 403),
            (json!({ "type": "billing_error", "message": "add credits" }), 402),
            (json!({ "type": "request_too_large", "message": "too big" }), 413),
            (json!({ "type": "invalid_request_error", "message": "prompt is too long" }), 400),
            // OpenAI and the Responses API name a code, ChatGPT plans theirs.
            (json!({ "code": "rate_limit_exceeded", "message": "Rate limit reached" }), 429),
            (json!({ "code": "insufficient_quota", "type": "insufficient_quota" }), 402),
            (json!({ "code": "usage_limit_reached" }), 429),
            (json!({ "code": "subscription_sharing_usage_limit_exceeded", "message": "limit" }), 429),
            (json!({ "code": "subscription_sharing_usage_unavailable" }), 503),
            (json!({ "code": "subscription_sharing_user_not_eligible" }), 403),
            (json!({ "code": "server_error", "message": "oops" }), 500),
            (json!({ "code": "context_length_exceeded" }), 400),
            (json!({ "type": "error", "code": "rate_limit_exceeded" }), 429),
            // Google's code is the status; gateways send a number too.
            (json!({ "code": 429, "status": "RESOURCE_EXHAUSTED" }), 429),
            (json!({ "status": "UNAVAILABLE", "message": "try later" }), 503),
            (json!({ "code": 502, "message": "upstream" }), 502),
            // Only words: the plainest are trusted, the rest is the request's.
            (json!({ "message": "Too many requests, slow down" }), 429),
            (json!({ "type": "error", "message": "Rate limit reached" }), 429),
            (json!({ "message": "the field `quota` is wrong" }), 400),
            (json!({}), 400),
        ];
        for (err, status) in cases {
            assert_eq!(stream_status(&err), status, "{err}");
        }
    }
}
