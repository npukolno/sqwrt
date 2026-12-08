//! A pool of signed-in Google accounts against a fake auth and Cloud Code
//! Assist server: renewal, project discovery, the wrapped Gemini request
//! shape, and rotation past a quota limit.

use std::sync::{Arc, Mutex};

use futures::StreamExt;
use serde_json::{Value, json};
use sqwrt_llm::{Message, Provider, Request, StopReason, StreamEvent, Tokens};
use sqwrt_providers::google::{self, GoogleToken};
use sqwrt_providers::{Credentials, Pool, Protocol, ProviderConfig, Secret, Store, Strategy};

mod common;

const SSE: &str = concat!(
    "data: {\"response\":{\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"text\":\"on it\"}]}}]}}\n\n",
    "data: {\"response\":{\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"functionCall\":{\"name\":\"bash\",\"args\":{\"command\":\"ls\"}}}]},\"finishReason\":\"STOP\"}],\"usageMetadata\":{\"promptTokenCount\":12,\"candidatesTokenCount\":3}}}\n\n",
);

struct Seen {
    requests: Vec<(String, String, String, String)>,
}

fn server(seen: Arc<Mutex<Seen>>) -> String {
    common::serve(move |r| {
        let (path, auth, body, ua) = (r.target.clone(), r.header("authorization").to_owned(), r.body.clone(), r.header("user-agent").to_owned());
        seen.lock().unwrap().requests.push((path.clone(), auth.clone(), body.clone(), ua));
        match (path.as_str(), auth.as_str()) {
            ("/token", _) if body.contains("refresh_token=old-refresh") => common::json(
                200,
                json!({ "access_token": "fresh", "expires_in": 3600 }),
            ),
            ("/token", _) => common::json(400, json!({ "error": "invalid_grant" })),
            ("/v1internal:loadCodeAssist", "Bearer fresh") => {
                common::json(200, json!({ "cloudaicompanionProject": "proj-1" }))
            }
            ("/v1alpha:fetchLicenses", "Bearer fresh") => common::json(
                200,
                json!({ "licenses": [{ "userTier": "g1-pro-tier", "tierDisplayName": "Google AI Pro" }] }),
            ),
            ("/v1internal:loadCodeAssist", "Bearer newbie") => {
                common::json(200, json!({ "allowedTiers": [{ "id": "free-tier", "isDefault": true }] }))
            }
            ("/v1internal:onboardUser", "Bearer newbie") => common::json(
                200,
                json!({ "done": true, "response": { "cloudaicompanionProject": { "id": "proj-2" } } }),
            ),
            // A fresh free-tier account: onboarding is a long-running
            // operation, polled by name, and answers with a bare string.
            ("/v1internal:loadCodeAssist", "Bearer patient") => {
                common::json(200, json!({ "allowedTiers": [{ "id": "free-tier", "isDefault": true }] }))
            }
            ("/v1internal:onboardUser", "Bearer patient") => {
                common::json(200, json!({ "name": "operations/abc", "done": false }))
            }
            ("/operations/abc", "Bearer patient") => common::json(
                200,
                json!({ "done": true, "response": { "cloudaicompanionProject": "projects/2" } }),
            ),
            ("/v1internal:streamGenerateContent?alt=sse", "Bearer patient") => common::sse(SSE),
            ("/v1internal:streamGenerateContent?alt=sse", "Bearer newbie") => common::sse(SSE),
            ("/v1internal:fetchAvailableModels", "Bearer fresh") => common::json(
                200,
                json!({ "models": { "gemini-3-pro": { "displayName": "Gemini 3 Pro", "maxTokens": 1000000,
                        "quotaInfo": { "remainingFraction": 0.4, "resetTime": "2026-12-01T00:00:00Z" } } } }),
            ),
            // A Gemini CLI account is refused the Antigravity
            // catalogue; its quota buckets still name its models.
            ("/v1internal:fetchAvailableModels", "Bearer quotaed") => common::json(
                403,
                json!({ "error": { "code": 403, "status": "PERMISSION_DENIED", "message": "The caller does not have permission" } }),
            ),
            ("/v1internal:retrieveUserQuota", "Bearer quotaed") => common::json(
                200,
                json!({ "buckets": [{ "modelId": "gemini-3-pro" }, { "modelId": "gemini-3-flash" }, { "modelId": "gemini-3-pro" }] }),
            ),
            ("/v1internal:streamGenerateContent?alt=sse", "Bearer fresh") => common::sse(SSE),
            ("/v1internal:streamGenerateContent?alt=sse", "Bearer limited") => common::json(
                429,
                json!({ "error": { "code": 429, "status": "RESOURCE_EXHAUSTED", "message": "Quota exceeded" } }),
            ),
            _ => common::json(401, json!({ "error": { "message": "no" } })),
        }
    })
}

fn token(email: &str, access: &str, refresh: &str, expires_at: u64, project: &str) -> GoogleToken {
    GoogleToken {
        email: email.into(),
        access_token: access.into(),
        refresh_token: refresh.into(),
        expires_at,
        project: project.into(),
        tier: "free plan".into(),
    }
}

fn setup(base: &str, accounts: &[(&str, GoogleToken)]) -> (Pool, Store) {
    let store = Store::at(std::env::temp_dir().join(format!("sqwrt-google-{}-{}", std::process::id(), accounts[0].0)));
    let mut creds = Credentials::default();
    for (label, t) in accounts {
        creds.set("antigravity", label, Secret::Google(t.clone()));
    }
    store.save_credentials(&creds).unwrap();
    let config = ProviderConfig {
        id: "antigravity".into(),
        protocol: Protocol::Google,
        base_url: base.to_owned(),
        strategy: Strategy::FillFirst,
        accounts: accounts.iter().map(|(l, _)| l.to_string()).collect(),
        models: vec![],
    };
    (Pool::new(reqwest::Client::new(), &config, &creds).unwrap().saving_to(store.clone()), store)
}

fn request() -> Request {
    Request {
        model: "gemini-3-pro".into(),
        system: Some("sys".into()),
        messages: vec![Message::user_text("list files")].into(),
        tools: vec![],
        max_tokens: 100,
        effort: None,
        cache_key: None,
        web_search: false,
    }
}

#[tokio::test]
async fn google_accounts_renew_find_a_project_and_rotate_past_a_quota() {
    // One auth server per process: the token endpoint override is set once.
    let seen = Arc::new(Mutex::new(Seen { requests: vec![] }));
    let base = server(seen.clone());
    google::use_auth_server_for_tests(base.clone());
    google::use_licenses_server_for_tests(base.clone());
    let far = u64::MAX / 2;

    // An expired token with no project yet: renew, then find the project.
    let (pool, store) = setup(&base, &[("me", token("me@x", "stale", "old-refresh", 0, ""))]);
    let mut events: Vec<StreamEvent> = pool.stream(request()).map(|e| e.unwrap()).collect().await;
    // Gemini names no calls; sqwrt makes the id up.
    if let StreamEvent::ToolUse { id, .. } = &mut events[3] {
        assert!(id.starts_with("call_0_") && id.len() == 15, "{id}");
        *id = "call_0".into();
    }
    assert_eq!(
        events,
        [
            StreamEvent::Account("me".into()),
            StreamEvent::TextDelta("on it".into()),
            StreamEvent::Usage(Tokens { input: 12, output: 3, ..Default::default() }),
            StreamEvent::ToolUse { id: "call_0".into(), name: "bash".into(), input: json!({ "command": "ls" }) },
            StreamEvent::Done { stop: StopReason::ToolUse },
        ]
    );

    // The renewed token and the discovered project are saved for next time.
    let Some(Secret::Google(saved)) = store.load_credentials().unwrap().get("antigravity", "me").cloned() else { panic!() };
    assert_eq!((saved.access_token.as_str(), saved.project.as_str()), ("fresh", "proj-1"));
    // The licence names the subscription; loadCodeAssist would say free-tier.
    assert_eq!(saved.tier, "Google AI Pro");

    // The request is Gemini's, wrapped with the project.
    let sent: Value = {
        let reqs = &seen.lock().unwrap().requests;
        let (_, _, body, _) = reqs.iter().find(|(p, ..)| p.starts_with("/v1internal:streamGenerateContent")).unwrap();
        serde_json::from_str(body).unwrap()
    };
    assert_eq!((sent["model"].as_str(), sent["project"].as_str()), (Some("gemini-3-pro"), Some("proj-1")));
    assert_eq!(sent["request"]["contents"][0]["parts"][0]["text"], "list files");
    assert_eq!(sent["request"]["systemInstruction"]["parts"][0]["text"], "sys");

    // The model list comes from the same account, and names its project.
    let (pool, _) = setup(&base, &[("listed", token("l@x", "fresh", "r", far, "proj-1"))]);
    let models = pool.models().await.unwrap();
    assert_eq!(models[0].id, "gemini-3-pro");
    assert_eq!(models[0].name.as_deref(), Some("Gemini 3 Pro"));
    assert_eq!(models[0].context, Some(1_000_000));
    // And what is left of each model's quota, from the same catalogue.
    let usage = pool.usage().await;
    let Ok(Some(u)) = &usage[0].1 else { panic!("{usage:?}") };
    assert_eq!((u.limits[0].name.as_str(), u.limits[0].used.round(), u.limits[0].resets_at), ("Gemini 3 Pro", 60.0, Some(1_796_083_200)));
    let listed: Value = {
        let reqs = &seen.lock().unwrap().requests;
        let (_, _, body, _) = reqs.iter().find(|(p, ..)| p.starts_with("/v1internal:fetchAvailableModels")).unwrap();
        serde_json::from_str(body).unwrap()
    };
    assert_eq!(listed["project"], "proj-1");
    // Cloud Code Assist refuses anything that is not Antigravity's client.
    let ua = seen.lock().unwrap().requests.iter().find(|(p, ..)| p.starts_with("/v1internal:fetchAvailableModels")).unwrap().3.clone();
    assert!(ua.starts_with("antigravity/cli/"), "the catalogue is keyed on the CLI user agent, got {ua:?}");

    // A refused catalogue falls back to the account's own quota buckets.
    let (pool, _) = setup(&base, &[("quotaed", token("q@x", "quotaed", "r", far, "proj-1"))]);
    let models = pool.models().await.unwrap();
    let ids: Vec<&str> = models.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(ids, ["gemini-3-flash", "gemini-3-pro"]);

    // A quota limit rotates to the next account.
    let (pool, _) = setup(
        &base,
        &[("limited", token("a@x", "limited", "r1", far, "proj-1")), ("spare", token("b@x", "fresh", "r2", far, "proj-1"))],
    );
    assert!(pool.stream(request()).next().await.unwrap().is_ok(), "the spare account answers");

    // With one account there is nowhere to rotate to, so the limit is explained.
    let (pool, _) = setup(&base, &[("solo", token("s@x", "limited", "r3", far, "proj-1"))]);
    let err = pool.stream(request()).next().await.unwrap().unwrap_err().to_string();
    assert!(err.contains("plan limit") && err.contains(google::USAGE_URL), "{err}");

    // An account with no project yet is onboarded, and the project is saved.
    let (pool, store) = setup(&base, &[("newbie", token("n@x", "newbie", "r4", far, ""))]);
    assert!(pool.stream(request()).next().await.unwrap().is_ok());
    let Some(Secret::Google(saved)) = store.load_credentials().unwrap().get("antigravity", "newbie").cloned() else { panic!() };
    assert_eq!(saved.project, "proj-2");

    // Onboarding that comes back as a long-running operation is polled by
    // name, and its project may be a bare string.
    let (pool, store) = setup(&base, &[("patient", token("p@x", "patient", "r5", far, ""))]);
    assert!(pool.stream(request()).next().await.unwrap().is_ok());
    let Some(Secret::Google(saved)) = store.load_credentials().unwrap().get("antigravity", "patient").cloned() else { panic!() };
    assert_eq!(saved.project, "projects/2");

    // A refresh token Google refuses means signing in again, not retrying.
    let (pool, _) = setup(&base, &[("gone", token("e@x", "stale", "dead-refresh", 0, "proj-1"))]);
    let err = pool.stream(request()).next().await.unwrap().unwrap_err().to_string();
    assert!(err.contains("sign in again"), "{err}");
}
