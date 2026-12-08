//! `sqwrt "prompt"` writes the answer alone on stdout, and what happens on
//! the way (calls, an account taking over) on stderr.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::{Command, Stdio};

use sqwrt_providers::{Config, Credentials, ModelInfo, Protocol, ProviderConfig, Secret, Store, Strategy};

/// An OpenAI-compatible server that has `a.txt` read, then answers `done`;
/// account `a` is rate-limited by then.
fn model() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let say = |t: &str| serde_json::json!({ "choices": [{ "delta": { "content": t }, "finish_reason": "stop" }] });
    let arguments = serde_json::json!({ "path": "a.txt" }).to_string();
    let call = serde_json::json!({ "index": 0, "id": "c1", "function": { "name": "read_file", "arguments": arguments } });
    let read = serde_json::json!({ "choices": [{ "delta": { "tool_calls": [call] }, "finish_reason": "tool_calls" }] });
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
                Some(say("Reading a file"))
            } else if !request.contains("\"role\":\"tool\"") {
                Some(read.clone())
            } else if request.contains("sk-test-a") {
                None
            } else {
                Some(say("done"))
            };
            let answer = match reply {
                Some(chunk) => {
                    let body = format!("data: {chunk}\n\ndata: [DONE]\n\n");
                    format!("HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len())
                }
                None => "HTTP/1.1 429 Too Many Requests\r\ncontent-length: 4\r\nconnection: close\r\n\r\nslow".to_owned(),
            };
            let _ = sock.write_all(answer.as_bytes());
        }
    });
    url
}

#[test]
fn the_answer_goes_to_stdout_and_the_rest_to_stderr() {
    let dir = std::env::temp_dir().join(format!("sqwrt-line-mode-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let (home, project) = (dir.join("home"), dir.join("project"));
    std::fs::create_dir_all(project.join(".git")).unwrap();
    std::fs::write(project.join("a.txt"), "hello").unwrap();
    let store = Store::at(home.clone());
    let provider = ProviderConfig {
        id: "p".into(),
        protocol: Protocol::OpenAi,
        base_url: model(),
        strategy: Strategy::FillFirst,
        accounts: vec!["a".into(), "b".into()],
        models: vec![ModelInfo { id: "m".into(), ..Default::default() }],
    };
    store.save_config(&Config { providers: vec![provider], ..Default::default() }).unwrap();
    let mut creds = Credentials::default();
    creds.set("p", "a", Secret::ApiKey { key: "sk-test-a-0123456789abcd".into() });
    creds.set("p", "b", Secret::ApiKey { key: "sk-test-b-0123456789abcd".into() });
    store.save_credentials(&creds).unwrap();

    let out = Command::new(env!("CARGO_BIN_EXE_sqwrt"))
        .args(["-m", "p/m", "what is in a.txt"])
        .env("SQWRT_HOME", &home)
        .current_dir(&project)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let (said, told) = (String::from_utf8_lossy(&out.stdout).into_owned(), String::from_utf8_lossy(&out.stderr).into_owned());
    let _ = std::fs::remove_dir_all(&dir);
    assert!(out.status.success(), "{told}");
    assert_eq!(said, "done\n", "the answer alone; stderr has:\n{told}");
    assert!(told.contains("● read_file a.txt"), "{told}");
    assert!(told.contains("[account b answers now]"), "{told}");
}
