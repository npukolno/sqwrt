//! Asked to stop while a command runs, sqwrt takes the command along. The
//! command is in a process group of its own, so a closing terminal's signals
//! do not reach it by themselves.
#![cfg(target_os = "linux")]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use sqwrt_providers::{Config, Credentials, ModelInfo, Protocol, ProviderConfig, Secret, Store, Strategy};

/// An OpenAI-compatible server whose every answer is one `bash` call.
fn model_that_runs(command: &str) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let arguments = serde_json::json!({ "command": command }).to_string();
    let call = serde_json::json!({ "index": 0, "id": "c1", "function": { "name": "bash", "arguments": arguments } });
    let chunk = serde_json::json!({ "choices": [{ "delta": { "tool_calls": [call] }, "finish_reason": "tool_calls" }] });
    let body = format!("data: {chunk}\n\ndata: [DONE]\n\n");
    std::thread::spawn(move || {
        for sock in listener.incoming() {
            let Ok(mut sock) = sock else { return };
            // The whole request, so the answer is not cut short by unread data.
            let (mut seen, mut buf) = (Vec::new(), [0u8; 4096]);
            loop {
                let text = String::from_utf8_lossy(&seen).to_ascii_lowercase();
                if let Some((head, rest)) = text.split_once("\r\n\r\n") {
                    let length = head.lines().find_map(|l| l.strip_prefix("content-length:")?.trim().parse().ok());
                    if rest.len() >= length.unwrap_or(0) {
                        break;
                    }
                }
                match sock.read(&mut buf) {
                    Ok(n) if n > 0 => seen.extend_from_slice(&buf[..n]),
                    _ => break,
                }
            }
            let head = format!("HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n", body.len());
            let _ = sock.write_all(format!("{head}{body}").as_bytes());
        }
    });
    url
}

fn alive(pid: &str) -> bool {
    // A zombie is dead, it only waits to be reaped.
    std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|s| !s.contains(") Z "))
}

fn within(limit: Duration, mut done: impl FnMut() -> bool) -> bool {
    let start = Instant::now();
    while start.elapsed() < limit {
        if done() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    false
}

fn signal(name: &str, pid: &str) {
    Command::new("kill").args([name, pid]).status().unwrap();
}

/// Run `sqwrt "go"` against a model that starts a long command, send it
/// `signal_name` once the command runs, and say whether the command's own
/// child went with it.
fn child_is_stopped_by(signal_name: &str, dir: &Path) -> bool {
    let _ = std::fs::remove_dir_all(dir);
    let (home, project) = (dir.join("home"), dir.join("project"));
    std::fs::create_dir_all(project.join(".git")).unwrap();
    let store = Store::at(home.clone());
    let provider = ProviderConfig {
        id: "p".into(),
        protocol: Protocol::OpenAi,
        base_url: model_that_runs("sleep 300 & echo $! > pid; wait"),
        strategy: Strategy::FillFirst,
        accounts: vec!["a".into()],
        models: vec![ModelInfo { id: "m".into(), ..Default::default() }],
    };
    store.save_config(&Config { providers: vec![provider], ..Default::default() }).unwrap();
    let mut creds = Credentials::default();
    creds.set("p", "a", Secret::ApiKey { key: "sk-test-0123456789abcd".into() });
    store.save_credentials(&creds).unwrap();

    let log = std::fs::File::create(dir.join("stderr.log")).unwrap();
    let mut sqwrt = Command::new(env!("CARGO_BIN_EXE_sqwrt"))
        .args(["--yolo", "-m", "p/m", "go"])
        .env("SQWRT_HOME", &home)
        .current_dir(&project)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(log)
        .spawn()
        .unwrap();
    let pid_file = project.join("pid");
    let started = within(Duration::from_secs(30), || std::fs::read_to_string(&pid_file).is_ok_and(|p| p.ends_with('\n')));
    let said = std::fs::read_to_string(dir.join("stderr.log")).unwrap_or_default();
    assert!(started, "the command never ran:\n{said}");
    let child = std::fs::read_to_string(&pid_file).unwrap().trim().to_owned();
    assert!(alive(&child));

    if signal_name == "stop" {
        // What a key bound in the compositor would run.
        let stop = Command::new(env!("CARGO_BIN_EXE_sqwrt")).arg("stop").env("SQWRT_HOME", &home).output().unwrap();
        assert!(String::from_utf8_lossy(&stop.stderr).contains("interrupted 1 sqwrt"), "{stop:?}");
    } else {
        signal(signal_name, &sqwrt.id().to_string());
    }
    let exited = within(Duration::from_secs(10), || sqwrt.try_wait().unwrap().is_some());
    let stopped = within(Duration::from_secs(2), || !alive(&child));
    if !exited {
        let _ = sqwrt.kill();
    }
    if !stopped {
        signal("-KILL", &child);
    }
    let _ = std::fs::remove_dir_all(dir);
    assert!(exited, "sqwrt did not exit on {signal_name}");
    stopped
}

#[test]
fn a_running_command_ends_with_sqwrt() {
    let dir = std::env::temp_dir().join(format!("sqwrt-signals-{}", std::process::id()));
    assert!(child_is_stopped_by("-TERM", &dir.join("term")), "SIGTERM left the command's child running");
    assert!(child_is_stopped_by("-HUP", &dir.join("hup")), "a closed terminal left the command's child running");
    assert!(child_is_stopped_by("stop", &dir.join("stop")), "`sqwrt stop` did not interrupt the command");
    let _ = std::fs::remove_dir_all(&dir);
}
