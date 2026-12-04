//! A pool of signed-in Kiro accounts against a fake auth service, control
//! plane and runtime: renewal, the chat request's shape, reading an AWS
//! event stream, and rotating past an account whose credits are gone.

use std::sync::{Arc, Mutex};

use futures::StreamExt;
use serde_json::{Value, json};
use sqwrt_llm::{Message, Provider, Request, StopReason, StreamEvent, Tokens, ToolSpec};
use sqwrt_providers::kiro::{self, Auth, KiroToken};
use sqwrt_providers::{Credentials, Pool, Protocol, ProviderConfig, Secret, Store, Strategy};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// One event-stream frame: a prelude, string headers, the payload, and the
/// two checksums that make the framing self-checking.
fn frame(event: &str, payload: &str) -> Vec<u8> {
    let mut headers = Vec::new();
    for (k, v) in [(":event-type", event), (":message-type", "event")] {
        headers.push(k.len() as u8);
        headers.extend_from_slice(k.as_bytes());
        headers.push(7);
        headers.extend_from_slice(&(v.len() as u16).to_be_bytes());
        headers.extend_from_slice(v.as_bytes());
    }
    let total = 12 + headers.len() + payload.len() + 4;
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(&(total as u32).to_be_bytes());
    out.extend_from_slice(&(headers.len() as u32).to_be_bytes());
    out.extend_from_slice(&crc32fast::hash(&out[..8]).to_be_bytes());
    out.extend_from_slice(&headers);
    out.extend_from_slice(payload.as_bytes());
    out.extend_from_slice(&crc32fast::hash(&out).to_be_bytes());
    out
}

fn answer() -> Vec<u8> {
    let mut body = Vec::new();
    for (event, payload) in [
        ("assistantResponseEvent", r#"{"content":"on it"}"#),
        ("toolUseEvent", r#"{"toolUseId":"tooluse_1","name":"bash","input":"{\"command\":\"ls\"}","stop":true}"#),
        ("meteringEvent", r#"{"usage":0.022,"unit":"credit","unitPlural":"credits"}"#),
        ("metadataEvent", r#"{"stopReason":"TOOL_USE","tokenUsage":{"uncachedInputTokens":40,"cacheReadInputTokens":10,"outputTokens":7,"totalTokens":57}}"#),
    ] {
        body.extend_from_slice(&frame(event, payload));
    }
    body
}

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
                let (target, auth, body) = read(&mut sock).await;
                seen.lock().unwrap().requests.push((target.clone(), auth.clone(), body.clone()));
                let path = target.split('?').next().unwrap_or_default().to_owned();
                let json_resp = |status: &str, v: Value| {
                    let b = v.to_string();
                    format!("HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{b}", b.len())
                        .into_bytes()
                };
                let resp = match (path.as_str(), auth.as_str()) {
                    ("/refreshToken", _) if body.contains("old-refresh") => json_resp(
                        "200 OK",
                        json!({ "accessToken": "fresh", "refreshToken": "new-refresh", "expiresIn": 3600,
                                "profileArn": "arn:aws:codewhisperer:us-east-1:699475941385:profile/EHGA3GRVQMUK" }),
                    ),
                    ("/refreshToken", _) => json_resp("401 Unauthorized", json!({ "message": "Bad credentials" })),
                    ("/List-Available-Models", _) => json_resp(
                        "200 OK",
                        json!({ "models": [{
                            "modelId": "claude-sonnet-5.5",
                            "modelName": "Claude Sonnet 5.5",
                            "tokenLimits": { "maxInputTokens": 1_000_000, "maxOutputTokens": 64_000 },
                            "supportedInputTypes": ["TEXT", "IMAGE"],
                            "additionalModelRequestFieldsSchema": { "properties": { "output_config": { "properties": {
                                "effort": { "enum": ["low", "medium", "high"], "default": "high" } } } } },
                        }] }),
                    ),
                    ("/Get-Usage-Limits", "Bearer fresh") => json_resp(
                        "200 OK",
                        json!({ "nextDateReset": 1_796_083_200.0, "subscriptionInfo": { "subscriptionTitle": "KIRO PRO" },
                                "usageBreakdownList": [{ "displayNamePlural": "Credits", "currentUsage": 250, "usageLimit": 1000 }] }),
                    ),
                    ("/generateAssistantResponse", "Bearer fresh") => {
                        let body = answer();
                        let mut out = format!(
                            "HTTP/1.1 200 OK\r\ncontent-type: application/vnd.amazon.eventstream\r\ncontent-length: {}\r\n\r\n",
                            body.len()
                        )
                        .into_bytes();
                        out.extend_from_slice(&body);
                        out
                    }
                    // Credits gone: what the next account is for.
                    ("/generateAssistantResponse", "Bearer spent") => json_resp(
                        "402 Payment Required",
                        json!({ "message": "monthly limit", "reason": "MONTHLY_REQUEST_COUNT" }),
                    ),
                    _ => json_resp("403 Forbidden", json!({ "message": "Invalid token" })),
                };
                sock.write_all(&resp).await.unwrap();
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
                let target = head.split_whitespace().nth(1).unwrap_or("").to_owned();
                let header = |name: &str| {
                    head.lines()
                        .find_map(|l| l.split_once(": ").filter(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.to_owned()))
                        .unwrap_or_default()
                };
                let auth = header("authorization");
                let token_type = header("TokenType");
                return (target, auth, format!("{token_type}{body}"));
            }
        }
    }
}

fn token(email: &str, access: &str, refresh: &str, expires_at: u64) -> KiroToken {
    KiroToken {
        email: email.into(),
        auth: Auth::Social { provider: "Google".into() },
        access_token: access.into(),
        refresh_token: refresh.into(),
        expires_at,
        profile_arn: "arn:aws:codewhisperer:us-east-1:699475941385:profile/EHGA3GRVQMUK".into(),
        plan_name: "Kiro Free".into(),
    }
}

fn setup(accounts: &[(&str, KiroToken)]) -> (Pool, Store) {
    let store = Store::at(std::env::temp_dir().join(format!("sqwrt-kiro-{}-{}", std::process::id(), accounts[0].0)));
    let mut creds = Credentials::default();
    for (label, t) in accounts {
        creds.set("kiro", label, Secret::Kiro(t.clone()));
    }
    store.save_credentials(&creds).unwrap();
    let config = ProviderConfig {
        id: "kiro".into(),
        protocol: Protocol::Kiro,
        base_url: kiro::BASE.into(),
        strategy: Strategy::FillFirst,
        accounts: accounts.iter().map(|(l, _)| l.to_string()).collect(),
        models: vec![],
    };
    (Pool::new(reqwest::Client::new(), &config, &creds).unwrap().saving_to(store.clone()), store)
}

fn request() -> Request {
    Request {
        model: "claude-sonnet-5.5".into(),
        system: Some("be brief".into()),
        messages: vec![Message::user_text("list src")],
        tools: vec![ToolSpec { name: "bash".into(), description: "run".into(), input_schema: json!({ "type": "object" }) }],
        max_tokens: 4096,
        effort: Some(sqwrt_llm::Effort::High),
        cache_key: Some("sess-1".into()),
        web_search: false,
    }
}

#[tokio::test]
async fn kiro_accounts_renew_answer_and_rotate_past_a_spent_plan() {
    let seen = Arc::new(Mutex::new(Seen { requests: vec![] }));
    let base = server(seen.clone()).await;
    kiro::use_auth_server_for_tests(base.clone());
    kiro::use_api_server_for_tests(base.clone());

    // An expired token is renewed first, and the rotated refresh token is
    // saved so the next run does not use the old one.
    let (pool, store) = setup(&[("me", token("me@x", "stale", "old-refresh", 0))]);
    let events: Vec<StreamEvent> = pool.stream(request()).map(|e| e.unwrap()).collect().await;
    assert_eq!(
        events,
        [
            StreamEvent::Account("me".into()),
            StreamEvent::TextDelta("on it".into()),
            StreamEvent::Usage(Tokens { input: 50, output: 7, cache_read: 10, cache_write: 0 }),
            StreamEvent::ToolUse { id: "tooluse_1".into(), name: "bash".into(), input: json!({ "command": "ls" }) },
            StreamEvent::Done { stop: StopReason::ToolUse },
        ]
    );
    let Some(Secret::Kiro(saved)) = store.load_credentials().unwrap().get("kiro", "me").cloned() else { panic!() };
    assert_eq!((saved.access_token.as_str(), saved.refresh_token.as_str()), ("fresh", "new-refresh"));

    // The request says which profile pays, keeps the conversation's id, and
    // carries the system prompt on the first user message.
    let sent: Value = {
        let reqs = &seen.lock().unwrap().requests;
        let (_, _, body) = reqs.iter().find(|(p, _, _)| p == "/generateAssistantResponse").unwrap();
        serde_json::from_str(body).unwrap()
    };
    assert!(sent["profileArn"].as_str().unwrap().ends_with("profile/EHGA3GRVQMUK"));
    let state = &sent["conversationState"];
    assert_eq!(state["chatTriggerType"], "MANUAL");
    assert_eq!(state["conversationId"], "sess-1");
    let current = &state["currentMessage"]["userInputMessage"];
    assert_eq!(current["content"], "be brief\n\nlist src");
    assert_eq!(current["origin"], "KIRO_CLI");
    assert_eq!(current["userInputMessageContext"]["tools"][0]["toolSpecification"]["name"], "bash");
    assert_eq!(sent["additionalModelRequestFields"]["output_config"]["effort"], "high");
    // A social sign-in sends no TokenType; the others do.
    assert!(!seen.lock().unwrap().requests.iter().any(|(_, _, b)| b.starts_with("SSO_OIDC")));

    // The model list is the account's own, with the efforts its schema allows.
    let models = pool.models().await.unwrap();
    assert_eq!(models.len(), 1);
    assert_eq!(models[0].context, Some(1_000_000));
    assert_eq!(models[0].vision, Some(true));
    assert_eq!(models[0].default_effort, Some(sqwrt_llm::Effort::High));
    assert_eq!(models[0].efforts.as_deref(), Some(&[sqwrt_llm::Effort::Low, sqwrt_llm::Effort::Medium, sqwrt_llm::Effort::High][..]));

    // The month's credits, as kiro-cli's `/usage` shows them.
    let usage = pool.usage().await;
    let Ok(Some(u)) = &usage[0].1 else { panic!("{usage:?}") };
    assert_eq!((u.plan.as_deref(), u.limits[0].used, u.limits[0].resets_at), (Some("Kiro Pro"), 25.0, Some(1_796_083_200)));

    // A plan with nothing left rotates to the next account.
    let far = u64::MAX / 2;
    let (pool, _) = setup(&[("spent", token("a@x", "spent", "r1", far)), ("spare", token("b@x", "fresh", "r2", far))]);
    let first = pool.stream(request()).next().await.unwrap();
    assert_eq!(first.unwrap(), StreamEvent::Account("spare".into()));

    // With one account there is nowhere to rotate to, so the limit comes
    // back with where to see what is left.
    let (pool, _) = setup(&[("solo", token("s@x", "spent", "r5", far))]);
    let alone = pool.stream(request()).next().await.unwrap();
    let message = format!("{}", alone.unwrap_err());
    assert!(message.contains("Kiro plan limit reached") && message.contains(kiro::USAGE_URL), "{message}");

    // A refused refresh token is not retried: that account needs signing in again.
    let (pool, _) = setup(&[("gone", token("g@x", "stale", "dead-refresh", 0))]);
    let dead = format!("{}", pool.stream(request()).next().await.unwrap().unwrap_err());
    assert!(dead.contains("signed out") && dead.contains("sign in again"), "{dead}");
}
