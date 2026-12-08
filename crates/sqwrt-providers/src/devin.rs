//! A Devin account used through the Devin CLI's own agent, over the Agent
//! Client Protocol on stdio: `devin acp`, JSON-RPC one line at a time.
//!
//! The agent runs as Devin's summarizer, which has no tools, and is handed
//! the whole conversation as one prompt: sqwrt's instructions, its tools and
//! what was said and run so far. It answers with text, or with tool calls
//! written as `<tool>{"name": …, "arguments": …}</tool>`, which sqwrt runs as
//! it runs any model's. Each request is a fresh `devin acp` process in a home
//! of its own, so the user's MCP servers, rules and sessions stay out of it.

use std::path::PathBuf;
use std::process::Stdio;

use async_stream::try_stream;
use futures::stream::BoxStream;
use serde_json::{Value, json};
use sqwrt_llm::{ContentBlock, LlmError, Reasoning, ReasoningFormat, Request, Role, StopReason, StreamEvent, Tokens};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout};

use crate::ModelInfo;

/// The provider's stored base URL: there is no host, only the local CLI.
pub const BASE: &str = "devin://acp";
const OPEN: &str = "<tool>";
const CLOSE: &str = "</tool>";
const SUMMARY_OPEN: &str = "<summary>";
const SUMMARY_CLOSE: &str = "</summary>";

static BINARY: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

/// Run this program instead of the Devin CLI. Tests only.
#[doc(hidden)]
pub fn use_binary_for_tests(path: PathBuf) {
    let _ = BINARY.set(path);
}

/// Where the Devin CLI may be: `SQWRT_DEVIN_BIN`, the PATH, then where its
/// installer puts it.
fn candidates() -> Vec<PathBuf> {
    if let Some(b) = BINARY.get() {
        return vec![b.clone()];
    }
    let mut out: Vec<PathBuf> = std::env::var_os("SQWRT_DEVIN_BIN").map(PathBuf::from).into_iter().collect();
    out.push("devin".into());
    if let Some(home) = dirs::home_dir() {
        out.extend([".local/bin/devin", ".local/share/devin/bin/devin", ".devin/bin/devin"].map(|p| home.join(p)));
    }
    out
}

/// A home of its own for the CLI: without the user's config it starts none of
/// their MCP servers and reads none of their rules, and its sessions land here.
fn home() -> PathBuf {
    let user = std::env::var("USER").or_else(|_| std::env::var("USERNAME")).unwrap_or_else(|_| "user".into());
    std::env::temp_dir().join(format!("sqwrt-devin-{user}"))
}

fn spawn(key: &str, args: &[&str]) -> Result<Child, LlmError> {
    let home = home();
    let _ = std::fs::create_dir_all(&home);
    for bin in candidates() {
        let mut cmd = tokio::process::Command::new(&bin);
        cmd.args(args)
            .current_dir(&home)
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", home.join("config"))
            .env("XDG_DATA_HOME", home.join("data"))
            .env("XDG_STATE_HOME", home.join("state"))
            .env("XDG_CACHE_HOME", home.join("cache"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        if !key.is_empty() {
            cmd.env("WINDSURF_API_KEY", key);
        }
        match cmd.spawn() {
            Ok(child) => return Ok(child),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(LlmError::Transport(format!("starting {}: {e}", bin.display()))),
        }
    }
    Err(LlmError::Transport(
        "the Devin CLI is not installed: get it from https://cli.devin.ai, or point SQWRT_DEVIN_BIN at it".into(),
    ))
}

/// The account a session token belongs to and its plan, as `devin auth status` says.
pub(crate) async fn whoami(key: &str) -> anyhow::Result<(String, String)> {
    let child = spawn(key, &["auth", "status"]).map_err(|e| anyhow::anyhow!("{e}"))?;
    let out = child.wait_with_output().await?;
    let text = String::from_utf8_lossy(&out.stdout);
    let field = |name: &str| {
        text.lines().find_map(|l| l.trim().strip_prefix(name).map(|v| v.trim().to_owned())).filter(|v| !v.is_empty())
    };
    let email = field("Email:").or_else(|| field("Name:"));
    match email {
        Some(email) => Ok((email, field("Plan:").or_else(|| field("Tier:")).unwrap_or_default())),
        None => anyhow::bail!("the Devin CLI did not accept the sign-in: {}", text.lines().next().unwrap_or("no answer")),
    }
}

/// One `devin acp` process, spoken to line by line.
struct Agent {
    _child: Child,
    stdin: ChildStdin,
    lines: Lines<BufReader<ChildStdout>>,
    next_id: u64,
}

/// What the agent sent.
enum Incoming {
    /// The answer to one of our calls.
    Answer { id: u64, result: Result<Value, (i64, String)> },
    /// Something it tells us: an update of the session.
    Notice { method: String, params: Value },
    /// Something it asks of us.
    Ask { id: Value, method: String },
}

impl Agent {
    async fn start(key: &str, model: Option<&str>) -> Result<Self, LlmError> {
        let mut args = vec!["acp", "--agent-type", "summarizer", "--process-model", "in-process"];
        if let Some(m) = model {
            args.extend(["--model", m]);
        }
        let mut child = spawn(key, &args)?;
        let stdin = child.stdin.take().expect("piped");
        let stdout = child.stdout.take().expect("piped");
        let mut agent = Self { _child: child, stdin, lines: BufReader::new(stdout).lines(), next_id: 1 };
        let init = json!({
            "protocolVersion": 1,
            "clientInfo": { "name": "sqwrt", "version": env!("CARGO_PKG_VERSION") },
            "clientCapabilities": {},
        });
        agent.call("initialize", init).await?;
        Ok(agent)
    }

    async fn send(&mut self, method: &str, params: Value) -> Result<u64, LlmError> {
        let id = self.next_id;
        self.next_id += 1;
        self.write(json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })).await?;
        Ok(id)
    }

    async fn write(&mut self, msg: Value) -> Result<(), LlmError> {
        let line = format!("{msg}\n");
        self.stdin.write_all(line.as_bytes()).await.map_err(|e| LlmError::Transport(format!("writing to the Devin CLI: {e}")))
    }

    async fn next(&mut self) -> Result<Incoming, LlmError> {
        loop {
            let line = self
                .lines
                .next_line()
                .await
                .map_err(|e| LlmError::Transport(format!("reading the Devin CLI: {e}")))?
                .ok_or_else(|| LlmError::Transport("the Devin CLI quit before it answered".into()))?;
            // Anything that is not a message (a banner) is skipped.
            let Ok(v) = serde_json::from_str::<Value>(&line) else { continue };
            let method = v["method"].as_str().map(str::to_owned);
            return Ok(match (method, v["id"].clone()) {
                (Some(method), Value::Null) => Incoming::Notice { method, params: v["params"].clone() },
                (Some(method), id) => Incoming::Ask { id, method },
                (None, id) => {
                    let Some(id) = id.as_u64() else { continue };
                    let result = match v.get("error") {
                        Some(e) => Err((e["code"].as_i64().unwrap_or(0), e["message"].as_str().unwrap_or("error").to_owned())),
                        None => Ok(v["result"].clone()),
                    };
                    Incoming::Answer { id, result }
                }
            });
        }
    }

    /// Answer what the agent asks: there is nothing here it may do.
    async fn refuse(&mut self, id: Value, method: &str) -> Result<(), LlmError> {
        let reply = match method {
            "session/request_permission" => json!({ "jsonrpc": "2.0", "id": id, "result": { "outcome": { "outcome": "cancelled" } } }),
            _ => json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32601, "message": "sqwrt does not offer this" } }),
        };
        self.write(reply).await
    }

    /// Call and wait for the answer, passing over what comes meanwhile.
    async fn call(&mut self, method: &str, params: Value) -> Result<Value, LlmError> {
        let id = self.send(method, params).await?;
        loop {
            match self.next().await? {
                Incoming::Answer { id: got, result } if got == id => return result.map_err(|(code, message)| failure(code, &message)),
                Incoming::Ask { id, method } => self.refuse(id, &method).await?,
                _ => {}
            }
        }
    }
}

/// What a refusal of the agent means.
fn failure(code: i64, message: &str) -> LlmError {
    let lower = message.to_lowercase();
    if lower.contains("auth") || lower.contains("log in") || lower.contains("logged in") || lower.contains("sign in") {
        return LlmError::Api { status: 401, body: format!("Devin: {message}") };
    }
    if code == -32021 {
        return LlmError::Api {
            status: 502,
            body: format!(
                "Devin: {message} Models of the SWE family call tools natively, which the Devin CLI drops here; pick \
                 another model"
            ),
        };
    }
    LlmError::Api { status: 500, body: format!("Devin ({code}): {message}") }
}

/// The models the account may use, as the agent lists them for a new session.
pub(crate) async fn models(key: &str) -> Result<Vec<ModelInfo>, LlmError> {
    let mut agent = Agent::start(key, None).await?;
    let session = agent.call("session/new", json!({ "cwd": home(), "mcpServers": [] })).await?;
    let options = session["configOptions"].as_array().into_iter().flatten().find(|o| o["id"] == "model");
    let models: Vec<ModelInfo> = options
        .and_then(|o| o["options"].as_array())
        .into_iter()
        .flatten()
        .filter_map(|m| {
            let id = m["value"].as_str()?.to_owned();
            Some(ModelInfo {
                name: m["name"].as_str().filter(|n| *n != id).map(str::to_owned),
                vision: m["_meta"]["cognition.ai/supportsImages"].as_bool(),
                // The effort is part of the id: `claude-opus-5-5-medium`.
                efforts: Some(Vec::new()),
                id,
                ..Default::default()
            })
        })
        .collect();
    if models.is_empty() {
        return Err(LlmError::Decode("the Devin CLI listed no models".into()));
    }
    Ok(models)
}

/// Answer `req` through the Devin CLI signed in with `key`.
pub(crate) fn stream(key: String, req: Request) -> BoxStream<'static, Result<StreamEvent, LlmError>> {
    Box::pin(try_stream! {
        let mut agent = Agent::start(&key, Some(&req.model)).await?;
        let session = agent.call("session/new", json!({ "cwd": home(), "mcpServers": [] })).await?;
        let session = session["sessionId"].as_str().ok_or_else(|| LlmError::Decode("Devin started no session".into()))?.to_owned();
        let prompt_id = agent.send("session/prompt", json!({ "sessionId": session, "prompt": prompt(&req) })).await?;

        let mut envelopes = Envelopes::default();
        let mut thought = String::new();
        let result = loop {
            match agent.next().await? {
                Incoming::Answer { id, result } if id == prompt_id => break result.map_err(|(code, message)| failure(code, &message))?,
                Incoming::Answer { .. } => {}
                Incoming::Ask { id, method } => agent.refuse(id, &method).await?,
                Incoming::Notice { method, params } if method == "session/update" => {
                    let update = &params["update"];
                    let text = chunk_text(&update["content"]);
                    match update["sessionUpdate"].as_str() {
                        Some("agent_message_chunk") => {
                            if let Some(shown) = envelopes.push(&text) {
                                yield StreamEvent::TextDelta(shown);
                            }
                        }
                        Some("agent_thought_chunk") if !text.is_empty() => {
                            thought.push_str(&text);
                            yield StreamEvent::ReasoningDelta(text);
                        }
                        _ => {}
                    }
                }
                Incoming::Notice { .. } => {}
            }
        };
        if !thought.is_empty() {
            yield StreamEvent::Reasoning(Reasoning {
                format: ReasoningFormat::ChatCompletions,
                model: req.model.clone(),
                text: thought,
                data: None,
                id: None,
                issuer: None,
            });
        }
        let mut called = false;
        for ev in envelopes.finish() {
            called |= matches!(ev, StreamEvent::ToolUse { .. });
            yield ev;
        }
        let usage = &result["usage"];
        let n = |k: &str| usage[k].as_u64().unwrap_or(0);
        yield StreamEvent::Usage(Tokens {
            input: n("inputTokens"),
            output: n("outputTokens"),
            cache_read: n("cachedReadTokens"),
            cache_write: n("cachedWriteTokens"),
        });
        let stop = match result["stopReason"].as_str() {
            _ if called => StopReason::ToolUse,
            Some("end_turn") | None => StopReason::EndTurn,
            Some("max_tokens") => StopReason::MaxTokens,
            Some(other) => StopReason::Other(other.to_owned()),
        };
        yield StreamEvent::Done { stop };
    })
}

fn chunk_text(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(items) => items.iter().map(chunk_text).collect(),
        v => v["text"].as_str().unwrap_or_default().to_owned(),
    }
}

/// The conversation as the one prompt the agent takes, with the pictures of
/// the last message after it.
pub(crate) fn prompt(req: &Request) -> Vec<Value> {
    let mut text = String::from(
        "[sqwrt model bridge]\n\
         The trace below belongs to another coding agent, sqwrt, and you are the model behind it. sqwrt shows you its \
         instructions, the tools it can run, and the conversation so far. Write sqwrt's next assistant message, and \
         nothing else.\n\
         To use a tool, the message is one or more envelopes, each exactly \
         <tool>{\"name\": \"<tool name>\", \"arguments\": {...}}</tool>, and no other text. sqwrt runs them and \
         continues the trace with their results. You have no tools of your own; never claim to have run one.\n\
         When no tool is needed, the message is the answer itself, as plain text. Never wrap it in Markdown fences or \
         a <summary> element, and never summarize the trace.\n",
    );
    if !req.tools.is_empty() {
        text.push_str("\n[Tools]\n");
        for t in &req.tools {
            text.push_str(&format!("{}: {}\nArguments schema: {}\n\n", t.name, t.description.trim(), t.input_schema));
        }
    }
    if let Some(system) = &req.system {
        text.push_str(&format!("\n[Instructions]\n{}\n", system.trim()));
    }
    text.push_str("\n[Conversation]\n");
    let mut names = std::collections::HashMap::new();
    let mut images = Vec::new();
    let last = req.messages.len().saturating_sub(1);
    for (i, m) in req.messages.iter().enumerate() {
        text.push_str(match m.role {
            Role::User => "[User]\n",
            Role::Assistant => "[Assistant]\n",
        });
        for b in &m.content {
            match b {
                ContentBlock::Text { text: t } => text.push_str(&format!("{}\n", t.trim_end())),
                ContentBlock::ToolUse { id, name, input } => {
                    names.insert(id.clone(), name.clone());
                    text.push_str(&format!("{OPEN}{}{CLOSE}\n", json!({ "name": name, "arguments": input })));
                }
                ContentBlock::ToolResult { tool_use_id, content, is_error } => {
                    let name = names.get(tool_use_id).map_or("the tool", String::as_str);
                    let what = if *is_error { "Error from" } else { "Result of" };
                    text.push_str(&format!("[{what} {name}]\n{}\n", content.trim_end()));
                }
                ContentBlock::Image(img) if i == last => {
                    text.push_str("[picture, attached below]\n");
                    images.push(json!({ "type": "image", "mimeType": img.media_type, "data": img.data }));
                }
                ContentBlock::Image(_) => text.push_str("[picture, no longer attached]\n"),
                ContentBlock::Reasoning(_) => {}
            }
        }
        text.push('\n');
    }
    let mut blocks = vec![json!({ "type": "text", "text": text })];
    blocks.extend(images);
    blocks
}

/// The answer as it streams: text is shown as it comes, tool envelopes are
/// held back and parsed at the end, and a `<summary>` around everything,
/// which the summarizer is drawn to, is taken off.
#[derive(Default)]
struct Envelopes {
    held: String,
    in_tool: bool,
    started: bool,
    in_summary: bool,
}

impl Envelopes {
    /// What can be shown now.
    fn push(&mut self, delta: &str) -> Option<String> {
        self.held.push_str(delta);
        if self.in_tool {
            return None;
        }
        if !self.started {
            let lead = self.held.trim_start();
            if lead.len() < SUMMARY_OPEN.len() && SUMMARY_OPEN.starts_with(lead) {
                return None;
            }
            self.started = true;
            if let Some(rest) = lead.strip_prefix(SUMMARY_OPEN) {
                self.in_summary = true;
                self.held = rest.trim_start().to_owned();
            }
        }
        if let Some(at) = self.held.find(OPEN) {
            let before: String = self.held.drain(..at).collect();
            self.in_tool = true;
            return (!before.is_empty()).then_some(before);
        }
        // Keep back what may be the start of a tag.
        let tags: &[&str] = if self.in_summary { &[OPEN, SUMMARY_CLOSE] } else { &[OPEN] };
        let keep = (1..=self.held.len().min(10))
            .rev()
            .find(|&n| self.held.is_char_boundary(self.held.len() - n) && tags.iter().any(|t| t.starts_with(&self.held[self.held.len() - n..])))
            .unwrap_or(0);
        let shown: String = self.held.drain(..self.held.len() - keep).collect();
        (!shown.is_empty()).then_some(shown)
    }

    /// What is left: the tool calls, and text around them.
    fn finish(mut self) -> Vec<StreamEvent> {
        if self.in_summary {
            let trimmed = self.held.trim_end();
            if let Some(rest) = trimmed.strip_suffix(SUMMARY_CLOSE) {
                self.held = rest.to_owned();
            }
        }
        let mut out = Vec::new();
        let mut rest = self.held.as_str();
        let mut text = String::new();
        while let Some(at) = rest.find(OPEN) {
            text.push_str(&rest[..at]);
            let after = &rest[at + OPEN.len()..];
            let Some(end) = after.find(CLOSE) else {
                text.push_str(&rest[at..]);
                rest = "";
                break;
            };
            match serde_json::from_str::<Value>(after[..end].trim()) {
                Ok(call) if call["name"].is_string() => {
                    if !text.trim().is_empty() {
                        out.push(StreamEvent::TextDelta(std::mem::take(&mut text)));
                    }
                    text.clear();
                    let input = match &call["arguments"] {
                        Value::Null => json!({}),
                        Value::String(s) => serde_json::from_str(s).unwrap_or_else(|_| Value::String(s.clone())),
                        v => v.clone(),
                    };
                    let id = format!("devin_{}", uuid::Uuid::new_v4().simple());
                    out.push(StreamEvent::ToolUse { id, name: call["name"].as_str().unwrap_or_default().to_owned(), input });
                }
                // Not a call after all: it is shown as written.
                _ => text.push_str(&rest[at..at + OPEN.len() + end + CLOSE.len()]),
            }
            rest = &after[end + CLOSE.len()..];
        }
        text.push_str(rest);
        let called = out.iter().any(|e| matches!(e, StreamEvent::ToolUse { .. }));
        if !(text.trim().is_empty() && (called || text.is_empty())) {
            out.push(StreamEvent::TextDelta(text));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqwrt_llm::{Message, ToolSpec};

    fn shown(chunks: &[&str]) -> (String, Vec<StreamEvent>) {
        let mut e = Envelopes::default();
        let mut text = String::new();
        for c in chunks {
            if let Some(s) = e.push(c) {
                text.push_str(&s);
            }
        }
        (text, e.finish())
    }

    #[test]
    fn tool_envelopes_are_held_back_and_become_calls() {
        let (text, rest) = shown(&["Let me look.\n<to", "ol>{\"name\":\"bash\",\"arguments\":{\"command\":\"ls\"}}</tool>"]);
        assert_eq!(text, "Let me look.\n");
        assert!(matches!(&rest[..], [StreamEvent::ToolUse { name, input, .. }] if name == "bash" && input["command"] == "ls"));

        let (text, rest) = shown(&["a <tag> and ", "< not a tool"]);
        assert_eq!(text, "a <tag> and < not a tool");
        assert!(rest.is_empty());

        // Broken JSON is shown, not called.
        let (_, rest) = shown(&["<tool>{oops}</tool>"]);
        assert_eq!(rest, [StreamEvent::TextDelta("<tool>{oops}</tool>".into())]);

        // Two calls in a row.
        let (_, rest) = shown(&["<tool>{\"name\":\"a\"}</tool>\n<tool>{\"name\":\"b\",\"arguments\":\"{\\\"x\\\":1}\"}</tool>"]);
        assert!(matches!(&rest[..], [StreamEvent::ToolUse { name: a, .. }, StreamEvent::ToolUse { name: b, input, .. }] if a == "a" && b == "b" && input["x"] == 1));
    }

    #[test]
    fn a_summary_around_the_answer_comes_off() {
        let (text, rest) = shown(&["<sum", "mary>\nThe build ", "is fixed.</summ", "ary>"]);
        let all = text + &rest.iter().map(|e| if let StreamEvent::TextDelta(t) = e { t.clone() } else { String::new() }).collect::<String>();
        assert_eq!(all, "The build is fixed.");
        let (text, _) = shown(&["plain <summary> mention"]);
        assert_eq!(text, "plain <summary> mention");
    }

    #[test]
    fn the_prompt_carries_tools_instructions_and_the_whole_turn() {
        let req = Request {
            model: "m".into(),
            system: Some("be brief".into()),
            messages: vec![
                Message::user_text("list files"),
                Message { role: Role::Assistant, content: vec![ContentBlock::ToolUse { id: "c1".into(), name: "bash".into(), input: json!({ "command": "ls" }) }] },
                Message {
                    role: Role::User,
                    content: vec![ContentBlock::ToolResult { tool_use_id: "c1".into(), content: "a.rs".into(), is_error: false }],
                },
            ].into(),
            tools: vec![ToolSpec { name: "bash".into(), description: "run".into(), input_schema: json!({ "type": "object" }) }],
            max_tokens: 100,
            effort: None,
            cache_key: None,
            web_search: false,
        };
        let blocks = prompt(&req);
        let text = blocks[0]["text"].as_str().unwrap();
        for part in ["[Tools]\nbash: run", "[Instructions]\nbe brief", "[User]\nlist files", r#"<tool>{"arguments":{"command":"ls"},"name":"bash"}</tool>"#, "[Result of bash]\na.rs"] {
            assert!(text.contains(part), "{part} in:\n{text}");
        }
        assert_eq!(blocks.len(), 1);
    }

    #[test]
    fn refusals_say_what_to_do() {
        assert!(matches!(failure(-32000, "Authentication required"), LlmError::Api { status: 401, .. }));
        assert!(matches!(failure(-32021, "The model ended its turn without a response."), LlmError::Api { status: 502, body } if body.contains("another model")));
    }
}
