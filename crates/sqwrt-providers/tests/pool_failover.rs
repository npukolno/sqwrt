//! End-to-end over real HTTP: a fake OpenAI-compatible server that
//! rate-limits one key and streams a tool call for the other.

use std::sync::{Arc, Mutex};

use futures::StreamExt;
use sqwrt_llm::{Message, Provider, Request, StopReason, StreamEvent};
use sqwrt_providers::{Credentials, Pool, Protocol, ProviderConfig, Secret, Strategy, discover};
use serde_json::json;

mod common;

const SSE: &str = concat!(
    "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hi \"}}]}\n\n",
    "data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"c1\",\"type\":\"function\",\"function\":{\"name\":\"bash\",\"arguments\":\"{\\\"comm\"}}]}}]}\n\n",
    "data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"and\\\":\\\"ls\\\"}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n",
    "data: [DONE]\n\n",
);

/// Records which key each request used.
fn fake_server(seen: Arc<Mutex<Vec<String>>>) -> String {
    common::serve(move |r| {
        let key = r.header("authorization").strip_prefix("Bearer ").unwrap_or("").to_owned();
        seen.lock().unwrap().push(format!("{} {key}", r.target));
        match (r.target.as_str(), key.as_str()) {
            ("/v1/models", "good" | "limited") => common::json(200, json!({ "data": [{ "id": "m1" }, { "id": "m2" }] })),
            ("/v1/chat/completions", "limited") => common::reply(429, "text/plain", "slow").header("retry-after", "30"),
            ("/v1/chat/completions", "good") => common::sse(SSE),
            _ => common::reply(404, "text/plain", ""),
        }
    })
}

#[tokio::test]
async fn discovers_base_url_and_fails_over_past_rate_limited_key() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let base = fake_server(seen.clone());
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
        messages: vec![Message::user_text("go")].into(),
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
