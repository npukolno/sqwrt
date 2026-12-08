//! sqwrt as an agent for editors that speak the Agent Client Protocol
//! (Zed and others): `sqwrt acp` reads JSON-RPC from stdin and writes it to
//! stdout, a message a line. Each ACP session is a sqwrt session in the
//! folder the editor names, with its providers and pools, tools, MCP
//! servers, hooks, sandbox and saved sessions.
//!
//! What the session does is told as `session/update`s: the answer and the
//! thinking as they stream, each tool call with its state, an edit as a
//! diff, the todo list as the plan. A call that needs a yes is asked with
//! `session/request_permission`. The permission modes are the session's
//! modes.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use anyhow::Result;
use base64::Engine;
use serde_json::{Value, json};
use sqwrt_core::SessionHandle;
use sqwrt_llm::{ContentBlock, Image, Role};
use sqwrt_protocol::{ApprovalDecision, EventKind, Mode, Op, SessionId};
use sqwrt_providers::Store;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};

use crate::agent::{self, Shared, StoreResolver};
use crate::front::{self, Family, Whose};
use crate::i18n::t;

const PROTOCOL: u64 = 1;
/// What a tool's result is cut to in an update; the model has it whole.
const OUTPUT_MAX: usize = 20_000;

/// One session the editor opened.
struct Live {
    handle: SessionHandle,
    /// The folder it works in, which the paths of its calls are relative to.
    cwd: PathBuf,
    /// The `session/prompt` waiting for its turn to end.
    prompt: Option<Value>,
    cancelled: bool,
    /// Tool calls already told of.
    told: HashSet<String>,
}

#[derive(Default)]
struct State {
    sessions: HashMap<String, Live>,
    /// Our `session/request_permission`s, by id: the session, the call and
    /// the rules "always" would save.
    asking: HashMap<i64, (String, String, Vec<String>)>,
    next: i64,
    /// The folders' MCP servers, hooks, sandbox and language servers.
    folders: HashMap<PathBuf, Shared>,
}

/// Serve on stdin and stdout until the editor closes them.
pub async fn run(store: Store, model: Option<String>, yolo: bool) -> Result<()> {
    serve(store, model, yolo, tokio::io::BufReader::new(tokio::io::stdin()), tokio::io::stdout()).await
}

pub async fn serve<R, W>(store: Store, model: Option<String>, yolo: bool, input: R, mut output: W) -> Result<()>
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let (out, mut lines) = unbounded_channel::<Value>();
    let writer = tokio::spawn(async move {
        while let Some(v) = lines.recv().await {
            let line = format!("{v}\n");
            if output.write_all(line.as_bytes()).await.is_err() || output.flush().await.is_err() {
                break;
            }
        }
    });
    let state = Arc::new(Mutex::new(State::default()));
    let server = Server { store, model, yolo, out, state };
    let mut input = input.lines();
    while let Some(line) = input.next_line().await? {
        let Ok(msg) = serde_json::from_str::<Value>(&line) else { continue };
        server.handle(msg).await;
    }
    drop(server);
    let _ = writer.await;
    Ok(())
}

struct Server {
    store: Store,
    model: Option<String>,
    yolo: bool,
    out: UnboundedSender<Value>,
    state: Arc<Mutex<State>>,
}

/// The state, also after a panic while it was held: what it holds is
/// whole between changes, and one failed update must not end every session.
fn lock(state: &Mutex<State>) -> MutexGuard<'_, State> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

fn reply(id: &Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

fn failure(id: &Value, message: impl Into<String>) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32603, "message": message.into() } })
}

fn update(session: &str, update: Value) -> Value {
    json!({ "jsonrpc": "2.0", "method": "session/update", "params": { "sessionId": session, "update": update } })
}

fn text(t: &str) -> Value {
    json!({ "type": "text", "text": t })
}

/// sqwrt's permission modes as the session's modes; bypass only after `--yolo`.
fn modes(yolo: bool, current: Mode) -> Value {
    let mut available = vec![
        json!({ "id": "default", "name": t!("Ask"), "description": t!("Reading is free; writing and running commands ask") }),
        json!({ "id": "auto", "name": t!("Auto"), "description": t!("Runs what looks safe, asks before anything risky") }),
        json!({ "id": "plan", "name": t!("Plan"), "description": t!("Read-only: investigates and proposes, changes nothing") }),
    ];
    if yolo {
        available.push(json!({ "id": "bypass", "name": t!("Bypass"), "description": t!("Everything runs without asking") }));
    }
    json!({ "currentModeId": mode_id(current), "availableModes": available })
}

fn mode_id(mode: Mode) -> &'static str {
    match mode {
        Mode::Default => "default",
        Mode::Auto => "auto",
        Mode::Plan => "plan",
        Mode::Bypass => "bypass",
    }
}

/// How an editor shows a call of `tool`.
fn kind(tool: &str) -> &'static str {
    match tool {
        "read_file" | "bash_output" | "screenshot" => "read",
        "edit_file" | "write_file" => "edit",
        "bash" | "kill_shell" | "script" | "desktop" => "execute",
        "grep" | "glob" => "search",
        "web_fetch" | "web_search" => "fetch",
        "todo_write" | "task" => "think",
        _ => "other",
    }
}

impl Server {
    fn send(&self, v: Value) {
        let _ = self.out.send(v);
    }

    async fn handle(&self, msg: Value) {
        let id = msg.get("id").cloned();
        let method = msg["method"].as_str().map(str::to_owned);
        let params = msg.get("params").cloned().unwrap_or(Value::Null);
        match (id, method) {
            // An answer to a permission we asked for.
            (Some(id), None) => self.answered(&id, &msg),
            (Some(id), Some(method)) => {
                let result = match method.as_str() {
                    "initialize" => Ok(json!({
                        "protocolVersion": PROTOCOL,
                        "agentCapabilities": {
                            "loadSession": true,
                            "promptCapabilities": { "image": true, "embeddedContext": true },
                        },
                        "agentInfo": { "name": "sqwrt", "version": env!("CARGO_PKG_VERSION") },
                        "authMethods": [],
                    })),
                    "authenticate" => Ok(json!({})),
                    "session/new" => self.open(&params, None),
                    "session/load" => self.open(&params, params["sessionId"].as_str().map(str::to_owned)),
                    "session/set_mode" => self.set_mode(&params),
                    // Answered when the turn ends.
                    "session/prompt" => return self.prompt(id, &params),
                    other => Err(t!("sqwrt does not do `{}`", other)),
                };
                self.send(match result {
                    Ok(r) => reply(&id, r),
                    Err(e) => failure(&id, e),
                });
            }
            (None, Some(method)) if method == "session/cancel" => {
                let mut state = lock(&self.state);
                if let Some(live) = params["sessionId"].as_str().and_then(|s| state.sessions.get_mut(s)) {
                    live.cancelled = true;
                    let _ = live.handle.ops.send(Op::Interrupt);
                }
            }
            _ => {}
        }
    }

    /// A new session in the folder `params.cwd`, or the saved one `resume` there.
    fn open(&self, params: &Value, resume: Option<String>) -> Result<Value, String> {
        let cwd = PathBuf::from(params["cwd"].as_str().ok_or(t!("`cwd` is missing"))?);
        let config = self.store.load_config().map_err(|e| e.to_string())?;
        let model = self.model.clone().or(config.default_model).ok_or(t!("no model: set one with `sqwrt use provider/model`"))?;
        let shared = {
            let mut state = lock(&self.state);
            state.folders.entry(cwd.clone()).or_insert_with(|| Shared::new(&self.store, &cwd)).clone()
        };
        let mut built = agent::build(Arc::new(StoreResolver::new(self.store.clone())), &shared, &model, cwd.clone()).map_err(|e| format!("{e:#}"))?;
        if self.yolo {
            built.mode = Mode::Bypass;
        }
        let mode = built.mode;
        let (tx, events) = unbounded_channel();
        let handle = match &resume {
            Some(id) => {
                let id = SessionId(id.parse().map_err(|_| t!("`{}` is not a session id", id))?);
                let history = agent::sessions(&self.store, &cwd).load(id).map_err(|e| format!("{e:#}"))?;
                // What was said goes back to the editor before the session goes on.
                for m in &history {
                    let said = match m.role {
                        Role::User => crate::sessions::prompt(m).map(|t| ("user_message_chunk", t.to_owned())),
                        Role::Assistant => {
                            let t: String = m.content.iter().filter_map(|b| if let ContentBlock::Text { text } = b { Some(text.as_str()) } else { None }).collect();
                            (!t.is_empty()).then_some(("agent_message_chunk", t))
                        }
                    };
                    if let Some((kind, t)) = said {
                        self.send(update(&id.to_string(), json!({ "sessionUpdate": kind, "content": text(&t) })));
                    }
                }
                built.resume(tx, id, history)
            }
            None => built.spawn(tx, None),
        };
        let session = handle.id.to_string();
        let live = Live { handle, cwd, prompt: None, cancelled: false, told: HashSet::new() };
        lock(&self.state).sessions.insert(session.clone(), live);
        tokio::spawn(Pump { session: session.clone(), out: self.out.clone(), state: self.state.clone() }.run(events));
        let mut result = json!({ "modes": modes(self.yolo, mode) });
        if resume.is_none() {
            result["sessionId"] = session.into();
        }
        Ok(result)
    }

    fn set_mode(&self, params: &Value) -> Result<Value, String> {
        let mode = match params["modeId"].as_str() {
            Some("default") => Mode::Default,
            Some("auto") => Mode::Auto,
            Some("plan") => Mode::Plan,
            Some("bypass") if self.yolo => Mode::Bypass,
            other => return Err(t!("no mode {}", format!("{other:?}"))),
        };
        let state = lock(&self.state);
        let live = params["sessionId"].as_str().and_then(|s| state.sessions.get(s)).ok_or(t!("no such session"))?;
        live.handle.ops.send(Op::SetMode { mode }).map_err(|_| t!("the session has ended"))?;
        Ok(json!({}))
    }

    fn prompt(&self, id: Value, params: &Value) {
        let mut said = String::new();
        let mut images = Vec::new();
        for block in params["prompt"].as_array().into_iter().flatten() {
            match block["type"].as_str() {
                Some("text") => said.push_str(block["text"].as_str().unwrap_or_default()),
                Some("image") => {
                    let bytes = block["data"].as_str().and_then(|d| base64::engine::general_purpose::STANDARD.decode(d).ok());
                    if let Some(image) = bytes.and_then(|b| Image::from_bytes(&b).ok()) {
                        images.push(image);
                    }
                }
                // A file the editor put in the prompt, with what it holds.
                Some("resource") => {
                    let r = &block["resource"];
                    let uri = r["uri"].as_str().unwrap_or_default();
                    if let Some(t) = r["text"].as_str() {
                        said.push_str(&format!("\n\n<file path=\"{}\">\n{t}\n</file>\n", uri.trim_start_matches("file://")));
                    }
                }
                Some("resource_link") => {
                    let uri = block["uri"].as_str().unwrap_or_default();
                    said.push_str(&format!(" @{}", uri.trim_start_matches("file://")));
                }
                _ => {}
            }
        }
        let mut state = lock(&self.state);
        let Some(live) = params["sessionId"].as_str().and_then(|s| state.sessions.get_mut(s)) else {
            return self.send(failure(&id, t!("no such session")));
        };
        if live.prompt.is_some() {
            return self.send(failure(&id, t!("a prompt is already being answered")));
        }
        if live.handle.ops.send(Op::UserInput { text: said, images }).is_err() {
            return self.send(failure(&id, t!("the session has ended")));
        }
        live.prompt = Some(id);
        live.cancelled = false;
    }

    /// The editor answered a permission request.
    fn answered(&self, id: &Value, msg: &Value) {
        let mut state = lock(&self.state);
        let Some((session, call_id, suggested)) = id.as_i64().and_then(|id| state.asking.remove(&id)) else { return };
        let outcome = &msg["result"]["outcome"];
        // Anything not understood is a no.
        let decision = match (outcome["outcome"].as_str(), outcome["optionId"].as_str()) {
            (Some("selected"), Some("allow")) => ApprovalDecision::Approve,
            (Some("selected"), Some("allow-always")) => {
                // Kept for the project, and read again by every folder's
                // sessions: two folders can be one repository.
                let saved = state.sessions.get(&session).and_then(|l| state.folders.get(&l.cwd)).map(|s| s.rules.allow(&suggested));
                if let Some(Err(e)) = saved {
                    self.send(update(&session, json!({ "sessionUpdate": "agent_message_chunk", "content": text(&t!("could not save the rules: {}", format!("{e:#}"))) })));
                }
                for shared in state.folders.values() {
                    let _ = shared.reload_rules();
                }
                ApprovalDecision::Always { rules: suggested, save: true }
            }
            _ => ApprovalDecision::Deny,
        };
        if let Some(live) = state.sessions.get(&session) {
            let _ = live.handle.ops.send(Op::Approval { call_id, decision });
        }
    }
}

/// What the editor offers for a call that asks: "always" when a rule
/// could cover the call, and never for a question no rule lifts.
fn options(suggested: &[String], forced: bool) -> Vec<Value> {
    let always = (!suggested.is_empty() && !forced)
        .then(|| json!({ "optionId": "allow-always", "name": t!("Always allow {}", suggested.join(", ")), "kind": "allow_always" }));
    std::iter::once(json!({ "optionId": "allow", "name": t!("Allow once"), "kind": "allow_once" }))
        .chain(always)
        .chain([json!({ "optionId": "deny", "name": t!("Deny"), "kind": "reject_once" })])
        .collect()
}

/// What tells the editor of one session's events.
struct Pump {
    session: String,
    out: UnboundedSender<Value>,
    state: Arc<Mutex<State>>,
}

impl Pump {
    fn send(&self, v: Value) {
        let _ = self.out.send(v);
    }

    /// Tell the editor what the session does, until it ends.
    async fn run(self, mut events: tokio::sync::mpsc::UnboundedReceiver<sqwrt_protocol::Event>) {
        let session = &self.session;
        let main: Option<SessionId> = lock(&self.state).sessions.get(session).map(|l| l.handle.id);
        let mut family = Family::default();
        while let Some(ev) = events.recv().await {
            // A subagent's calls show among the session's; its words are its report.
            let child = family.whose(main, &ev) != Whose::Main;
            match ev.kind {
                EventKind::TextDelta { text: t } if !child => self.send(update(session, json!({ "sessionUpdate": "agent_message_chunk", "content": text(&t) }))),
                EventKind::Thinking { text: t } if !child => self.send(update(session, json!({ "sessionUpdate": "agent_thought_chunk", "content": text(&t) }))),
                EventKind::ApprovalRequest { call_id, tool, input, reason, suggested, forced } => {
                    let call = self.announce(&call_id, &tool, &input, "pending", child);
                    let options = options(&suggested, forced);
                    let mut st = lock(&self.state);
                    st.next += 1;
                    let id = st.next;
                    st.asking.insert(id, (session.clone(), call_id.clone(), suggested));
                    drop(st);
                    let mut tool_call = json!({ "toolCallId": call_id });
                    if let Some(r) = reason {
                        tool_call["title"] = format!("{} — {}", call["title"].as_str().unwrap_or(&tool), crate::run::said(&r)).into();
                    }
                    self.send(json!({
                        "jsonrpc": "2.0", "id": id, "method": "session/request_permission",
                        "params": {
                            "sessionId": session,
                            "toolCall": tool_call,
                            "options": options,
                        },
                    }));
                }
                EventKind::ToolCallBegin { call_id, tool, input } => {
                    let known = lock(&self.state).sessions.get(session).is_some_and(|l| l.told.contains(&call_id));
                    if known {
                        self.send(update(session, json!({ "sessionUpdate": "tool_call_update", "toolCallId": call_id, "status": "in_progress" })));
                    } else {
                        self.announce(&call_id, &tool, &input, "in_progress", child);
                    }
                    // The todo list is the session's plan.
                    if let Some(todos) = sqwrt_tools::builtin::todos(&input).filter(|_| !child) {
                        let entries: Vec<Value> = todos
                            .iter()
                            .map(|t| {
                                let status = match t.status {
                                    sqwrt_tools::builtin::TodoStatus::Pending => "pending",
                                    sqwrt_tools::builtin::TodoStatus::InProgress => "in_progress",
                                    sqwrt_tools::builtin::TodoStatus::Completed => "completed",
                                };
                                json!({ "content": t.content, "priority": "medium", "status": status })
                            })
                            .collect();
                        self.send(update(session, json!({ "sessionUpdate": "plan", "entries": entries })));
                    }
                }
                EventKind::ToolCallEnd { call_id, output, is_error } => {
                    let shown: String = output.chars().take(OUTPUT_MAX).collect();
                    let status = if is_error { "failed" } else { "completed" };
                    let content = json!([{ "type": "content", "content": text(&shown) }]);
                    self.send(update(session, json!({ "sessionUpdate": "tool_call_update", "toolCallId": call_id, "status": status, "content": content })));
                }
                EventKind::ModeChanged { mode } if !child => self.send(update(session, json!({ "sessionUpdate": "current_mode_update", "currentModeId": mode_id(mode) }))),
                EventKind::Error { message } if !child => {
                    self.send(update(session, json!({ "sessionUpdate": "agent_message_chunk", "content": text(&format!("\n{}", t!("[error: {}]", crate::run::said(&message)))) })))
                }
                EventKind::TurnComplete | EventKind::TurnAborted { .. } if !child => {
                    let mut st = lock(&self.state);
                    let Some(live) = st.sessions.get_mut(session) else { continue };
                    let Some(id) = live.prompt.take() else { continue };
                    let answer = match ev.kind {
                        EventKind::TurnComplete => reply(&id, json!({ "stopReason": "end_turn" })),
                        _ if live.cancelled => reply(&id, json!({ "stopReason": "cancelled" })),
                        EventKind::TurnAborted { reason } => failure(&id, reason),
                        _ => unreachable!("matched above"),
                    };
                    live.told.clear();
                    self.send(answer);
                }
                _ => {}
            }
        }
        lock(&self.state).sessions.remove(session);
    }

    /// Tell the editor of a tool call; what it was told, for a title to reuse.
    fn announce(&self, call_id: &str, tool: &str, input: &Value, status: &str, child: bool) -> Value {
        let session = &self.session;
        let title = front::title(tool, input);
        let title = if child { format!("↳ {title}") } else { title };
        let mut call = json!({
            "sessionUpdate": "tool_call",
            "toolCallId": call_id,
            "title": title,
            "name": tool,
            "kind": kind(tool),
            "status": status,
            "rawInput": input,
        });
        let cwd = lock(&self.state).sessions.get(session).map(|l| l.cwd.clone()).unwrap_or_default();
        if let Some(path) = input["path"].as_str().map(|p| cwd.join(p).display().to_string()) {
            call["locations"] = json!([{ "path": path }]);
            // An edit is shown as what it replaces and with what.
            match tool {
                "edit_file" => call["content"] = json!([{ "type": "diff", "path": path, "oldText": input["old_string"], "newText": input["new_string"] }]),
                "write_file" => call["content"] = json!([{ "type": "diff", "path": path, "oldText": null, "newText": input["content"] }]),
                _ => {}
            }
        }
        if let Some(live) = lock(&self.state).sessions.get_mut(session) {
            live.told.insert(call_id.to_owned());
        }
        self.send(update(session, call.clone()));
        call
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use sqwrt_providers::{Config, Credentials, ModelInfo, Protocol, ProviderConfig, Secret, Strategy};
    use tokio::io::{AsyncReadExt, BufReader, DuplexStream, Lines};
    use tokio::net::TcpListener;

    use super::*;

    fn sse(chunks: &[Value]) -> String {
        chunks.iter().map(|c| format!("data: {c}\n\n")).collect::<String>() + "data: [DONE]\n\n"
    }

    /// A model that greets, runs `echo hi` when asked to run something, and
    /// is done once it has the command's output.
    async fn model() -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}/v1", listener.local_addr().unwrap());
        tokio::spawn(async move {
            loop {
                let (mut sock, _) = listener.accept().await.unwrap();
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut chunk = [0u8; 16384];
                    let body = loop {
                        let n = sock.read(&mut chunk).await.unwrap();
                        buf.extend_from_slice(&chunk[..n]);
                        let text = String::from_utf8_lossy(&buf).into_owned();
                        if let Some((head, body)) = text.split_once("\r\n\r\n") {
                            let len = head.lines().find_map(|l| l.to_lowercase().strip_prefix("content-length: ").map(|v| v.trim().parse::<usize>().unwrap())).unwrap_or(0);
                            if body.len() >= len || n == 0 {
                                break body.to_owned();
                            }
                        }
                    };
                    let say = |t: &str| json!({ "choices": [{ "index": 0, "delta": { "content": t }, "finish_reason": "stop" }] });
                    let reply = if body.contains("Name the conversation") {
                        sse(&[say("A greeting")])
                    } else if body.contains("\"role\":\"tool\"") {
                        sse(&[say("all done")])
                    } else if body.contains("run it") {
                        let call = json!({ "index": 0, "id": "c1", "type": "function", "function": { "name": "bash", "arguments": "{\"command\":\"echo hi\"}" } });
                        sse(&[json!({ "choices": [{ "index": 0, "delta": { "tool_calls": [call] }, "finish_reason": "tool_calls" }] })])
                    } else {
                        sse(&[say("hello there")])
                    };
                    let head = format!("HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n", reply.len());
                    let _ = tokio::io::AsyncWriteExt::write_all(&mut sock, format!("{head}{reply}").as_bytes()).await;
                });
            }
        });
        base
    }

    struct Editor {
        to: DuplexStream,
        from: Lines<BufReader<DuplexStream>>,
        /// Everything heard, in order.
        heard: Vec<Value>,
    }

    impl Editor {
        async fn send(&mut self, v: Value) {
            self.to.write_all(format!("{v}\n").as_bytes()).await.unwrap();
        }

        async fn next(&mut self) -> Value {
            let line = tokio::time::timeout(Duration::from_secs(10), self.from.next_line()).await.expect("sqwrt said nothing").unwrap().unwrap();
            let v: Value = serde_json::from_str(&line).unwrap();
            self.heard.push(v.clone());
            v
        }

        /// What comes until the answer to request `id`, and the answer.
        async fn until(&mut self, id: i64) -> Value {
            loop {
                let v = self.next().await;
                if v["id"] == id && v.get("method").is_none() {
                    return v;
                }
            }
        }

        fn updates(&self, kind: &str) -> Vec<Value> {
            self.heard.iter().filter(|v| v["params"]["update"]["sessionUpdate"] == kind).map(|v| v["params"]["update"].clone()).collect()
        }
    }

    #[tokio::test]
    async fn an_editor_prompts_sees_the_answer_and_allows_a_command() {
        let dir = tempfile_dir("acp");
        let base = model().await;
        let store = Store::at(dir.join("home"));
        std::fs::create_dir_all(store.dir()).unwrap();
        // The test binary is no sandbox helper.
        std::fs::write(store.dir().join("settings.json"), r#"{ "sandbox": { "enabled": false } }"#).unwrap();
        let provider = ProviderConfig {
            id: "fake".into(),
            protocol: Protocol::OpenAi,
            base_url: base,
            strategy: Strategy::FillFirst,
            accounts: vec!["default".into()],
            models: vec![ModelInfo { id: "m".into(), ..Default::default() }],
        };
        store.save_config(&Config { providers: vec![provider], default_model: Some("fake/m".into()), ..Default::default() }).unwrap();
        let mut creds = Credentials::default();
        creds.set("fake", "default", Secret::ApiKey { key: "sk-test-0123456789abcd".into() });
        store.save_credentials(&creds).unwrap();

        let (editor_in, ours_in) = tokio::io::duplex(1 << 16);
        let (ours_out, editor_out) = tokio::io::duplex(1 << 16);
        tokio::spawn(serve(store, None, false, BufReader::new(ours_in), ours_out));
        let mut e = Editor { to: editor_in, from: BufReader::new(editor_out).lines(), heard: Vec::new() };

        e.send(json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": 1, "clientCapabilities": {} } })).await;
        let init = e.until(1).await;
        assert_eq!(init["result"]["protocolVersion"], 1);
        assert_eq!(init["result"]["agentCapabilities"]["promptCapabilities"]["image"], true);

        let project = dir.join("project");
        std::fs::create_dir_all(&project).unwrap();
        e.send(json!({ "jsonrpc": "2.0", "id": 2, "method": "session/new", "params": { "cwd": project, "mcpServers": [] } })).await;
        let opened = e.until(2).await;
        let session = opened["result"]["sessionId"].as_str().expect("a session id").to_owned();
        let modes: Vec<&str> = opened["result"]["modes"]["availableModes"].as_array().unwrap().iter().map(|m| m["id"].as_str().unwrap()).collect();
        assert_eq!(modes, ["default", "auto", "plan"], "bypass only after --yolo");

        e.send(json!({ "jsonrpc": "2.0", "id": 3, "method": "session/prompt", "params": { "sessionId": session, "prompt": [{ "type": "text", "text": "hi" }] } })).await;
        assert_eq!(e.until(3).await["result"]["stopReason"], "end_turn");
        let said: String = e.updates("agent_message_chunk").iter().map(|u| u["content"]["text"].as_str().unwrap().to_owned()).collect();
        assert_eq!(said, "hello there");

        // A command asks first; the editor allows it once.
        e.send(json!({ "jsonrpc": "2.0", "id": 4, "method": "session/prompt", "params": { "sessionId": session, "prompt": [{ "type": "text", "text": "run it" }] } })).await;
        let ask = loop {
            let v = e.next().await;
            if v["method"] == "session/request_permission" {
                break v;
            }
        };
        assert_eq!(ask["params"]["toolCall"]["toolCallId"], "c1");
        let kinds: Vec<&str> = ask["params"]["options"].as_array().unwrap().iter().map(|o| o["kind"].as_str().unwrap()).collect();
        assert_eq!(kinds, ["allow_once", "allow_always", "reject_once"]);
        let call = e.updates("tool_call").last().cloned().unwrap();
        assert_eq!((call["kind"].as_str(), call["status"].as_str(), call["title"].as_str()), (Some("execute"), Some("pending"), Some("bash echo hi")));
        e.send(json!({ "jsonrpc": "2.0", "id": ask["id"], "result": { "outcome": { "outcome": "selected", "optionId": "allow" } } })).await;
        assert_eq!(e.until(4).await["result"]["stopReason"], "end_turn");
        let done = e.updates("tool_call_update").into_iter().find(|u| u["status"] == "completed").expect("the command ran");
        assert!(done["content"][0]["content"]["text"].as_str().unwrap().contains("hi"), "{done}");
        assert!(e.updates("agent_message_chunk").iter().any(|u| u["content"]["text"] == "all done"));

        e.send(json!({ "jsonrpc": "2.0", "id": 5, "method": "session/set_mode", "params": { "sessionId": session, "modeId": "plan" } })).await;
        assert!(e.until(5).await.get("error").is_none());
        let changed = loop {
            let v = e.next().await;
            if v["params"]["update"]["sessionUpdate"] == "current_mode_update" {
                break v;
            }
        };
        assert_eq!(changed["params"]["update"]["currentModeId"], "plan");
        e.send(json!({ "jsonrpc": "2.0", "id": 6, "method": "session/set_mode", "params": { "sessionId": session, "modeId": "bypass" } })).await;
        assert!(e.until(6).await.get("error").is_some(), "not without --yolo");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn always_is_offered_only_where_a_rule_can_lift_the_question() {
        let kinds = |suggested: &[&str], forced| -> Vec<String> {
            let suggested: Vec<String> = suggested.iter().map(|s| s.to_string()).collect();
            options(&suggested, forced).iter().map(|o| o["kind"].as_str().unwrap().to_owned()).collect()
        };
        assert_eq!(kinds(&["bash(npm test *)"], false), ["allow_once", "allow_always", "reject_once"]);
        assert_eq!(kinds(&["bash(npm test *)"], true), ["allow_once", "reject_once"], "leaving the sandbox is asked every time");
        assert_eq!(kinds(&[], false), ["allow_once", "reject_once"], "nothing to save");
        assert_eq!(options(&["bash(ls *)".into()], false)[1]["name"], "Always allow bash(ls *)");
    }

    fn tempfile_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("sqwrt-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }
}
