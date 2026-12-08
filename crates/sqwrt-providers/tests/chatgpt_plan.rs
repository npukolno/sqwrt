//! A pool of signed-in ChatGPT accounts against a fake auth and Responses
//! server: renewal, saving the rotated token, the plan request shape, and
//! stopping (not rotating) at a usage limit.

use std::sync::{Arc, Mutex};

use futures::StreamExt;
use serde_json::{Value, json};
use sqwrt_llm::{
    ContentBlock, Message, Provider, Reasoning, ReasoningFormat, Request, Role, StopReason, StreamEvent, Tokens, ToolSpec,
};
use sqwrt_providers::chatgpt::{self, PlanToken};
use sqwrt_providers::{Credentials, Pool, Protocol, ProviderConfig, Secret, Store, Strategy};

mod common;

const SSE: &str = concat!(
    "data: {\"type\":\"response.output_item.done\",\"output_index\":0,\"item\":{\"type\":\"reasoning\",\"id\":\"rs_1\",\"summary\":[],\"encrypted_content\":\"enc\"}}\n\n",
    "event: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"on it\"}\n\n",
    "data: {\"type\":\"response.output_item.added\",\"output_index\":1,\"item\":{\"type\":\"function_call\",\"id\":\"fc_1\",\"call_id\":\"call_1\",\"name\":\"bash\",\"namespace\":\"sqwrt\",\"arguments\":\"\"}}\n\n",
    "data: {\"type\":\"response.function_call_arguments.delta\",\"item_id\":\"fc_1\",\"delta\":\"{\\\"command\\\":\"}\n\n",
    "data: {\"type\":\"response.function_call_arguments.delta\",\"item_id\":\"fc_1\",\"delta\":\"\\\"ls\\\"}\"}\n\n",
    "data: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\",\"usage\":{\"input_tokens\":12,\"output_tokens\":3}}}\n\n",
);

struct Seen {
    requests: Vec<(String, String, String)>,
}

fn server(seen: Arc<Mutex<Seen>>) -> String {
    common::serve(move |r| {
        let (path, auth, body) = (r.target.clone(), r.header("authorization").to_owned(), r.body.clone());
        seen.lock().unwrap().requests.push((path.clone(), auth.clone(), body.clone()));
        match (path.as_str(), auth.as_str()) {
            ("/api/accounts/oauth/token", _) if body.contains("refresh_token=old-refresh") => common::json(
                200,
                json!({ "access_token": "fresh", "refresh_token": "new-refresh", "expires_in": 3600, "scope": "openid chatgpt.tokens.use.direct" }),
            ),
            // Another process renews the same account first, saves
            // what it got, and spends the refresh token.
            ("/api/accounts/oauth/token", _) if body.contains("refresh_token=raced-refresh") => {
                let mut creds = Credentials::default();
                creds.set("chatgpt", "raced", Secret::ChatGpt(token("r@x", "fresh", "newer-refresh", u64::MAX / 2)));
                store("raced").save_credentials(&creds).unwrap();
                common::json(400, json!({ "error": "refresh_token_reused" }))
            }
            ("/api/accounts/oauth/token", _) => common::json(400, json!({ "error": "refresh_token_reused" })),
            ("/v1/responses", "Bearer fresh") => common::sse(SSE),
            ("/v1/responses", "Bearer limited") => common::json(
                429,
                json!({ "error": { "code": "subscription_sharing_usage_limit_exceeded", "message": "limit" } }),
            ),
            ("/v1/responses", "Bearer spare") => common::json(500, json!({})),
            _ => common::json(401, json!({ "detail": "no" })),
        }
    })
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

/// Where the accounts of a pool whose first account is `first` are saved.
fn store(first: &str) -> Store {
    Store::at(std::env::temp_dir().join(format!("sqwrt-plan-{}-{first}", std::process::id())))
}

fn setup(base: &str, accounts: &[(&str, PlanToken)]) -> (Pool, Store) {
    let store = store(accounts[0].0);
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

/// The reasoning the fake server returns, as issued to `issuer`.
fn thought(issuer: &str) -> Reasoning {
    Reasoning {
        format: ReasoningFormat::Responses,
        model: "gpt".into(),
        text: String::new(),
        data: Some("enc".into()),
        id: Some("rs_1".into()),
        issuer: Some(issuer.into()),
    }
}

fn request() -> Request {
    Request {
        model: "gpt".into(),
        system: Some("sys".into()),
        messages: vec![Message::user_text("list files")].into(),
        tools: vec![ToolSpec { name: "bash".into(), description: "run".into(), input_schema: json!({ "type": "object" }) }],
        max_tokens: 100,
        effort: None,
        cache_key: None,
        web_search: false,
    }
}

#[tokio::test]
async fn plan_accounts_renew_save_and_stop_at_the_limit() {
    let seen = Arc::new(Mutex::new(Seen { requests: vec![] }));
    let base = server(seen.clone());
    chatgpt::use_auth_server_for_tests(base.clone());

    // An expired token is renewed first; the rotated refresh token is saved.
    let (pool, store) = setup(&base, &[("me", token("me@x", "stale", "old-refresh", 0))]);
    let events: Vec<StreamEvent> = pool.stream(request()).map(|e| e.unwrap()).collect().await;
    assert_eq!(
        events,
        [
            StreamEvent::Account("me".into()),
            StreamEvent::Reasoning(thought("chatgpt/me")),
            StreamEvent::TextDelta("on it".into()),
            StreamEvent::Usage(Tokens { input: 12, output: 3, ..Default::default() }),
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
    // The spare account is not sent what the limited one issued.
    let mut req = request();
    Arc::make_mut(&mut req.messages).push(Message {
        role: Role::Assistant,
        content: vec![
            ContentBlock::Reasoning(Reasoning { data: Some("from-limited".into()), ..thought("chatgpt/limited") }),
            ContentBlock::Reasoning(Reasoning { data: Some("from-spare".into()), ..thought("chatgpt/spare") }),
            ContentBlock::Text { text: "done".into() },
        ],
    });
    Arc::make_mut(&mut req.messages).push(Message::user_text("again"));
    let first = pool.stream(req).next().await.unwrap();
    assert!(first.is_ok(), "the spare account answers: {first:?}");
    let sent = seen.lock().unwrap().requests.last().unwrap().2.clone();
    assert!(sent.contains("from-spare") && !sent.contains("from-limited"), "{sent}");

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

    // Unless another sqwrt process renewed it at the same moment and spent
    // the refresh token first: what it saved is used instead.
    let (pool, store) = setup(&base, &[("raced", token("r@x", "stale", "raced-refresh", 0))]);
    let first = pool.stream(request()).next().await.unwrap();
    assert!(first.is_ok(), "the account stays signed in: {first:?}");
    let Some(Secret::ChatGpt(kept)) = store.load_credentials().unwrap().get("chatgpt", "raced").cloned() else { panic!() };
    assert_eq!(kept.refresh_token, "newer-refresh");
}
