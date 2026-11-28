//! A pool of signed-in ChatGPT accounts against a fake auth and Responses
//! server: renewal, saving the rotated token, the plan request shape, and
//! stopping (not rotating) at a usage limit.

use std::sync::{Arc, Mutex};

use futures::StreamExt;
use serde_json::{Value, json};
use sqwrt_llm::{Message, Provider, Request, StopReason, StreamEvent, ToolSpec};
use sqwrt_providers::chatgpt::{self, PlanToken};
use sqwrt_providers::{Credentials, Pool, Protocol, ProviderConfig, Secret, Store, Strategy};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const SSE: &str = concat!(
    "event: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"on it\"}\n\n",
    "data: {\"type\":\"response.output_item.added\",\"output_index\":1,\"item\":{\"type\":\"function_call\",\"id\":\"fc_1\",\"call_id\":\"call_1\",\"name\":\"bash\",\"namespace\":\"sqwrt\",\"arguments\":\"\"}}\n\n",
    "data: {\"type\":\"response.function_call_arguments.delta\",\"item_id\":\"fc_1\",\"delta\":\"{\\\"command\\\":\"}\n\n",
    "data: {\"type\":\"response.function_call_arguments.delta\",\"item_id\":\"fc_1\",\"delta\":\"\\\"ls\\\"}\"}\n\n",
    "data: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\",\"usage\":{\"input_tokens\":12,\"output_tokens\":3}}}\n\n",
);

struct Seen {
    requests: Vec<(String, String, String)>,
}

async fn server(seen: Arc<Mutex<Seen>>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let (mut sock, _) = listener.accept().await.unwrap();
            let seen = seen.clone();
            tokio::spawn(async move {
                let (path, auth, body) = read(&mut sock).await;
                seen.lock().unwrap().requests.push((path.clone(), auth.clone(), body.clone()));
                let json_resp = |status: &str, v: Value| {
                    let b = v.to_string();
                    format!("HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{b}", b.len())
                };
                let resp = match (path.as_str(), auth.as_str()) {
                    ("/api/accounts/oauth/token", _) if body.contains("refresh_token=old-refresh") => json_resp(
                        "200 OK",
                        json!({ "access_token": "fresh", "refresh_token": "new-refresh", "expires_in": 3600, "scope": "openid chatgpt.tokens.use.direct" }),
                    ),
                    ("/api/accounts/oauth/token", _) => json_resp("400 Bad Request", json!({ "error": "refresh_token_reused" })),
                    ("/v1/responses", "Bearer fresh") => {
                        format!("HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\n\r\n{SSE}", SSE.len())
                    }
                    ("/v1/responses", "Bearer limited") => json_resp(
                        "429 Too Many Requests",
                        json!({ "error": { "code": "subscription_sharing_usage_limit_exceeded", "message": "limit" } }),
                    ),
                    ("/v1/responses", "Bearer spare") => json_resp("500 Internal Server Error", json!({})),
                    _ => json_resp("401 Unauthorized", json!({ "detail": "no" })),
                };
                sock.write_all(resp.as_bytes()).await.unwrap();
                sock.shutdown().await.ok();
            });
        }
    });
    format!("http://{addr}")
}

async fn read(sock: &mut tokio::net::TcpStream) -> (String, String, String) {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        let n = sock.read(&mut chunk).await.unwrap();
        buf.extend_from_slice(&chunk[..n]);
        let text = String::from_utf8_lossy(&buf).into_owned();
        if let Some((head, body)) = text.split_once("\r\n\r\n") {
            let len = head
                .lines()
                .find_map(|l| l.to_lowercase().strip_prefix("content-length: ").map(|v| v.trim().parse::<usize>().unwrap()))
                .unwrap_or(0);
            if body.len() >= len || n == 0 {
                let path = head.split_whitespace().nth(1).unwrap_or("").to_owned();
                let auth = head
                    .lines()
                    .find_map(|l| l.split_once(": ").filter(|(k, _)| k.eq_ignore_ascii_case("authorization")).map(|(_, v)| v.to_owned()))
                    .unwrap_or_default();
                return (path, auth, body.to_owned());
            }
        }
    }
}

fn token(email: &str, access: &str, refresh: &str, expires_at: u64) -> PlanToken {
    PlanToken {
        email: email.into(),
        subject: email.into(),
        client_id: "oaiapp_1".into(),
        id_token: "id".into(),
        access_token: access.into(),
        refresh_token: refresh.into(),
        expires_at,
        scopes: vec!["chatgpt.tokens.use.direct".into()],
    }
}

fn setup(base: &str, accounts: &[(&str, PlanToken)]) -> (Pool, Store) {
    let store = Store::at(std::env::temp_dir().join(format!("sqwrt-plan-{}-{}", std::process::id(), accounts[0].0)));
    let mut creds = Credentials::default();
    for (label, t) in accounts {
        creds.set("chatgpt", label, Secret::ChatGpt(t.clone()));
    }
    store.save_credentials(&creds).unwrap();
    let config = ProviderConfig {
        id: "chatgpt".into(),
        protocol: Protocol::Responses,
        base_url: format!("{base}/v1"),
        strategy: Strategy::FillFirst,
        accounts: accounts.iter().map(|(l, _)| l.to_string()).collect(),
        models: vec![],
    };
    (Pool::new(reqwest::Client::new(), &config, &creds).unwrap().saving_to(store.clone()), store)
}

fn request() -> Request {
    Request {
        model: "gpt".into(),
        system: Some("sys".into()),
        messages: vec![Message::user_text("list files")],
        tools: vec![ToolSpec { name: "bash".into(), description: "run".into(), input_schema: json!({ "type": "object" }) }],
        max_tokens: 100,
        effort: None,
    }
}

#[tokio::test]
async fn plan_accounts_renew_save_and_stop_at_the_limit() {
    let seen = Arc::new(Mutex::new(Seen { requests: vec![] }));
    let base = server(seen.clone()).await;
    chatgpt::use_auth_server_for_tests(base.clone());

    // An expired token is renewed first; the rotated refresh token is saved.
    let (pool, store) = setup(&base, &[("me", token("me@x", "stale", "old-refresh", 0))]);
    let events: Vec<StreamEvent> = pool.stream(request()).map(|e| e.unwrap()).collect().await;
    assert_eq!(
        events,
        [
            StreamEvent::Account("me".into()),
            StreamEvent::TextDelta("on it".into()),
            StreamEvent::Usage { input: 12, output: 3 },
            StreamEvent::ToolUse { id: "call_1".into(), name: "bash".into(), input: json!({ "command": "ls" }) },
            StreamEvent::Done { stop: StopReason::ToolUse },
        ]
    );
    let Some(Secret::ChatGpt(saved)) = store.load_credentials().unwrap().get("chatgpt", "me").cloned() else { panic!() };
    assert_eq!((saved.access_token.as_str(), saved.refresh_token.as_str()), ("fresh", "new-refresh"));
    let sent: Value = {
        let reqs = &seen.lock().unwrap().requests;
        let (_, _, body) = reqs.iter().find(|(p, _, _)| p == "/v1/responses").unwrap();
        serde_json::from_str(body).unwrap()
    };
    assert_eq!((sent["store"].as_bool(), sent["stream"].as_bool()), (Some(false), Some(true)));
    assert_eq!(sent["tools"][0]["type"], "namespace");
    assert!(sent.get("max_output_tokens").is_none());

    // A usage limit rotates to the next account: that is what several
    // accounts are for.
    let far = u64::MAX / 2;
    let (pool, _) = setup(&base, &[("limited", token("a@x", "limited", "r1", far)), ("spare", token("b@x", "fresh", "r2", far))]);
    let first = pool.stream(request()).next().await.unwrap();
    assert!(first.is_ok(), "the spare account answers: {first:?}");

    // With one account there is nowhere to rotate to, so the limit comes back
    // with its explanation and where to manage it.
    let (pool, _) = setup(&base, &[("solo", token("s@x", "limited", "r5", far))]);
    let err = pool.stream(request()).next().await.unwrap().unwrap_err().to_string();
    assert!(err.contains("usage limit") && err.contains(chatgpt::USAGE_URL), "{err}");

    // An outage does move on to the next account.
    let (pool, _) = setup(&base, &[("down", token("c@x", "spare", "r3", far)), ("ok", token("d@x", "fresh", "r4", far))]);
    assert!(pool.stream(request()).next().await.unwrap().is_ok());

    // A refused token is renewed once; a dead refresh token means signing in again.
    let (pool, _) = setup(&base, &[("gone", token("e@x", "revoked", "dead-refresh", far))]);
    let err = pool.stream(request()).next().await.unwrap().unwrap_err().to_string();
    assert!(err.contains("sign in again"), "{err}");
}
