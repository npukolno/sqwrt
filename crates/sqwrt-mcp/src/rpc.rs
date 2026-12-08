//! JSON-RPC 2.0 over the two MCP transports: a child process speaking
//! newline-delimited JSON on stdin/stdout, and streamable HTTP, where each
//! message is a POST answered with JSON or an SSE stream.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use eventsource_stream::Eventsource;
use futures::StreamExt;
use serde_json::{Value, json};
use sqwrt_tools::Sandbox;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{mpsc, oneshot};

use crate::config::Transport;

/// Lines of a server's stderr kept to explain why it died.
const STDERR_LINES: usize = 20;

/// What a server tells us without being asked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Notice {
    ToolsChanged,
    /// The process exited or the stream broke; the text says why.
    Closed(String),
}

type Pending = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value>>>>>;

pub struct Connection {
    next_id: AtomicU64,
    inner: Inner,
}

enum Inner {
    Stdio(Process),
    Http(Http),
}

impl Connection {
    /// Start the process or prepare the HTTP client. Notices go to `notices`.
    pub fn open(
        transport: &Transport,
        cwd: &std::path::Path,
        sandbox: Option<&Sandbox>,
        notices: mpsc::UnboundedSender<Notice>,
    ) -> Result<Self> {
        let inner = match transport {
            Transport::Stdio { command, args, env } => {
                Inner::Stdio(Process::spawn(command, args, env, cwd, sandbox, notices)?)
            }
            Transport::Http { url, headers } => Inner::Http(Http::new(url, headers, notices)?),
        };
        Ok(Self { next_id: AtomicU64::new(1), inner })
    }

    pub async fn request(&self, method: &str, params: Value, timeout: Duration) -> Result<Value> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let msg = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        let fut = async {
            match &self.inner {
                Inner::Stdio(s) => s.request(id, msg).await,
                Inner::Http(h) => h.request(id, msg).await,
            }
        };
        match tokio::time::timeout(timeout, fut).await {
            Ok(r) => r.with_context(|| format!("{method} failed")),
            Err(_) => {
                self.forget(id);
                self.notify("notifications/cancelled", json!({ "requestId": id, "reason": "timed out" })).await.ok();
                bail!("{method} timed out after {}s", timeout.as_secs())
            }
        }
    }

    pub async fn notify(&self, method: &str, params: Value) -> Result<()> {
        let msg = json!({ "jsonrpc": "2.0", "method": method, "params": params });
        match &self.inner {
            Inner::Stdio(s) => s.send(&msg).await,
            Inner::Http(h) => h.post(&msg).await.map(drop),
        }
    }

    /// The last lines the server wrote to stderr (stdio servers only).
    pub fn stderr(&self) -> Vec<String> {
        match &self.inner {
            Inner::Stdio(s) => s.stderr.lock().unwrap().iter().cloned().collect(),
            Inner::Http(_) => Vec::new(),
        }
    }

    fn forget(&self, id: u64) {
        if let Inner::Stdio(s) = &self.inner {
            s.pending.lock().unwrap().remove(&id);
        }
    }

    /// Tell the HTTP server we are done with the session; stdio servers die
    /// with the child handle.
    pub async fn close(&self) {
        if let Inner::Http(h) = &self.inner {
            h.close().await;
        }
    }
}

/// A JSON-RPC response's result, or its error as an `Err`.
fn result_of(msg: &Value) -> Result<Value> {
    if let Some(err) = msg.get("error") {
        let text = err.get("message").and_then(Value::as_str).unwrap_or("unknown error");
        let code = err.get("code").and_then(Value::as_i64).unwrap_or(0);
        bail!("server error {code}: {text}");
    }
    Ok(msg.get("result").cloned().unwrap_or(Value::Null))
}

/// Our answer to a request the server sent us. We offer no client
/// capabilities, so only `ping` gets a real reply.
fn answer(msg: &Value) -> Option<Value> {
    let id = msg.get("id")?.clone();
    let method = msg.get("method")?.as_str()?;
    Some(if method == "ping" {
        json!({ "jsonrpc": "2.0", "id": id, "result": {} })
    } else {
        json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32601, "message": format!("sqwrt does not support {method}") } })
    })
}

fn notice_of(msg: &Value) -> Option<Notice> {
    (msg.get("id").is_none() && msg.get("method")? == "notifications/tools/list_changed").then_some(Notice::ToolsChanged)
}

// ── stdio ───────────────────────────────────────────────────────────────

struct Process {
    stdin: Arc<tokio::sync::Mutex<ChildStdin>>,
    pending: Pending,
    stderr: Arc<Mutex<VecDeque<String>>>,
    /// Held so the process is killed when the connection goes, with what
    /// it started: a wrapper like `npx` is not the server itself.
    _child: Child,
    _group: sqwrt_tools::Group,
}

impl Process {
    fn spawn(
        command: &str,
        args: &[String],
        env: &BTreeMap<String, String>,
        cwd: &std::path::Path,
        sandbox: Option<&Sandbox>,
        notices: mpsc::UnboundedSender<Notice>,
    ) -> Result<Self> {
        let mut cmd = match sandbox {
            Some(s) => {
                let argv: Vec<&str> = std::iter::once(command).chain(args.iter().map(String::as_str)).collect();
                s.command(&argv)
            }
            None => {
                // `npx` is `npx.cmd` on Windows, which Command does not look for.
                let mut cmd = Command::new(sqwrt_tools::platform::resolve(command));
                cmd.args(args);
                cmd
            }
        };
        cmd.envs(env).current_dir(cwd).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        // The environment is not logged: it is where servers get their keys.
        let confined = if sandbox.is_some() { ", sandboxed" } else { "" };
        log::info!("starting `{command} {}` in {}{confined}", args.join(" "), sqwrt_tools::platform::shown(cwd));
        let (mut child, group) = sqwrt_tools::Group::spawn(&mut cmd)
            .inspect_err(|e| log::warn!("`{command}` did not start: {e}"))
            .with_context(|| format!("starting `{command}`"))?;
        let stdin = Arc::new(tokio::sync::Mutex::new(child.stdin.take().context("no stdin")?));
        let stdout = child.stdout.take().context("no stdout")?;
        let stderr_pipe = child.stderr.take().context("no stderr")?;
        let pending: Pending = Arc::default();
        let stderr: Arc<Mutex<VecDeque<String>>> = Arc::default();

        let tail = stderr.clone();
        let name = command.to_owned();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stderr_pipe).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                log::debug!("`{name}` says: {line}");
                let mut tail = tail.lock().unwrap();
                if tail.len() == STDERR_LINES {
                    tail.pop_front();
                }
                tail.push_back(line);
            }
        });

        let (waiting, writer, tail, name) = (pending.clone(), stdin.clone(), stderr.clone(), command.to_owned());
        tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                // Servers may log non-JSON to stdout; skip it.
                let Ok(msg) = serde_json::from_str::<Value>(&line) else { continue };
                if let Some(reply) = answer(&msg) {
                    let mut w = writer.lock().await;
                    let _ = w.write_all(format!("{reply}\n").as_bytes()).await;
                    let _ = w.flush().await;
                } else if let Some(n) = notice_of(&msg) {
                    let _ = notices.send(n);
                } else if let Some(id) = msg.get("id").and_then(Value::as_u64)
                    && let Some(tx) = waiting.lock().unwrap().remove(&id)
                {
                    let _ = tx.send(result_of(&msg));
                }
            }
            // Give stderr a moment to deliver the last words.
            tokio::time::sleep(Duration::from_millis(50)).await;
            let last = tail.lock().unwrap().back().cloned();
            let why = last.map_or("the server exited".to_owned(), |l| format!("the server exited: {l}"));
            log::info!("`{name}`: {why}");
            for (_, tx) in waiting.lock().unwrap().drain() {
                let _ = tx.send(Err(anyhow!("{why}")));
            }
            let _ = notices.send(Notice::Closed(why));
        });

        Ok(Self { stdin, pending, stderr, _child: child, _group: group })
    }

    async fn send(&self, msg: &Value) -> Result<()> {
        let mut w = self.stdin.lock().await;
        w.write_all(format!("{msg}\n").as_bytes()).await.context("writing to the server")?;
        w.flush().await.context("writing to the server")
    }

    async fn request(&self, id: u64, msg: Value) -> Result<Value> {
        let (tx, rx) = oneshot::channel();
        self.pending.lock().unwrap().insert(id, tx);
        if let Err(e) = self.send(&msg).await {
            self.pending.lock().unwrap().remove(&id);
            return Err(e);
        }
        rx.await.map_err(|_| anyhow!("the server went away"))?
    }
}

// ── streamable HTTP ─────────────────────────────────────────────────────

struct Http {
    client: reqwest::Client,
    url: String,
    headers: reqwest::header::HeaderMap,
    /// `Mcp-Session-Id` the server handed out at initialize, and the
    /// protocol version it agreed to.
    session: Mutex<(Option<String>, Option<String>)>,
    notices: mpsc::UnboundedSender<Notice>,
}

impl Http {
    fn new(url: &str, headers: &BTreeMap<String, String>, notices: mpsc::UnboundedSender<Notice>) -> Result<Self> {
        let mut map = reqwest::header::HeaderMap::new();
        for (k, v) in headers {
            map.insert(
                reqwest::header::HeaderName::from_bytes(k.as_bytes()).with_context(|| format!("header name `{k}`"))?,
                reqwest::header::HeaderValue::from_str(v).with_context(|| format!("value of header `{k}`"))?,
            );
        }
        Ok(Self {
            client: reqwest::Client::new(),
            url: url.to_owned(),
            headers: map,
            session: Mutex::default(),
            notices,
        })
    }

    fn builder(&self, method: reqwest::Method) -> reqwest::RequestBuilder {
        let mut req = self.client.request(method, &self.url).headers(self.headers.clone());
        let (id, version) = self.session.lock().unwrap().clone();
        if let Some(id) = id {
            req = req.header("Mcp-Session-Id", id);
        }
        if let Some(v) = version {
            req = req.header("MCP-Protocol-Version", v);
        }
        req
    }

    async fn post(&self, msg: &Value) -> Result<reqwest::Response> {
        let resp = self
            .builder(reqwest::Method::POST)
            .header("Accept", "application/json, text/event-stream")
            .json(msg)
            .send()
            .await
            .context("connecting")?;
        let status = resp.status();
        if status == reqwest::StatusCode::UNAUTHORIZED {
            bail!("401 unauthorized: the server wants a login; put a token in `headers` (OAuth is not supported yet)");
        }
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            bail!("HTTP {status}: {}", body.chars().take(300).collect::<String>().trim());
        }
        if let Some(id) = resp.headers().get("mcp-session-id").and_then(|v| v.to_str().ok()) {
            self.session.lock().unwrap().0 = Some(id.to_owned());
        }
        Ok(resp)
    }

    async fn request(&self, id: u64, msg: Value) -> Result<Value> {
        let resp = self.post(&msg).await?;
        let sse = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|t| t.starts_with("text/event-stream"));
        let result = if sse {
            let mut events = resp.bytes_stream().eventsource();
            loop {
                let ev = events.next().await.context("the stream ended without an answer")?.context("reading the stream")?;
                let Ok(msg) = serde_json::from_str::<Value>(&ev.data) else { continue };
                if let Some(found) = self.handle(msg, id).await {
                    break found;
                }
            }
        } else {
            let body: Value = resp.json().await.context("reading the answer")?;
            let mut found = None;
            for msg in if let Value::Array(batch) = body { batch } else { vec![body] } {
                if let Some(r) = self.handle(msg, id).await {
                    found = Some(r);
                }
            }
            found.context("the answer had no response to the request")?
        };
        if msg.get("method").and_then(Value::as_str) == Some("initialize")
            && let Ok(r) = &result
            && let Some(v) = r.get("protocolVersion").and_then(Value::as_str)
        {
            self.session.lock().unwrap().1 = Some(v.to_owned());
        }
        result
    }

    /// Deal with one message from a response; Some when it answers `id`.
    async fn handle(&self, msg: Value, id: u64) -> Option<Result<Value>> {
        if let Some(reply) = answer(&msg) {
            let _ = self.post(&reply).await;
            return None;
        }
        if let Some(n) = notice_of(&msg) {
            let _ = self.notices.send(n);
            return None;
        }
        (msg.get("id").and_then(Value::as_u64) == Some(id)).then(|| result_of(&msg))
    }

    async fn close(&self) {
        if self.session.lock().unwrap().0.is_some() {
            let _ = self.builder(reqwest::Method::DELETE).timeout(Duration::from_secs(2)).send().await;
        }
    }
}
