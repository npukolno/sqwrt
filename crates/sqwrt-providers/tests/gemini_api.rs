//! Gemini's own API with an AI Studio key, against a fake: the key goes in
//! its header, the model list is paged, and the answer streams bare.

use std::sync::{Arc, Mutex};

use futures::StreamExt;
use sqwrt_llm::{Message, Provider, Request, StopReason, StreamEvent};
use sqwrt_providers::{Credentials, Pool, Protocol, ProviderConfig, Secret, Strategy, discover};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const SSE: &str = concat!(
    "data: {\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"text\":\"weighing it\",\"thought\":true}]}}]}\n\n",
    "data: {\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"text\":\"hi\"}]},\"finishReason\":\"STOP\"}],",
    "\"usageMetadata\":{\"promptTokenCount\":7,\"candidatesTokenCount\":1}}\n\n",
);

async fn server(seen: Arc<Mutex<Vec<(String, String, String)>>>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1beta", listener.local_addr().unwrap());
    tokio::spawn(async move {
        loop {
            let (mut sock, _) = listener.accept().await.unwrap();
            let seen = seen.clone();
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut chunk = [0u8; 8192];
                let (head, body) = loop {
                    let n = sock.read(&mut chunk).await.unwrap();
                    buf.extend_from_slice(&chunk[..n]);
                    let text = String::from_utf8_lossy(&buf).into_owned();
                    if let Some((head, body)) = text.split_once("\r\n\r\n") {
                        let len = head.lines().find_map(|l| l.to_lowercase().strip_prefix("content-length: ").map(|v| v.trim().parse::<usize>().unwrap())).unwrap_or(0);
                        if body.len() >= len || n == 0 {
                            break (head.to_owned(), body.to_owned());
                        }
                    }
                };
                let target = head.split_whitespace().nth(1).unwrap_or_default().to_owned();
                let key = head.lines().find_map(|l| l.to_lowercase().strip_prefix("x-goog-api-key: ").map(str::to_owned)).unwrap_or_default();
                seen.lock().unwrap().push((target.clone(), key.clone(), body));
                let (kind, reply) = match (target.as_str(), key.as_str()) {
                    (_, k) if k != "aiza-key" => ("application/json", r#"{"error":{"code":400,"status":"INVALID_ARGUMENT","message":"API key not valid."}}"#.to_owned()),
                    ("/v1beta/models?pageSize=1000", _) => ("application/json", r#"{"models":[{"name":"models/gemini-3-pro","supportedGenerationMethods":["generateContent"]}],"nextPageToken":"p2"}"#.to_owned()),
                    ("/v1beta/models?pageSize=1000&pageToken=p2", _) => ("application/json", r#"{"models":[{"name":"models/gemini-3-flash","supportedGenerationMethods":["generateContent"]}]}"#.to_owned()),
                    ("/v1beta/models/gemini-3-pro:streamGenerateContent?alt=sse", _) => ("text/event-stream", SSE.to_owned()),
                    _ => ("application/json", "{}".to_owned()),
                };
                let status = if key == "aiza-key" { "200 OK" } else { "400 Bad Request" };
                let resp = format!("HTTP/1.1 {status}\r\ncontent-type: {kind}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{reply}", reply.len());
                sock.write_all(resp.as_bytes()).await.unwrap();
                sock.shutdown().await.ok();
            });
        }
    });
    base
}

#[tokio::test]
async fn an_ai_studio_key_lists_every_page_and_streams_thoughts_and_text() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let base = server(seen.clone()).await;
    let http = reqwest::Client::new();

    // Tried after the protocols that most servers speak; Google's own URL
    // is tried as Gemini first.
    let found = discover(&http, &base, "aiza-key", None).await.unwrap();
    assert_eq!(found.protocol, Protocol::Gemini);
    assert_eq!(found.models.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), ["gemini-3-flash", "gemini-3-pro"]);
    assert!(discover(&http, &base, "wrong", Some(Protocol::Gemini)).await.is_err());

    let mut creds = Credentials::default();
    creds.set("google", "default", Secret::ApiKey { key: "aiza-key".into() });
    let config = ProviderConfig {
        id: "google".into(),
        protocol: Protocol::Gemini,
        base_url: base,
        strategy: Strategy::FillFirst,
        accounts: vec!["default".into()],
        models: vec![],
    };
    let pool = Pool::new(http, &config, &creds).unwrap();
    let req = Request {
        model: "gemini-3-pro".into(),
        system: Some("be brief".into()),
        messages: vec![Message::user_text("hi")],
        tools: vec![],
        max_tokens: 100,
        effort: Some(sqwrt_llm::Effort::High),
        cache_key: None,
        web_search: false,
    };
    let events: Vec<StreamEvent> = pool.stream(req).map(|e| e.unwrap()).collect().await;
    assert!(events.contains(&StreamEvent::ReasoningDelta("weighing it".into())), "{events:?}");
    assert!(events.contains(&StreamEvent::TextDelta("hi".into())));
    assert!(events.iter().any(|e| matches!(e, StreamEvent::Usage(t) if t.input == 7)));
    assert!(events.contains(&StreamEvent::Done { stop: StopReason::EndTurn }));

    let sent = seen.lock().unwrap().iter().find(|(t, ..)| t.contains("streamGenerateContent")).cloned().unwrap();
    let body: serde_json::Value = serde_json::from_str(&sent.2).unwrap();
    assert_eq!(body["systemInstruction"]["parts"][0]["text"], "be brief");
    assert!(body.get("project").is_none(), "the body goes as it is");
}
