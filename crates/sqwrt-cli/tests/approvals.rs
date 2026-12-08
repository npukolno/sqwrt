//! `sqwrt "prompt"` with nobody at stdin: a call that needs a yes is
//! denied, and sqwrt says why instead of seeming to hear a no.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::{Command, Stdio};

use sqwrt_providers::{Config, Credentials, ModelInfo, Protocol, ProviderConfig, Secret, Store, Strategy};

/// An OpenAI-compatible server that asks to run `touch ran`, and is done
/// once it hears how that went.
fn model() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let arguments = serde_json::json!({ "command": "touch ran" }).to_string();
    let call = serde_json::json!({ "index": 0, "id": "c1", "function": { "name": "bash", "arguments": arguments } });
    let ask = serde_json::json!({ "choices": [{ "delta": { "tool_calls": [call] }, "finish_reason": "tool_calls" }] });
    let done = serde_json::json!({ "choices": [{ "delta": { "content": "stopped" }, "finish_reason": "stop" }] });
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
            let chunk = if request.contains("\"role\":\"tool\"") { &done } else { &ask };
            let body = format!("data: {chunk}\n\ndata: [DONE]\n\n");
            let head = format!("HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n", body.len());
            let _ = sock.write_all(format!("{head}{body}").as_bytes());
        }
    });
    url
}

#[test]
fn a_call_asked_about_with_stdin_closed_is_denied_and_said_so() {
    let dir = std::env::temp_dir().join(format!("sqwrt-approvals-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let (home, project) = (dir.join("home"), dir.join("project"));
    std::fs::create_dir_all(project.join(".git")).unwrap();
    let store = Store::at(home.clone());
    let provider = ProviderConfig {
        id: "p".into(),
        protocol: Protocol::OpenAi,
        base_url: model(),
        strategy: Strategy::FillFirst,
        accounts: vec!["a".into()],
        models: vec![ModelInfo { id: "m".into(), ..Default::default() }],
    };
    store.save_config(&Config { providers: vec![provider], ..Default::default() }).unwrap();
    let mut creds = Credentials::default();
    creds.set("p", "a", Secret::ApiKey { key: "sk-test-0123456789abcd".into() });
    store.save_credentials(&creds).unwrap();

    let out = Command::new(env!("CARGO_BIN_EXE_sqwrt"))
        .args(["-m", "p/m", "go"])
        .env("SQWRT_HOME", &home)
        .current_dir(&project)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&out.stderr).into_owned();
    let ran = project.join("ran").exists();
    let _ = std::fs::remove_dir_all(&dir);
    assert!(out.status.success(), "{said}");
    assert!(said.contains("? allow bash? touch ran") && said.contains("stdin is closed"), "{said}");
    assert!(!ran, "a call nobody allowed ran");
}
