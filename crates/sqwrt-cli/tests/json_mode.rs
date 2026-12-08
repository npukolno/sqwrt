//! `sqwrt --json "prompt"`: JSON Lines on stdout, a result object at the
//! end, the exit status of the turn; and `--continue`/`--resume`, which
//! carry a saved session on.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use serde_json::{Value, json};
use sqwrt_providers::{Config, Credentials, ModelInfo, Price, Protocol, ProviderConfig, Secret, Store, Strategy};

/// An OpenAI-compatible server: `ls` has `a.txt` read first; `zz-refuse-zz`
/// gets a 400; a conversation that already holds `first question`
/// answers `remembered`; anything else `done`. Every answer but the title's
/// counts its tokens.
fn model() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let say = |t: &str| json!({ "choices": [{ "delta": { "content": t }, "finish_reason": "stop" }] });
    let usage = json!({ "choices": [], "usage": { "prompt_tokens": 1000, "completion_tokens": 10 } });
    let arguments = json!({ "path": "a.txt" }).to_string();
    let call = json!({ "index": 0, "id": "c1", "function": { "name": "read_file", "arguments": arguments } });
    let read = json!({ "choices": [{ "delta": { "content": "Let me look. ", "tool_calls": [call] }, "finish_reason": "tool_calls" }] });
    std::thread::spawn(move || {
        for sock in listener.incoming() {
            let Ok(mut sock) = sock else { return };
            let (mut seen, mut buf) = (Vec::new(), [0u8; 4096]);
            let request = loop {
                let text = String::from_utf8_lossy(&seen).into_owned();
                if let Some((head, rest)) = text.split_once("\r\n\r\n") {
                    let length = head.lines().find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:")?.trim().parse().ok());
                    if rest.len() >= length.unwrap_or(0) {
                        break text;
                    }
                }
                match sock.read(&mut buf) {
                    Ok(n) if n > 0 => seen.extend_from_slice(&buf[..n]),
                    _ => break text,
                }
            };
            let reply = if request.contains("Name the conversation") {
                Some(say("A title"))
            } else if request.contains("zz-refuse-zz") {
                None
            } else if request.contains("\"ls\"") && !request.contains("\"role\":\"tool\"") {
                Some(read.clone())
            } else if request.contains("first question") && request.contains("second question") {
                Some(say("remembered"))
            } else {
                Some(say("done"))
            };
            // The title's answer counts nothing, so that only the turn's do.
            let counted = if request.contains("Name the conversation") { String::new() } else { format!("data: {usage}\n\n") };
            let answer = match reply {
                Some(chunk) => {
                    let body = format!("data: {chunk}\n\n{counted}data: [DONE]\n\n");
                    format!("HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len())
                }
                None => {
                    let body = r#"{"error":{"message":"no such thing","type":"invalid_request_error"}}"#;
                    format!("HTTP/1.1 400 Bad Request\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len())
                }
            };
            let _ = sock.write_all(answer.as_bytes());
        }
    });
    url
}

struct Setup {
    dir: PathBuf,
    home: PathBuf,
    project: PathBuf,
}

impl Setup {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("sqwrt-json-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (home, project) = (dir.join("home"), dir.join("project"));
        std::fs::create_dir_all(project.join(".git")).unwrap();
        std::fs::write(project.join("a.txt"), "hello").unwrap();
        let store = Store::at(home.clone());
        // A dollar per million tokens either way.
        let price = Price { prompt: 1e-6, completion: 1e-6, ..Default::default() };
        let provider = ProviderConfig {
            id: "p".into(),
            protocol: Protocol::OpenAi,
            base_url: model(),
            strategy: Strategy::FillFirst,
            accounts: vec!["a".into()],
            models: vec![ModelInfo { id: "m".into(), price: Some(price), ..Default::default() }],
        };
        store.save_config(&Config { providers: vec![provider], ..Default::default() }).unwrap();
        let mut creds = Credentials::default();
        creds.set("p", "a", Secret::ApiKey { key: "sk-test-0123456789abcd".into() });
        store.save_credentials(&creds).unwrap();
        Self { dir, home, project }
    }

    fn run(&self, args: &[&str]) -> Output {
        sqwrt(&self.home, &self.project, args)
    }
}

impl Drop for Setup {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn sqwrt(home: &Path, project: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_sqwrt"))
        .args(["-m", "p/m"])
        .args(args)
        .env("SQWRT_HOME", home)
        .env("SQWRT_LANG", "en")
        .env_remove("SQWRT_LOG")
        .current_dir(project)
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

/// Every line of stdout, each of which must be JSON.
fn lines(out: &Output) -> Vec<Value> {
    let said = String::from_utf8_lossy(&out.stdout);
    said.lines().map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("not JSON ({e}): {l:?}\nall of stdout:\n{said}"))).collect()
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[test]
fn json_lines_end_with_the_result_of_the_turn() {
    let s = Setup::new("ok");
    let out = s.run(&["--json", "ls"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let lines = lines(&out);
    let (result, events) = lines.split_last().expect("some lines");
    let main = events[0]["session"].as_str().expect("a session id").to_owned();
    assert_eq!(events[0]["type"], "session_started", "{events:#?}");
    let kinds: Vec<&str> = events.iter().filter(|e| e["session"] == main.as_str()).map(|e| e["type"].as_str().unwrap()).collect();
    for kind in ["text_delta", "tool_call_begin", "tool_call_end", "tokens", "turn_complete"] {
        assert!(kinds.contains(&kind), "{kind} in {kinds:?}");
    }
    assert_eq!(kinds.last(), Some(&"turn_complete"));
    let call = events.iter().find(|e| e["type"] == "tool_call_begin").unwrap();
    assert_eq!((call["tool"].as_str(), call["input"]["path"].as_str()), (Some("read_file"), Some("a.txt")));

    assert_eq!(result["type"], "result");
    assert_eq!(result["session"], main.as_str());
    assert_eq!(result["finished"], true);
    assert_eq!(result["text"], "done", "what came after the last call, not `Let me look.`");
    assert_eq!((result["usage"]["input"].as_u64(), result["usage"]["output"].as_u64()), (Some(2000), Some(20)), "{result}");
    let cost = result["usage"]["cost_usd"].as_f64().expect("the model has a price");
    assert!((cost - 0.00202).abs() < 1e-9, "{cost}");
    assert!(result["duration_ms"].is_u64());
    assert!(result.get("reason").is_none());
    // The calls are in the lines; stderr does not tell them again.
    assert!(!stderr(&out).contains("● read_file"), "{}", stderr(&out));
}

#[test]
fn a_turn_that_fails_fails_the_command_and_says_why() {
    let s = Setup::new("fail");
    let out = s.run(&["--json", "zz-refuse-zz"]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    let lines = lines(&out);
    let result = lines.last().unwrap();
    assert_eq!((result["type"].as_str(), result["finished"].as_bool()), (Some("result"), Some(false)), "{result}");
    assert!(result["reason"].as_str().unwrap().contains("no such thing"), "{result}");
    assert!(lines.iter().any(|l| l["type"] == "turn_aborted"));

    // Without --json the same failure is text, and the same status.
    let out = s.run(&["zz-refuse-zz"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stdout.is_empty(), "{:?}", String::from_utf8_lossy(&out.stdout));
    assert!(stderr(&out).contains("[aborted: "), "{}", stderr(&out));
}

#[test]
fn a_session_goes_on_with_continue_and_resume() {
    let s = Setup::new("resume");
    let first = s.run(&["first question"]);
    assert!(first.status.success(), "{}", stderr(&first));
    let told = stderr(&first);
    let id = told.lines().find_map(|l| l.strip_prefix("session ")).unwrap_or_else(|| panic!("no session line in\n{told}")).trim().to_owned();
    assert_eq!(String::from_utf8_lossy(&first.stdout), "done\n");

    let more = s.run(&["--json", "-c", "second question"]);
    assert!(more.status.success(), "{}", stderr(&more));
    let result = lines(&more).pop().unwrap();
    assert_eq!((result["session"].as_str(), result["text"].as_str()), (Some(id.as_str()), Some("remembered")), "{result}");

    // By the start of its id, as well.
    let again = s.run(&["--json", "--resume", &id[..8], "second question"]);
    assert_eq!(lines(&again).pop().unwrap()["text"], "remembered", "{}", stderr(&again));

    let none = s.run(&["--resume", "ffffffff", "hi"]);
    assert_eq!(none.status.code(), Some(1));
    assert!(stderr(&none).contains("no session `ffffffff` in this folder"), "{}", stderr(&none));
    let elsewhere = s.dir.join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    let out = sqwrt(&s.home, &elsewhere, &["-c", "hi"]);
    assert!(stderr(&out).contains("no session to continue in this folder"), "{}", stderr(&out));
}
