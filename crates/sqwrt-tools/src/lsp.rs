//! What the language servers say of a file the agent just wrote: after
//! `edit_file` and `write_file` the file goes to the server for its
//! language, the one an editor would run, and the errors it reports come
//! back with the tool's result, so the model fixes them before it moves on.
//!
//! A server is started for a file's language and project the first time
//! one is read or written there, when it is installed, and lives as long as
//! the folder's sessions. It runs confined like an MCP server, since it
//! builds and so runs the project's code.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin};
use tokio::sync::{oneshot, watch};

use crate::sandbox::Sandbox;

/// How long a server has to answer `initialize`.
const START: Duration = Duration::from_secs(20);
/// How long to wait for what a server says of a change.
const WAIT: Duration = Duration::from_secs(4);
/// More may follow the first report: syntax first, types after.
const SETTLE: Duration = Duration::from_millis(300);
/// Errors told at most, per file.
const SHOWN: usize = 20;

/// A language server sqwrt knows to ask.
pub struct Kind {
    pub name: &'static str,
    /// Extensions and the language id each is sent as.
    files: &'static [(&'static str, &'static str)],
    /// Ways to start it, the first that is installed wins.
    commands: &'static [&'static [&'static str]],
    /// Files that mark the top of a project it works on.
    markers: &'static [&'static str],
}

impl Kind {
    /// The command that would start it: the first of its ways that is installed.
    pub fn command(&self) -> Option<&'static [&'static str]> {
        self.commands.iter().copied().find(|c| which(c[0]))
    }

    /// The program it is known by, for a person looking for it.
    pub fn program(&self) -> &'static str {
        self.commands.first().map_or(self.name, |c| c[0])
    }

    /// Whether `dir` is the top of a project it works on.
    pub fn marks(&self, dir: &Path) -> bool {
        self.markers.iter().any(|m| dir.join(m).exists())
    }
}

pub const KINDS: &[Kind] = &[
    Kind { name: "rust-analyzer", files: &[("rs", "rust")], commands: &[&["rust-analyzer"]], markers: &["Cargo.toml"] },
    Kind {
        name: "typescript-language-server",
        files: &[
            ("ts", "typescript"),
            ("mts", "typescript"),
            ("cts", "typescript"),
            ("tsx", "typescriptreact"),
            ("js", "javascript"),
            ("mjs", "javascript"),
            ("cjs", "javascript"),
            ("jsx", "javascriptreact"),
        ],
        commands: &[&["typescript-language-server", "--stdio"]],
        markers: &["tsconfig.json", "jsconfig.json", "package.json"],
    },
    Kind {
        name: "pyright",
        files: &[("py", "python"), ("pyi", "python")],
        commands: &[&["basedpyright-langserver", "--stdio"], &["pyright-langserver", "--stdio"], &["pylsp"]],
        markers: &["pyproject.toml", "setup.py", "setup.cfg", "requirements.txt", "pyrightconfig.json"],
    },
    Kind { name: "gopls", files: &[("go", "go")], commands: &[&["gopls"]], markers: &["go.mod", "go.work"] },
    Kind {
        name: "clangd",
        files: &[("c", "c"), ("h", "c"), ("cc", "cpp"), ("cpp", "cpp"), ("cxx", "cpp"), ("hpp", "cpp"), ("hh", "cpp")],
        commands: &[&["clangd"]],
        markers: &["compile_commands.json", "compile_flags.txt", ".clangd", "CMakeLists.txt"],
    },
];

/// The language servers of a folder's sessions.
pub struct Lsp {
    kinds: Vec<&'static Kind>,
    /// What the next servers start in; the user may change it meanwhile.
    sandbox: Mutex<Option<Arc<Sandbox>>>,
    /// Turned off for now: files go to no server.
    off: AtomicBool,
    /// By kind and project; None for one that would not start, so it is
    /// not tried again on every edit.
    servers: tokio::sync::Mutex<HashMap<Project, Option<Arc<Server>>>>,
}

/// A server's kind and the top of the project it runs for.
type Project = (&'static str, PathBuf);

impl std::fmt::Debug for Lsp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Lsp").field("kinds", &self.kinds.iter().map(|k| k.name).collect::<Vec<_>>()).finish_non_exhaustive()
    }
}

impl Lsp {
    /// Servers of [`KINDS`], run inside `sandbox` when there is one.
    pub fn new(sandbox: Option<Arc<Sandbox>>) -> Arc<Self> {
        Self::with(KINDS.iter().collect(), sandbox)
    }

    #[doc(hidden)]
    pub fn with(kinds: Vec<&'static Kind>, sandbox: Option<Arc<Sandbox>>) -> Arc<Self> {
        Arc::new(Self { kinds, sandbox: Mutex::new(sandbox), off: AtomicBool::new(false), servers: Default::default() })
    }

    /// Stop asking the servers, or ask them again.
    pub fn set_enabled(&self, on: bool) {
        self.off.store(!on, Ordering::Relaxed);
    }

    pub fn enabled(&self) -> bool {
        !self.off.load(Ordering::Relaxed)
    }

    /// Start the servers in `sandbox` from now on: those running are
    /// stopped, and the next file read or written starts its server anew.
    pub fn reconfine(self: &Arc<Self>, sandbox: Option<Arc<Sandbox>>) {
        let changed = {
            let mut now = self.sandbox.lock().unwrap();
            let changed = *now != sandbox;
            *now = sandbox;
            changed
        };
        if changed {
            let lsp = self.clone();
            tokio::spawn(async move { lsp.servers.lock().await.clear() });
        }
    }

    /// The kind for `path` and the language it is sent as.
    fn kind(&self, path: &Path) -> Option<(&'static Kind, &'static str)> {
        let ext = path.extension()?.to_str()?;
        self.kinds.iter().find_map(|k| k.files.iter().find(|(e, _)| *e == ext).map(|(_, lang)| (*k, *lang)))
    }

    /// The server for `path`'s language and project, started when it is not yet.
    async fn server(&self, path: &Path) -> Option<(Arc<Server>, &'static str)> {
        if !self.enabled() {
            return None;
        }
        let (kind, lang) = self.kind(path)?;
        let root = path.ancestors().skip(1).find(|d| kind.marks(d)).or(path.parent())?.to_owned();
        let mut servers = self.servers.lock().await;
        if let Some(known) = servers.get(&(kind.name, root.clone())) {
            return known.clone().map(|s| (s, lang));
        }
        let sandbox = self.sandbox.lock().unwrap().clone();
        let started = match kind.command() {
            Some(argv) => Server::start(kind.name, argv, &root, sandbox.as_deref()).await.ok(),
            None => None,
        };
        servers.insert((kind.name, root), started.clone());
        started.map(|s| (s, lang))
    }

    /// Have the server for `path` ready by the time it is written to.
    pub fn warm(self: &Arc<Self>, path: &Path) {
        if !self.enabled() || self.kind(path).is_none() {
            return;
        }
        let (lsp, path) = (self.clone(), path.to_owned());
        tokio::spawn(async move {
            lsp.server(&path).await;
        });
    }

    /// The errors a server reports in `path` now that it holds `text`, as
    /// lines to add to a tool's result; empty when there are none or no
    /// server answered in time.
    pub async fn check(&self, path: &Path, text: &str, shown_as: &str) -> String {
        let Some((server, lang)) = self.server(path).await else { return String::new() };
        let errors = server.check(path, lang, text).await;
        if errors.is_empty() {
            return String::new();
        }
        let mut out = format!("\n\n{} reports {} in {shown_as}:", server.name, plural(errors.len(), "error"));
        for e in errors.iter().take(SHOWN) {
            out.push_str(&format!("\n  {e}"));
        }
        if errors.len() > SHOWN {
            out.push_str(&format!("\n  … and {} more", errors.len() - SHOWN));
        }
        out
    }
}

fn plural(n: usize, one: &str) -> String {
    if n == 1 { format!("1 {one}") } else { format!("{n} {one}s") }
}

/// Whether `program` is on the PATH.
fn which(program: &str) -> bool {
    crate::platform::find_program(program).is_some()
}

fn uri(path: &Path) -> String {
    let mut out = String::from("file://");
    for b in path.to_string_lossy().bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'/' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// What was last said of one file.
#[derive(Default)]
struct Said {
    /// The version it was said of, when the server tells.
    version: Option<i64>,
    /// Bumped with every report, so a wait can tell a new one.
    count: u64,
    errors: Vec<String>,
}

struct Server {
    name: &'static str,
    stdin: tokio::sync::Mutex<ChildStdin>,
    next: AtomicI64,
    waiting: Mutex<HashMap<i64, oneshot::Sender<Value>>>,
    said: Mutex<HashMap<String, Said>>,
    /// Ticks with every report of any file.
    reports: watch::Sender<u64>,
    /// Open files and the version each was sent at.
    open: tokio::sync::Mutex<HashMap<String, i64>>,
    _child: Child,
}

impl Server {
    async fn start(name: &'static str, argv: &[&str], root: &Path, sandbox: Option<&Sandbox>) -> Result<Arc<Self>, String> {
        let mut cmd = match sandbox {
            Some(s) => s.command(argv),
            None => {
                let mut c = tokio::process::Command::new(crate::platform::resolve(argv[0]));
                c.args(&argv[1..]);
                c
            }
        };
        let mut child = cmd
            .current_dir(root)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| format!("{name}: {e}"))?;
        let (stdin, stdout) = (child.stdin.take().expect("piped"), child.stdout.take().expect("piped"));
        let server = Arc::new(Self {
            name,
            stdin: tokio::sync::Mutex::new(stdin),
            next: AtomicI64::new(1),
            waiting: Mutex::default(),
            said: Mutex::default(),
            reports: watch::channel(0).0,
            open: Default::default(),
            _child: child,
        });
        tokio::spawn(read(Arc::downgrade(&server), BufReader::new(stdout)));
        let root_uri = uri(root);
        let init = json!({
            "processId": std::process::id(),
            "rootUri": root_uri,
            "workspaceFolders": [{ "uri": root_uri, "name": root.file_name().map(|n| n.to_string_lossy()).unwrap_or_default() }],
            "capabilities": {
                "textDocument": {
                    "synchronization": { "didSave": true, "dynamicRegistration": false },
                    "publishDiagnostics": { "versionSupport": true },
                },
                "workspace": { "configuration": true, "workspaceFolders": true },
                "window": { "workDoneProgress": true },
            },
        });
        tokio::time::timeout(START, server.request("initialize", init)).await.map_err(|_| format!("{name} did not start"))??;
        server.notify("initialized", json!({})).await?;
        Ok(server)
    }

    async fn send(&self, message: Value) -> Result<(), String> {
        let body = message.to_string();
        let mut stdin = self.stdin.lock().await;
        let framed = format!("Content-Length: {}\r\n\r\n{body}", body.len());
        stdin.write_all(framed.as_bytes()).await.map_err(|e| format!("{}: {e}", self.name))?;
        stdin.flush().await.map_err(|e| format!("{}: {e}", self.name))
    }

    async fn request(&self, method: &str, params: Value) -> Result<Value, String> {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.waiting.lock().unwrap().insert(id, tx);
        self.send(json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })).await?;
        rx.await.map_err(|_| format!("{} stopped", self.name))
    }

    async fn notify(&self, method: &str, params: Value) -> Result<(), String> {
        self.send(json!({ "jsonrpc": "2.0", "method": method, "params": params })).await
    }

    /// Send the file as it is now and wait for what is said of it.
    async fn check(&self, path: &Path, lang: &str, text: &str) -> Vec<String> {
        let uri = uri(path);
        let mut reports = self.reports.subscribe();
        let before = self.said.lock().unwrap().get(&uri).map_or(0, |s| s.count);
        let version = {
            let mut open = self.open.lock().await;
            let version = open.get(&uri).map_or(1, |v| v + 1);
            let sent = if version == 1 {
                self.notify("textDocument/didOpen", json!({ "textDocument": { "uri": uri, "languageId": lang, "version": version, "text": text } })).await
            } else {
                let change = json!({ "textDocument": { "uri": uri, "version": version }, "contentChanges": [{ "text": text }] });
                self.notify("textDocument/didChange", change).await
            };
            if sent.is_err() {
                return Vec::new();
            }
            open.insert(uri.clone(), version);
            version
        };
        // Some check only what is saved.
        let _ = self.notify("textDocument/didSave", json!({ "textDocument": { "uri": uri }, "text": text })).await;

        let fresh = |said: &HashMap<String, Said>| {
            said.get(&uri).is_some_and(|s| s.count > before && s.version.is_none_or(|v| v >= version))
        };
        let deadline = tokio::time::Instant::now() + WAIT;
        while !fresh(&self.said.lock().unwrap()) {
            if tokio::time::timeout_at(deadline, reports.changed()).await.is_err() {
                return Vec::new();
            }
        }
        // Then until it has been quiet for a moment, or the time is up.
        while let Ok(Ok(())) = tokio::time::timeout(SETTLE.min(deadline.saturating_duration_since(tokio::time::Instant::now())), reports.changed()).await {}
        self.said.lock().unwrap().get(&uri).map(|s| s.errors.clone()).unwrap_or_default()
    }

    /// One message from the server.
    async fn heard(&self, v: Value) {
        match (v.get("id"), v["method"].as_str()) {
            // An answer to a request of ours.
            (Some(id), None) => {
                if let Some(tx) = id.as_i64().and_then(|id| self.waiting.lock().unwrap().remove(&id)) {
                    let _ = tx.send(v.get("result").cloned().unwrap_or(Value::Null));
                }
            }
            // A request of its own: it gets the least that lets it go on.
            (Some(id), Some(method)) => {
                let result = match method {
                    "workspace/configuration" => json!(vec![Value::Null; v["params"]["items"].as_array().map_or(0, Vec::len)]),
                    "workspace/workspaceFolders" => json!([]),
                    _ => Value::Null,
                };
                let _ = self.send(json!({ "jsonrpc": "2.0", "id": id, "result": result })).await;
            }
            (None, Some("textDocument/publishDiagnostics")) => {
                let p = &v["params"];
                let Some(uri) = p["uri"].as_str() else { return };
                let errors = p["diagnostics"].as_array().into_iter().flatten().filter(|d| d["severity"].as_i64().is_none_or(|s| s == 1)).map(line).collect();
                {
                    let mut said = self.said.lock().unwrap();
                    let s = said.entry(uri.to_owned()).or_default();
                    (s.version, s.errors) = (p["version"].as_i64(), errors);
                    s.count += 1;
                }
                self.reports.send_modify(|n| *n += 1);
            }
            _ => {}
        }
    }
}

/// `12:5 cannot find value `x` in this scope [E0425]`.
fn line(d: &Value) -> String {
    let at = &d["range"]["start"];
    let (l, c) = (at["line"].as_u64().unwrap_or(0) + 1, at["character"].as_u64().unwrap_or(0) + 1);
    let message = d["message"].as_str().unwrap_or_default().lines().next().unwrap_or_default();
    let code = match &d["code"] {
        Value::String(c) => format!(" [{c}]"),
        Value::Number(n) => format!(" [{n}]"),
        _ => String::new(),
    };
    format!("{l}:{c} {message}{code}")
}

/// Read the server's messages for as long as it and its [`Server`] live.
async fn read(server: std::sync::Weak<Server>, mut out: BufReader<tokio::process::ChildStdout>) {
    loop {
        let mut len = None;
        loop {
            let mut header = String::new();
            match out.read_line(&mut header).await {
                Ok(0) | Err(_) => return,
                Ok(_) => {}
            }
            let header = header.trim();
            if header.is_empty() {
                break;
            }
            if let Some(n) = header.strip_prefix("Content-Length:").or_else(|| header.strip_prefix("content-length:")) {
                len = n.trim().parse::<usize>().ok();
            }
        }
        let Some(len) = len else { continue };
        let mut body = vec![0; len];
        if out.read_exact(&mut body).await.is_err() {
            return;
        }
        let Some(server) = server.upgrade() else { return };
        if let Ok(v) = serde_json::from_slice::<Value>(&body) {
            server.heard(v).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A language server in Python that finds an error on every line with `bad` in it.
    const FAKE: &str = r#"
import sys, json
def send(m):
    b = json.dumps(m)
    sys.stdout.write("Content-Length: %d\r\n\r\n%s" % (len(b), b)); sys.stdout.flush()
def read():
    n = 0
    while True:
        h = sys.stdin.readline()
        if not h: sys.exit(0)
        h = h.strip()
        if not h: break
        if h.lower().startswith("content-length:"): n = int(h.split(":")[1])
    return json.loads(sys.stdin.read(n))
while True:
    m = read()
    if m.get("method") == "initialize":
        send({"jsonrpc": "2.0", "id": 99, "method": "workspace/configuration", "params": {"items": [{}]}})
        send({"jsonrpc": "2.0", "id": m["id"], "result": {"capabilities": {"textDocumentSync": 1}}})
    elif m.get("method") in ("textDocument/didOpen", "textDocument/didChange"):
        p = m["params"]; doc = p["textDocument"]
        text = doc["text"] if "text" in doc else p["contentChanges"][0]["text"]
        ds = [{"range": {"start": {"line": i, "character": 4}, "end": {"line": i, "character": 7}}, "severity": 1, "message": "bad thing\nmore", "code": "E1"}
              for i, l in enumerate(text.splitlines()) if "bad" in l]
        ds.append({"range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 1}}, "severity": 2, "message": "a warning"})
        send({"jsonrpc": "2.0", "method": "textDocument/publishDiagnostics", "params": {"uri": doc["uri"], "version": doc["version"], "diagnostics": ds}})
"#;

    static FAKE_KIND: std::sync::OnceLock<Kind> = std::sync::OnceLock::new();

    #[tokio::test]
    async fn the_errors_of_a_written_file_come_back_and_go_when_fixed() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("fake-ls.py");
        std::fs::write(&script, FAKE).unwrap();
        let script: &'static str = Box::leak(script.display().to_string().into_boxed_str());
        let argv: &'static [&'static str] = Box::leak(vec![crate::platform::PYTHON, script].into_boxed_slice());
        let kind = FAKE_KIND.get_or_init(|| Kind { name: "fake-ls", files: &[("fk", "fake")], commands: Box::leak(vec![argv].into_boxed_slice()), markers: &["fake.toml"] });
        let lsp = Lsp::with(vec![kind], None);

        std::fs::create_dir_all(dir.path().join("p/src")).unwrap();
        std::fs::write(dir.path().join("p/fake.toml"), "").unwrap();
        let file = dir.path().join("p/src/main.fk");
        lsp.warm(&file);
        let told = lsp.check(&file, "ok\n    bad\nok\n", "src/main.fk").await;
        assert_eq!(told, "\n\nfake-ls reports 1 error in src/main.fk:\n  2:5 bad thing [E1]", "warnings are not told");
        assert_eq!(lsp.check(&file, "ok\n", "src/main.fk").await, "", "fixed, nothing to say");
        assert_eq!(lsp.check(&dir.path().join("x.txt"), "bad", "x.txt").await, "", "no server for it");
        assert_eq!(lsp.servers.lock().await.len(), 1, "one server for the project, started once");
    }

    /// Against the real clangd, when it is installed: `cargo test -p sqwrt-tools -- --ignored clangd`.
    #[tokio::test]
    #[ignore]
    async fn clangd_finds_an_undeclared_name() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("compile_flags.txt"), "-std=c11\n").unwrap();
        let file = dir.path().join("main.c");
        let lsp = Lsp::new(None);
        let told = lsp.check(&file, "int main(void) { return y; }\n", "main.c").await;
        assert!(told.contains("clangd reports 1 error in main.c") && told.contains("1:25") && told.contains("'y'"), "{told:?}");
        assert_eq!(lsp.check(&file, "int main(void) { return 0; }\n", "main.c").await, "");
    }

    #[test]
    fn files_are_named_as_servers_want() {
        assert_eq!(uri(Path::new("/a b/ü.rs")), "file:///a%20b/%C3%BC.rs");
        let lsp = Lsp::new(None);
        assert_eq!(lsp.kind(Path::new("x/app.tsx")).map(|(k, l)| (k.name, l)), Some(("typescript-language-server", "typescriptreact")));
        assert!(lsp.kind(Path::new("README.md")).is_none());
    }
}
