//! MCP client: connects to the servers in `.mcp.json` and hands their tools
//! to the agent as `mcp__server__tool`. Servers connect in the background;
//! their tools show up as soon as each one is ready, and a server that fails
//! or exits just loses its tools.

pub mod config;
mod rpc;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use anyhow::{Context, Result};
use futures::future::BoxFuture;
use serde_json::{Value, json};
use sqwrt_tools::{Image, Risk, Sandbox, Tool, ToolContext, ToolOutput, ToolSource, truncate};
use tokio::sync::mpsc;

pub use config::{ServerConfig, Transport};
use rpc::{Connection, Notice};

/// The newest protocol revision we speak; servers may answer with an older one.
const PROTOCOL_VERSION: &str = "2025-06-18";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
const CALL_TIMEOUT: Duration = Duration::from_secs(600);
/// Tool output beyond this is cut, like the built-in tools do.
const MAX_OUTPUT: usize = 100_000;
/// Providers cap tool names at 64 characters.
const MAX_NAME: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    /// From a project's `.mcp.json` the user has not trusted: not started.
    Untrusted,
    Connecting,
    Ready,
    Failed(String),
    /// Turned off by the user: listed, not started.
    Off,
}

/// How servers started as commands are confined: other people's code,
/// run with the user's rights.
#[derive(Debug, Clone)]
pub struct Confine {
    /// What each is started in.
    pub sandbox: Arc<Sandbox>,
    /// The servers, by name, left out of it.
    pub except: Vec<String>,
}

/// One server as the UI shows it.
#[derive(Debug, Clone)]
pub struct ServerInfo {
    pub name: String,
    /// The config file it came from.
    pub origin: PathBuf,
    /// The command line or URL.
    pub target: String,
    pub status: Status,
    /// The server's own tool names.
    pub tools: Vec<String>,
    /// `name version` the server reported.
    pub version: Option<String>,
    /// It is a command, and runs in the sandbox.
    pub confined: bool,
}

struct Server {
    config: ServerConfig,
    status: Status,
    conn: Option<Arc<Connection>>,
    tools: Vec<Arc<McpTool>>,
    version: Option<String>,
    /// Bumped on reconnect so a stale connection's news is ignored.
    generation: u64,
}

pub struct Mcp {
    cwd: PathBuf,
    /// Connections find their server by its index here and its generation:
    /// a server is never removed or moved, only turned off, so an index
    /// names the same server for as long as this lives.
    servers: Mutex<Vec<Server>>,
    errors: Vec<String>,
    /// The project's `.mcp.json` as it was read: its path and text.
    project: Option<(PathBuf, String)>,
    /// How the next connections start; the user may change it meanwhile.
    confine: Mutex<Option<Confine>>,
    /// The user trusted the project's file, so its servers may start.
    trusted: AtomicBool,
    /// Bumped after the servers' tools change, for [`ToolSource::revision`].
    revision: AtomicU64,
}

impl Mcp {
    /// Read the server config visible from `cwd` and start connecting to the
    /// user's own servers. A project's `.mcp.json` is code from the
    /// repository: its servers start only if `trusted` says yes to the
    /// file's text, and otherwise wait for [`Mcp::trust_project`]. Servers
    /// that are commands run as `confine` says. With `user`, the user's home
    /// folder, the servers other tools keep there are started as well.
    /// Needs a tokio runtime.
    pub fn start(
        home: &Path,
        cwd: &Path,
        user: Option<&Path>,
        confine: Option<Confine>,
        trusted: impl FnOnce(&str) -> bool,
    ) -> Arc<Self> {
        let config::Loaded { servers, errors, project, off } = config::load(home, cwd, user);
        let mcp = Self::build(servers, errors, project, off, cwd, confine);
        if mcp.project_file().is_some_and(trusted) {
            mcp.trust_project();
        }
        mcp
    }

    pub fn with_servers(servers: Vec<ServerConfig>, errors: Vec<String>, cwd: &Path) -> Arc<Self> {
        Self::build(servers, errors, None, Vec::new(), cwd, None)
    }

    /// [`Mcp::with_servers`], the commands among them confined.
    pub fn confined(servers: Vec<ServerConfig>, confine: Confine, cwd: &Path) -> Arc<Self> {
        Self::build(servers, Vec::new(), None, Vec::new(), cwd, Some(confine))
    }

    fn build(
        servers: Vec<ServerConfig>,
        errors: Vec<String>,
        project: Option<(PathBuf, String)>,
        off: Vec<String>,
        cwd: &Path,
        confine: Option<Confine>,
    ) -> Arc<Self> {
        let held = |config: &ServerConfig| project.as_ref().is_some_and(|(path, _)| *path == config.origin);
        let servers: Vec<Server> = servers
            .into_iter()
            .map(|config| Server {
                status: match () {
                    () if off.contains(&config.name) => Status::Off,
                    () if held(&config) => Status::Untrusted,
                    () => Status::Connecting,
                },
                config,
                conn: None,
                tools: Vec::new(),
                version: None,
                generation: 0,
            })
            .collect();
        let start: Vec<usize> = (0..servers.len()).filter(|i| servers[*i].status == Status::Connecting).collect();
        let mcp = Arc::new(Self { cwd: cwd.to_owned(), servers: Mutex::new(servers), errors, project, confine: Mutex::new(confine), trusted: AtomicBool::new(false), revision: AtomicU64::new(0) });
        for i in start {
            Self::connect(&mcp, i, 0);
        }
        mcp
    }

    /// The text of the project's `.mcp.json`, when it names servers: what
    /// trust is given to.
    pub fn project_file(&self) -> Option<&str> {
        self.project.as_ref().map(|(_, text)| text.as_str())
    }

    /// The project has servers that are off until trusted.
    pub fn untrusted(&self) -> bool {
        self.servers.lock().unwrap().iter().any(|s| s.status == Status::Untrusted)
    }

    /// Start the project's servers, as its `.mcp.json` was when it was read.
    pub fn trust_project(self: &Arc<Self>) {
        self.trusted.store(true, Ordering::Relaxed);
        let mut servers = self.servers.lock().unwrap();
        let mut start = Vec::new();
        for (i, s) in servers.iter_mut().enumerate().filter(|(_, s)| s.status == Status::Untrusted) {
            // Only now may the repository's file read the environment.
            s.config.transport = s.config.transport.expanded();
            s.status = Status::Connecting;
            start.push((i, s.generation));
        }
        drop(servers);
        for (i, generation) in start {
            Self::connect(self, i, generation);
        }
    }

    /// Problems with the config files themselves.
    pub fn config_errors(&self) -> &[String] {
        &self.errors
    }

    pub fn servers(&self) -> Vec<ServerInfo> {
        self.servers
            .lock()
            .unwrap()
            .iter()
            .map(|s| ServerInfo {
                name: s.config.name.clone(),
                origin: s.config.origin.clone(),
                target: match &s.config.transport {
                    Transport::Stdio { command, args, .. } => {
                        std::iter::once(command).chain(args).cloned().collect::<Vec<_>>().join(" ")
                    }
                    Transport::Http { url, .. } => url.clone(),
                },
                status: s.status.clone(),
                tools: s.tools.iter().map(|t| t.tool.clone()).collect(),
                version: s.version.clone(),
                confined: self.sandbox_of(&s.config).is_some(),
            })
            .collect()
    }

    /// The sandbox the server starts in, when it is a command and not
    /// left out by name.
    fn sandbox_of(&self, config: &ServerConfig) -> Option<Arc<Sandbox>> {
        Self::confined_in(self.confine.lock().unwrap().as_ref(), config)
    }

    fn confined_in(confine: Option<&Confine>, config: &ServerConfig) -> Option<Arc<Sandbox>> {
        let confine = confine?;
        let command = matches!(config.transport, Transport::Stdio { .. });
        (command && !confine.except.contains(&config.name)).then(|| confine.sandbox.clone())
    }

    /// Start servers as `confine` says from now on, and start again those
    /// running whose confinement it changes; how many that is.
    pub fn reconfine(self: &Arc<Self>, confine: Option<Confine>) -> usize {
        let old = std::mem::replace(&mut *self.confine.lock().unwrap(), confine.clone());
        let changed: Vec<String> = self
            .servers
            .lock()
            .unwrap()
            .iter()
            .filter(|s| !matches!(s.status, Status::Untrusted | Status::Off))
            .filter(|s| Self::confined_in(old.as_ref(), &s.config) != Self::confined_in(confine.as_ref(), &s.config))
            .map(|s| s.config.name.clone())
            .collect();
        for name in &changed {
            self.reconnect(name);
        }
        changed.len()
    }

    /// Drop the server's connection and connect again.
    pub fn reconnect(self: &Arc<Self>, name: &str) {
        let mut servers = self.servers.lock().unwrap();
        let Some(i) = servers.iter().position(|s| s.config.name == name) else { return };
        let s = &mut servers[i];
        if matches!(s.status, Status::Untrusted | Status::Off) {
            return;
        }
        s.generation += 1;
        s.status = Status::Connecting;
        s.conn = None;
        s.tools.clear();
        let generation = s.generation;
        drop(servers);
        self.revision.fetch_add(1, Ordering::Relaxed);
        Self::connect(self, i, generation);
    }

    /// Turn a server off: its connection is dropped and its tools are gone.
    /// Or on again: it connects, unless it is the project's and the project
    /// is not trusted yet.
    pub fn set_enabled(self: &Arc<Self>, name: &str, on: bool) {
        let mut servers = self.servers.lock().unwrap();
        let Some(i) = servers.iter().position(|s| s.config.name == name) else { return };
        let theirs = self.project.as_ref().is_some_and(|(path, _)| *path == servers[i].config.origin);
        let s = &mut servers[i];
        if on != (s.status == Status::Off) {
            return;
        }
        s.generation += 1;
        s.conn = None;
        s.tools.clear();
        self.revision.fetch_add(1, Ordering::Relaxed);
        if !on {
            s.status = Status::Off;
            return;
        }
        if theirs && !self.trusted.load(Ordering::Relaxed) {
            s.status = Status::Untrusted;
            return;
        }
        if theirs {
            // Only a trusted repository's file may read the environment.
            s.config.transport = s.config.transport.expanded();
        }
        s.status = Status::Connecting;
        let generation = s.generation;
        drop(servers);
        Self::connect(self, i, generation);
    }

    /// Wait until no server is still connecting, or `timeout` passes.
    pub async fn ready(&self, timeout: Duration) {
        let settled = async {
            while self.servers.lock().unwrap().iter().any(|s| s.status == Status::Connecting) {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        };
        let _ = tokio::time::timeout(timeout, settled).await;
    }

    fn connect(this: &Arc<Self>, index: usize, generation: u64) {
        let weak = Arc::downgrade(this);
        let config = this.servers.lock().unwrap()[index].config.clone();
        let cwd = this.cwd.clone();
        let sandbox = this.sandbox_of(&config);
        tokio::spawn(async move {
            let (tx, mut notices) = mpsc::unbounded_channel();
            let conn = match handshake(&config, &cwd, sandbox.as_deref(), tx).await {
                Ok((conn, version)) => {
                    let conn = Arc::new(conn);
                    let tools = list_tools(&conn, &config.name).await;
                    log::info!("mcp {}: connected", config.name);
                    let ok = update(&weak, index, generation, |s| match tools {
                        Ok(tools) => {
                            s.status = Status::Ready;
                            s.tools = tools;
                            s.version = version;
                            s.conn = Some(conn.clone());
                        }
                        Err(e) => {
                            log::warn!("mcp {}: listing its tools failed: {e:#}", config.name);
                            s.status = Status::Failed(explain(&e, &conn))
                        }
                    });
                    if !ok {
                        conn.close().await;
                        return;
                    }
                    // Held weakly from here: the server must end when the
                    // manager lets go of it, not when it next says something.
                    Arc::downgrade(&conn)
                }
                Err(e) => {
                    log::warn!("mcp {}: could not connect: {e:#}", config.name);
                    update(&weak, index, generation, |s| s.status = Status::Failed(format!("{e:#}")));
                    return;
                }
            };
            while let Some(notice) = notices.recv().await {
                match notice {
                    Notice::ToolsChanged => {
                        let Some(conn) = conn.upgrade() else { return };
                        if let Ok(tools) = list_tools(&conn, &config.name).await {
                            update(&weak, index, generation, |s| s.tools = tools);
                        }
                    }
                    Notice::Closed(why) => {
                        update(&weak, index, generation, |s| {
                            // A failure already told says more than the exit that followed it.
                            if !matches!(s.status, Status::Failed(_)) {
                                s.status = Status::Failed(why);
                            }
                            s.conn = None;
                            s.tools.clear();
                        });
                        return;
                    }
                }
                if weak.strong_count() == 0 {
                    return;
                }
            }
        });
    }
}

impl ToolSource for Mcp {
    fn tools(&self) -> Vec<Arc<dyn Tool>> {
        let servers = self.servers.lock().unwrap();
        servers.iter().flat_map(|s| s.tools.iter().map(|t| t.clone() as Arc<dyn Tool>)).collect()
    }

    fn revision(&self) -> Option<u64> {
        Some(self.revision.load(Ordering::Relaxed))
    }
}

/// Apply `f` to the server unless it was reconnected or the manager is gone.
fn update(weak: &Weak<Mcp>, index: usize, generation: u64, f: impl FnOnce(&mut Server)) -> bool {
    let Some(mcp) = weak.upgrade() else { return false };
    let mut servers = mcp.servers.lock().unwrap();
    match servers.get_mut(index) {
        Some(s) if s.generation == generation => {
            f(s);
            mcp.revision.fetch_add(1, Ordering::Relaxed);
            true
        }
        _ => false,
    }
}

/// An error with what the server last said on stderr, which usually says
/// more: its last warning or error, else its last line. A server that hangs
/// tends to end on "waiting for a response", after the line that says why.
fn explain(e: &anyhow::Error, conn: &Connection) -> String {
    match telling(&conn.stderr()) {
        Some(line) if !format!("{e:#}").contains(line) => format!("{e:#} ({line})"),
        _ => format!("{e:#}"),
    }
}

fn telling(lines: &[String]) -> Option<&str> {
    let alarming = |l: &&String| {
        let l = l.to_lowercase();
        ["error", "warning", "exception", "traceback", "fatal", "panicked"].iter().any(|w| l.contains(w))
    };
    lines.iter().rev().find(alarming).or(lines.last()).map(String::as_str)
}

async fn handshake(
    config: &ServerConfig,
    cwd: &Path,
    sandbox: Option<&Sandbox>,
    notices: mpsc::UnboundedSender<Notice>,
) -> Result<(Connection, Option<String>)> {
    let conn = Connection::open(&config.transport, cwd, sandbox, notices)?;
    let params = json!({
        "protocolVersion": PROTOCOL_VERSION,
        "capabilities": {},
        "clientInfo": { "name": "sqwrt", "version": env!("CARGO_PKG_VERSION") },
    });
    let init = match conn.request("initialize", params, CONNECT_TIMEOUT).await {
        Ok(r) => r,
        Err(e) => anyhow::bail!("{}", explain(&e, &conn)),
    };
    conn.notify("notifications/initialized", json!({})).await?;
    let info = init.get("serverInfo");
    let field = |k: &str| info.and_then(|i| i.get(k)).and_then(Value::as_str);
    let version = field("name").map(|n| field("version").map_or(n.to_owned(), |v| format!("{n} {v}")));
    Ok((conn, version))
}

async fn list_tools(conn: &Arc<Connection>, server: &str) -> Result<Vec<Arc<McpTool>>> {
    let mut tools = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let params = cursor.as_ref().map_or(json!({}), |c| json!({ "cursor": c }));
        let page = conn.request("tools/list", params, CONNECT_TIMEOUT).await?;
        for t in page.get("tools").and_then(Value::as_array).context("tools/list answer without tools")? {
            let Some(name) = t.get("name").and_then(Value::as_str) else { continue };
            tools.push(Arc::new(McpTool::new(server, name, t, conn.clone())));
        }
        match page.get("nextCursor").and_then(Value::as_str) {
            Some(c) if !c.is_empty() => cursor = Some(c.to_owned()),
            _ => return Ok(tools),
        }
    }
}

/// `mcp__server__tool`, limited to the characters and length providers accept.
pub fn tool_name(server: &str, tool: &str) -> String {
    let clean = |s: &str| s.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' }).collect::<String>();
    let mut name = format!("mcp__{}__{}", clean(server), clean(tool));
    name.truncate(MAX_NAME);
    name
}

struct McpTool {
    name: String,
    /// The name the server knows it by.
    tool: String,
    description: String,
    schema: Value,
    risk: Risk,
    conn: Arc<Connection>,
}

impl McpTool {
    fn new(server: &str, tool: &str, spec: &Value, conn: Arc<Connection>) -> Self {
        let text = |k: &str| spec.get(k).and_then(Value::as_str).filter(|s| !s.trim().is_empty());
        let description = text("description").or(text("title")).map_or_else(
            || format!("Tool `{tool}` of the MCP server `{server}`."),
            |d| format!("{d}\n\n(MCP server `{server}`)"),
        );
        let mut schema = spec.get("inputSchema").cloned().filter(Value::is_object).unwrap_or_else(|| json!({}));
        schema.as_object_mut().unwrap().entry("type").or_insert(json!("object"));
        // Servers describe themselves; a read-only hint is the only thing that
        // lets a call skip the question.
        let read_only = spec.pointer("/annotations/readOnlyHint").and_then(Value::as_bool) == Some(true);
        Self {
            name: tool_name(server, tool),
            tool: tool.to_owned(),
            description,
            schema,
            risk: if read_only { Risk::ReadOnly } else { Risk::Exec },
            conn,
        }
    }
}

impl Tool for McpTool {
    fn name(&self) -> &str {
        &self.name
    }

    fn description(&self) -> &str {
        &self.description
    }

    fn input_schema(&self) -> Value {
        self.schema.clone()
    }

    fn risk(&self) -> Risk {
        self.risk
    }

    fn run<'a>(&'a self, input: Value, _ctx: &'a ToolContext) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            let arguments = if input.is_null() { json!({}) } else { input };
            let params = json!({ "name": self.tool, "arguments": arguments });
            match self.conn.request("tools/call", params, CALL_TIMEOUT).await {
                Ok(result) => render(&result),
                Err(e) => ToolOutput::err(format!("{e:#}")),
            }
        })
    }
}

/// A `tools/call` result for the model: its text, and its pictures of the
/// kinds the model takes.
fn render(result: &Value) -> ToolOutput {
    let mut parts = Vec::new();
    let mut images = Vec::new();
    for c in result.get("content").and_then(Value::as_array).into_iter().flatten() {
        let s = |k: &str| c.get(k).and_then(Value::as_str).unwrap_or("");
        parts.push(match s("type") {
            "text" => s("text").to_owned(),
            // Base64 is four characters to three bytes.
            "image" if Image::KINDS.contains(&s("mimeType")) && s("data").len() / 4 * 3 <= Image::MAX_BYTES && !s("data").is_empty() => {
                images.push(Image { media_type: s("mimeType").to_owned(), data: s("data").to_owned() });
                format!("[{}: the picture follows]", s("mimeType"))
            }
            "image" | "audio" => format!("[{} {} not shown]", s("type"), s("mimeType")),
            "resource" => match c.pointer("/resource/text").and_then(Value::as_str) {
                Some(text) => text.to_owned(),
                None => format!("[resource {}]", c.pointer("/resource/uri").and_then(Value::as_str).unwrap_or("")),
            },
            "resource_link" => format!("[link {}]", format!("{} {}", s("uri"), s("name")).trim()),
            other => format!("[{other} content]"),
        });
    }
    if parts.is_empty()
        && let Some(structured) = result.get("structuredContent")
    {
        parts.push(structured.to_string());
    }
    let text = truncate(parts.join("\n"), MAX_OUTPUT);
    let mut out = if result.get("isError").and_then(Value::as_bool) == Some(true) { ToolOutput::err(text) } else { ToolOutput::ok(text) };
    out.images = images;
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hung_server_is_explained_by_its_last_warning() {
        let lines = |l: &[&str]| l.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let blender = lines(&[
            "INFO - BlenderMCP server starting up",
            "WARNING - MCP for Blender addon not found in any Blender addons folder.",
            "INFO - Connected to Blender at localhost:9876",
            "INFO - Command sent, waiting for response...",
        ]);
        assert_eq!(telling(&blender), Some("WARNING - MCP for Blender addon not found in any Blender addons folder."));
        assert_eq!(telling(&lines(&["listening", "ready"])), Some("ready"), "nothing alarming: the last line");
        assert_eq!(telling(&[]), None);
    }

    #[test]
    fn names_fit_providers() {
        assert_eq!(tool_name("git hub", "search.issues"), "mcp__git_hub__search_issues");
        assert_eq!(tool_name("s", &"x".repeat(100)).len(), MAX_NAME);
    }

    #[test]
    fn renders_mixed_content() {
        let out = render(&json!({
            "content": [
                { "type": "text", "text": "hello" },
                { "type": "image", "mimeType": "image/png", "data": "iVBORw0KGgo=" },
                { "type": "image", "mimeType": "image/tiff", "data": "SUkqAA==" },
                { "type": "resource", "resource": { "uri": "file:///a", "text": "body" } },
            ],
            "isError": true,
        }));
        assert_eq!(out.content, "hello\n[image/png: the picture follows]\n[image image/tiff not shown]\nbody");
        assert_eq!(out.images, [Image { media_type: "image/png".into(), data: "iVBORw0KGgo=".into() }], "a kind the model takes");
        assert!(out.is_error);
        assert_eq!(render(&json!({ "content": [], "structuredContent": { "n": 1 } })), ToolOutput::ok("{\"n\":1}"));
    }
}
