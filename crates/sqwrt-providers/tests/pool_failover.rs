//! End-to-end over real HTTP: a fake OpenAI-compatible server that
//! rate-limits one key and streams a tool call for the other.

use std::sync::{Arc, Mutex};

use futures::StreamExt;
use sqwrt_llm::{Message, Provider, Request, StopReason, StreamEvent};
use sqwrt_providers::{Credentials, Pool, Protocol, ProviderConfig, Secret, Strategy, discover};
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const SSE: &str = concat!(
    "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hi \"}}]}\n\n",
    "data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"c1\",\"type\":\"function\",\"function\":{\"name\":\"bash\",\"arguments\":\"{\\\"comm\"}}]}}]}\n\n",
    "data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"and\\\":\\\"ls\\\"}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n",
    "data: [DONE]\n\n",
);

/// Serves until dropped. Records which key each request used.
async fn fake_server(seen: Arc<Mutex<Vec<String>>>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let (mut sock, _) = listener.accept().await.unwrap();
            let seen = seen.clone();
            tokio::spawn(async move {
                let req = read_request(&mut sock).await;
                let key = req
                    .lines()
                    .find_map(|l| l.strip_prefix("authorization: Bearer "))
                    .unwrap_or("")
                    .to_owned();
                let path = req.split_whitespace().nth(1).unwrap_or("").to_owned();
                seen.lock().unwrap().push(format!("{path} {key}"));

                let resp = match (path.as_str(), key.as_str()) {
                    ("/v1/models", "good" | "limited") => {
                        let body = r#"{"data":[{"id":"m1"},{"id":"m2"}]}"#;
                        format!("HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{body}", body.len())
                    }
                    ("/v1/chat/completions", "limited") => {
                        "HTTP/1.1 429 Too Many Requests\r\nretry-after: 30\r\ncontent-length: 4\r\n\r\nslow".to_owned()
                    }
                    ("/v1/chat/completions", "good") => format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\n\r\n{SSE}",
                        SSE.len()
                    ),
                    _ => "HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\n\r\n".to_owned(),
                };
                sock.write_all(resp.as_bytes()).await.unwrap();
                sock.shutdown().await.ok();
            });
        }
    });
    format!("http://{addr}")
}

async fn read_request(sock: &mut tokio::net::TcpStream) -> String {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let n = sock.read(&mut chunk).await.unwrap();
        buf.extend_from_slice(&chunk[..n]);
        let text = String::from_utf8_lossy(&buf).to_lowercase();
        if let Some(end) = text.find("\r\n\r\n") {
            let len = text
                .lines()
                .find_map(|l| l.strip_prefix("content-length: "))
                .and_then(|v| v.trim().parse::<usize>().ok())
                .unwrap_or(0);
            if buf.len() >= end + 4 + len || n == 0 {
                // Keys are case-sensitive; only header names were lowercased for matching.
                let raw = String::from_utf8_lossy(&buf).into_owned();
                return raw
                    .lines()
                    .map(|l| match l.split_once(": ") {
                        Some((k, v)) => format!("{}: {v}", k.to_lowercase()),
                        None => l.to_owned(),
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
            }
        }
        if n == 0 {
            return String::from_utf8_lossy(&buf).into_owned();
        }
    }
}

#[tokio::test]
async fn discovers_base_url_and_fails_over_past_rate_limited_key() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let base = fake_server(seen.clone()).await;
    let client = reqwest::Client::new();

    // Given the bare host, discovery finds /v1 and the protocol.
    let found = discover(&client, &base, "good", None).await.unwrap();
    assert_eq!(found.protocol, Protocol::OpenAi);
    assert_eq!(found.base_url, format!("{base}/v1"));
    assert_eq!(found.models.len(), 2);

    let config = ProviderConfig {
        id: "fake".into(),
        protocol: found.protocol,
        base_url: found.base_url,
        strategy: Strategy::FillFirst,
        accounts: vec!["a".into(), "b".into()],
        models: found.models,
    };
    let mut creds = Credentials::default();
    creds.set("fake", "a", Secret::ApiKey { key: "limited".into() });
    creds.set("fake", "b", Secret::ApiKey { key: "good".into() });
    let pool = Pool::new(client, &config, &creds).unwrap();

    let request = Request {
        model: "m1".into(),
        system: None,
        messages: vec![Message::user_text("go")],
        tools: vec![],
        max_tokens: 100,
        effort: None,
        cache_key: None,
        web_search: false,
    };
    let events: Vec<StreamEvent> =
        pool.stream(request.clone()).map(|e| e.unwrap()).collect().await;
    assert_eq!(
        events,
        vec![
            // The rate-limited key was passed over; the pool says which answered.
            StreamEvent::Account("b".into()),
            StreamEvent::TextDelta("hi ".into()),
            StreamEvent::ToolUse { id: "c1".into(), name: "bash".into(), input: json!({"command": "ls"}) },
            StreamEvent::Done { stop: StopReason::ToolUse },
        ]
    );

    // Account `a` is now cooling down, so the next request goes straight to `b`.
    seen.lock().unwrap().clear();
    let _: Vec<_> = pool.stream(request).collect().await;
    assert_eq!(*seen.lock().unwrap(), ["/v1/chat/completions good"]);
}
