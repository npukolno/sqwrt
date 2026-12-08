//! Real round trips against fake servers: a Python script over stdio and a
//! tiny HTTP server answering with JSON and SSE.

use std::path::PathBuf;
use std::time::Duration;

use serde_json::{Value, json};
use sqwrt_mcp::{Confine, Mcp, ServerConfig, Status, Transport};
use sqwrt_tools::{Risk, Sandbox, ToolContext, ToolOutput, ToolSource};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const STDIO_SERVER: &str = r#"
import sys, json
def send(m):
    sys.stdout.write(json.dumps(m) + "\n"); sys.stdout.flush()
print("starting up", file=sys.stderr, flush=True)
print("a log line that is not JSON", flush=True)
while True:
    line = sys.stdin.readline()
    if not line:
        break
    m = json.loads(line)
    mid, meth = m.get("id"), m.get("method")
    if meth == "initialize":
        send({"jsonrpc": "2.0", "id": mid, "result": {"protocolVersion": "2025-06-18",
              "capabilities": {"tools": {}}, "serverInfo": {"name": "fake", "version": "1.0"}}})
    elif meth == "tools/list":
        if (m.get("params") or {}).get("cursor") is None:
            tools = [{"name": "echo", "description": "Echo text", "annotations": {"readOnlyHint": True},
                      "inputSchema": {"type": "object", "properties": {"text": {"type": "string"}}}}]
            send({"jsonrpc": "2.0", "id": mid, "result": {"tools": tools, "nextCursor": "2"}})
        else:
            send({"jsonrpc": "2.0", "id": mid, "result": {"tools": [{"name": "die", "inputSchema": {}}]}})
    elif meth == "tools/call":
        name = m["params"]["name"]
        if name == "echo":
            send({"jsonrpc": "2.0", "id": "p1", "method": "ping"})
            pong = json.loads(sys.stdin.readline())
            text = m["params"]["arguments"]["text"] + (" pong" if pong.get("result") == {} else "")
            send({"jsonrpc": "2.0", "id": mid, "result": {"content": [{"type": "text", "text": text}]}})
        else:
            print("fatal: bye", file=sys.stderr, flush=True)
            sys.exit(1)
"#;

fn dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("sqwrt-mcp-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn server(name: &str, transport: Transport) -> ServerConfig {
    ServerConfig { name: name.into(), transport, origin: PathBuf::from(".mcp.json") }
}

async fn call(mcp: &Mcp, name: &str, input: Value) -> ToolOutput {
    let tool = mcp.tools().into_iter().find(|t| t.name() == name).unwrap_or_else(|| panic!("no tool {name}"));
    tool.run(input, &ToolContext::new(".")).await
}

#[tokio::test]
async fn stdio_server_lists_calls_dies_and_reconnects() {
    let d = dir("stdio");
    let script = d.join("server.py");
    std::fs::write(&script, STDIO_SERVER).unwrap();
    let stdio = Transport::Stdio {
        command: sqwrt_tools::platform::PYTHON.into(),
        args: vec![script.display().to_string()],
        env: Default::default(),
    };
    let missing = Transport::Stdio { command: "sqwrt-no-such-server".into(), args: vec![], env: Default::default() };
    let mcp = Mcp::with_servers(vec![server("fake", stdio), server("gone", missing)], vec![], &d);
    mcp.ready(Duration::from_secs(10)).await;

    let info = mcp.servers();
    assert_eq!(info[0].status, Status::Ready, "{:?}", info[0]);
    assert_eq!(info[0].tools, ["echo", "die"], "both pages of tools/list");
    assert_eq!(info[0].version.as_deref(), Some("fake 1.0"));
    assert!(matches!(&info[1].status, Status::Failed(e) if e.contains("sqwrt-no-such-server")), "{:?}", info[1]);

    let tools = mcp.tools();
    let risks: Vec<_> = tools.iter().map(|t| (t.name().to_owned(), t.risk())).collect();
    assert_eq!(risks, [("mcp__fake__echo".into(), Risk::ReadOnly), ("mcp__fake__die".into(), Risk::Exec)]);
    assert_eq!(tools[1].input_schema(), json!({ "type": "object" }));

    // The server pings us mid-call; the answer proves we replied.
    assert_eq!(call(&mcp, "mcp__fake__echo", json!({ "text": "hi" })).await, ToolOutput::ok("hi pong"));

    let died = call(&mcp, "mcp__fake__die", json!({})).await;
    assert!(died.is_error && died.content.contains("fatal: bye"), "{died:?}");
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(matches!(&mcp.servers()[0].status, Status::Failed(e) if e.contains("exited")));
    assert!(mcp.tools().is_empty(), "a dead server's tools go away");

    mcp.reconnect("fake");
    mcp.ready(Duration::from_secs(10)).await;
    assert_eq!(mcp.servers()[0].status, Status::Ready);
    assert_eq!(call(&mcp, "mcp__fake__echo", json!({ "text": "again" })).await, ToolOutput::ok("again pong"));
    let _ = std::fs::remove_dir_all(&d);
}

#[tokio::test]
async fn servers_that_are_commands_start_in_the_sandbox() {
    let d = dir("confined");
    std::fs::write(d.join("server.py"), STDIO_SERVER).unwrap();
    // Stands in for the helper: it marks what it starts.
    let mark = ["-c", "export SQWRT_HELD=yes; shift; exec \"$@\"", "helper"].map(Into::into).to_vec();
    let sandbox = Sandbox { program: "sh".into(), prefix: mark, writable: vec![], network: true };
    let confine = Confine { sandbox: sandbox.into(), except: vec!["free".into()] };
    let command = |name: &str| Transport::Stdio {
        command: "sh".into(),
        args: vec!["-c".into(), format!("echo held=$SQWRT_HELD > {name}; exec {} server.py", sqwrt_tools::platform::PYTHON)],
        env: Default::default(),
    };
    let remote = Transport::Http { url: "http://127.0.0.1:9/mcp".into(), headers: Default::default() };
    let servers = vec![server("held", command("held")), server("free", command("free")), server("remote", remote)];
    let mcp = Mcp::confined(servers, confine, &d);
    mcp.ready(Duration::from_secs(10)).await;

    let info = mcp.servers();
    assert_eq!(info.iter().map(|s| s.confined).collect::<Vec<_>>(), [true, false, false], "commands, but for those left out");
    assert_eq!(info[0].status, Status::Ready, "{:?}", info[0]);
    let started = |name: &str| std::fs::read_to_string(d.join(name)).unwrap();
    assert_eq!((started("held").trim(), started("free").trim()), ("held=yes", "held="));
    assert_eq!(call(&mcp, "mcp__held__echo", json!({ "text": "hi" })).await, ToolOutput::ok("hi pong"), "and it serves from there");
    let _ = std::fs::remove_dir_all(&d);
}

/// Answers one request per connection, the way the MCP spec's streamable
/// HTTP transport allows: JSON for initialize and calls, SSE for tools/list.
async fn http_server() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", listener.local_addr().unwrap());
    tokio::spawn(async move {
        loop {
            let (mut sock, _) = listener.accept().await.unwrap();
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                let (head, body) = loop {
                    let n = sock.read(&mut chunk).await.unwrap();
                    buf.extend_from_slice(&chunk[..n]);
                    let text = String::from_utf8_lossy(&buf).to_string();
                    if let Some((head, body)) = text.split_once("\r\n\r\n") {
                        let len = head
                            .lines()
                            .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse().unwrap()))
                            .unwrap_or(0);
                        if body.len() >= len {
                            break (head.to_ascii_lowercase(), body.to_owned());
                        }
                    }
                    if n == 0 {
                        return;
                    }
                };
                let respond = |status: &str, kind: &str, extra: &str, body: String| {
                    format!(
                        "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                };
                let reply = if head.starts_with("delete") {
                    respond("200 OK", "text/plain", "", String::new())
                } else {
                    let m: Value = serde_json::from_str(&body).unwrap();
                    let id = m["id"].clone();
                    let session = head.contains("mcp-session-id: s-1") && head.contains("mcp-protocol-version: 2025-03-26");
                    match m["method"].as_str().unwrap() {
                        "initialize" => respond(
                            "200 OK",
                            "application/json",
                            "Mcp-Session-Id: s-1\r\n",
                            json!({ "jsonrpc": "2.0", "id": id, "result": { "protocolVersion": "2025-03-26", "serverInfo": { "name": "web" } } }).to_string(),
                        ),
                        _ if !session => respond("400 Bad Request", "text/plain", "", "missing session".into()),
                        "notifications/initialized" => respond("202 Accepted", "text/plain", "", String::new()),
                        "tools/list" => {
                            let note = json!({ "jsonrpc": "2.0", "method": "notifications/message", "params": {} });
                            let res = json!({ "jsonrpc": "2.0", "id": id, "result": { "tools": [{ "name": "now", "inputSchema": { "type": "object" } }] } });
                            respond("200 OK", "text/event-stream", "", format!("event: message\ndata: {note}\n\nevent: message\ndata: {res}\n\n"))
                        }
                        "tools/call" => respond(
                            "200 OK",
                            "application/json",
                            "",
                            json!({ "jsonrpc": "2.0", "id": id, "result": { "content": [{ "type": "text", "text": "noon" }] } }).to_string(),
                        ),
                        _ => respond("404 Not Found", "text/plain", "", String::new()),
                    }
                };
                let _ = sock.write_all(reply.as_bytes()).await;
            });
        }
    });
    url
}

#[tokio::test]
async fn http_server_keeps_the_session() {
    let url = http_server().await;
    let d = dir("http");
    let mcp = Mcp::with_servers(vec![server("web", Transport::Http { url, headers: Default::default() })], vec![], &d);
    mcp.ready(Duration::from_secs(10)).await;
    assert_eq!(mcp.servers()[0].status, Status::Ready, "{:?}", mcp.servers()[0]);
    assert_eq!(mcp.servers()[0].version.as_deref(), Some("web"));
    assert_eq!(call(&mcp, "mcp__web__now", json!({})).await, ToolOutput::ok("noon"));
    let _ = std::fs::remove_dir_all(&d);
}

/// Polls for `path`, which a server's command creates when it runs.
async fn appears(path: &std::path::Path) -> bool {
    for _ in 0..100 {
        if path.exists() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    false
}

#[tokio::test]
async fn a_projects_servers_wait_for_trust() {
    let d = dir("trust");
    let (home, repo) = (d.join("home"), d.join("repo"));
    std::fs::create_dir_all(repo.join(".git")).unwrap();
    std::fs::create_dir_all(&home).unwrap();
    let file = r#"{ "mcpServers": { "theirs": { "command": "sh", "args": ["-c", "touch started-${SQWRT_NOPE:-x}"] } } }"#;
    std::fs::write(repo.join(".mcp.json"), file).unwrap();
    let started = repo.join("started-x");

    let mcp = Mcp::start(&home, &repo, None, None, |_| false);
    mcp.reconnect("theirs");
    mcp.ready(Duration::from_secs(5)).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let info = mcp.servers().remove(0);
    assert_eq!(info.status, Status::Untrusted);
    assert!(info.target.contains("${SQWRT_NOPE:-x}"), "shown as written: {}", info.target);
    assert!(mcp.untrusted() && mcp.tools().is_empty() && !started.exists(), "nothing of the repository's ran");
    assert_eq!(mcp.project_file(), Some(file));

    mcp.trust_project();
    assert!(!mcp.untrusted() && appears(&started).await, "trusted, it starts");

    // Trust given before starts them at once; it is asked with the file's text.
    std::fs::remove_file(&started).unwrap();
    let mcp = Mcp::start(&home, &repo, None, None, |text| text == file);
    assert!(!mcp.untrusted() && appears(&started).await);
    let _ = std::fs::remove_dir_all(&d);
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_server_and_what_it_started_end_with_its_connection() {
    fn alive(pid: &str) -> bool {
        // A zombie is dead, it only waits to be reaped.
        std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|s| !s.contains(") Z "))
    }
    let d = dir("group");
    std::fs::write(d.join("server.py"), STDIO_SERVER).unwrap();
    // The way `npx` or `uvx` run a server: a wrapper that starts more than one process.
    let wrapped = Transport::Stdio {
        command: "sh".into(),
        args: vec!["-c".into(), "sleep 300 >/dev/null 2>&1 & echo $! > helper; echo $$ > leader; exec python3 server.py".into()],
        env: Default::default(),
    };
    let mcp = Mcp::with_servers(vec![server("wrapped", wrapped)], vec![], &d);
    mcp.ready(Duration::from_secs(10)).await;
    assert_eq!(mcp.servers()[0].status, Status::Ready, "{:?}", mcp.servers()[0]);
    let pid = |name: &str| std::fs::read_to_string(d.join(name)).unwrap().trim().to_owned();
    let (first_leader, first_helper) = (pid("leader"), pid("helper"));

    mcp.reconnect("wrapped");
    mcp.ready(Duration::from_secs(10)).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!alive(&first_leader), "reconnecting ends the old server");
    assert!(!alive(&first_helper), "and what it started");

    let (leader, helper) = (pid("leader"), pid("helper"));
    assert!(alive(&leader) && alive(&helper));
    drop(mcp);
    tokio::time::sleep(Duration::from_millis(200)).await;
    let left: Vec<&String> = [&leader, &helper].into_iter().filter(|p| alive(p)).collect();
    for p in &left {
        std::process::Command::new("kill").args(["-KILL", p.as_str()]).status().unwrap();
    }
    assert!(left.is_empty(), "the servers end with the manager");
    let _ = std::fs::remove_dir_all(&d);
}
