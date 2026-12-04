//! Signing in to the subscriptions of `oauth` against one fake vendor that
//! plays all of them: device codes polled until they go through, Kilo's and
//! CodeBuddy's own polls, Claude's pasted code, Cline's loopback answer;
//! then requests with each client's headers, and renewals in the pool.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use futures::StreamExt;
use serde_json::{Value, json};
use sqwrt_llm::{ContentBlock, Message, Provider, Request, Role, StreamEvent};
use sqwrt_providers::oauth::{self, Login, OAuthToken};
use sqwrt_providers::{Credentials, Pool, ProviderConfig, Secret, Store, Strategy};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const CHAT: &str = concat!("data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hi\"},\"finish_reason\":\"stop\"}]}\n\n", "data: [DONE]\n\n");
const MESSAGES: &str = concat!(
    "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":3,\"output_tokens\":1}}}\n\n",
    "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"hi\"}}\n\n",
    "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":1}}\n\n",
    "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
);
const RESPONSES: &str = concat!(
    "data: {\"type\":\"response.output_text.delta\",\"delta\":\"hi\"}\n\n",
    "data: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\",\"usage\":{\"input_tokens\":3,\"output_tokens\":1}}}\n\n",
);

/// One request as the vendor saw it.
#[derive(Debug, Clone)]
struct Seen {
    method: String,
    target: String,
    headers: HashMap<String, String>,
    body: String,
}

#[derive(Default)]
struct Vendor {
    seen: Vec<Seen>,
    /// How often each poll was asked, so the first answers can be "not yet".
    polls: HashMap<String, usize>,
    minted: usize,
}

fn jwt(claims: Value) -> String {
    format!("h.{}.s", URL_SAFE_NO_PAD.encode(claims.to_string()))
}

fn respond(v: &mut Vendor, base: &str, r: &Seen) -> (u16, &'static str, String) {
    let path = r.target.split('?').next().unwrap_or_default();
    let auth = r.headers.get("authorization").cloned().unwrap_or_default();
    let form: HashMap<String, String> =
        r.body.split('&').filter_map(|kv| kv.split_once('=')).map(|(k, v)| (k.to_owned(), v.replace("%3A", ":"))).collect();
    let mut poll = |name: &str| {
        let n = v.polls.entry(name.to_owned()).or_default();
        *n += 1;
        *n
    };
    let ok = |b: Value| (200, "application/json", b.to_string());
    let sse = |s: &str| (200, "text/event-stream", s.to_owned());
    let refused = |status: u16, b: Value| (status, "application/json", b.to_string());
    match (r.method.as_str(), path) {
        // Kimi Code, Grok, Muse Code: RFC 8628 device codes.
        ("POST", "/api/oauth/device_authorization") => ok(json!({
            "device_code": "kimi-dev", "user_code": "KIMI-1",
            "verification_uri_complete": "https://www.kimi.com/code/authorize_device?user_code=KIMI-1", "interval": 0, "expires_in": 600,
        })),
        ("POST", "/api/oauth/token") if form.get("device_code").is_some_and(|c| c == "kimi-dev") => match poll("kimi") {
            1 => refused(400, json!({ "error": "authorization_pending" })),
            _ => ok(json!({ "access_token": jwt(json!({ "sub": "u1", "email": "kimi@x" })), "refresh_token": "kr1", "expires_in": 900 })),
        },
        ("POST", "/api/oauth/token") if form.get("refresh_token").is_some_and(|t| t == "kr1") => {
            ok(json!({ "access_token": "kimi-fresh", "refresh_token": "kr2", "expires_in": 900 }))
        }
        ("POST", "/api/oauth/token") => refused(400, json!({ "error": "invalid_grant" })),
        ("POST", "/oauth2/device/code") => ok(json!({
            "device_code": "grok-dev", "user_code": "GROK-1", "verification_uri": "https://accounts.x.ai/device", "interval": 0,
        })),
        ("POST", "/oauth2/token") => match poll("grok") {
            1 => refused(400, json!({ "error": "slow_down" })),
            _ => ok(json!({
                "access_token": jwt(json!({ "sub": "x-user" })), "refresh_token": "gr1", "expires_in": 21600,
                "id_token": jwt(json!({ "sub": "x-user", "email": "grok@x" })),
            })),
        },
        ("POST", "/oidc/device/authorization/") => ok(json!({
            "device_code": "muse-dev", "user_code": "MUSE-1", "verification_uri": "https://auth.meta.com/device", "expires_in": 600, "interval": 0,
        })),
        ("POST", "/oidc/device/token/") => ok(json!({ "access_token": "dca:1", "expires_in": 3600 })),
        ("POST", "/muse-code/key") if auth == "Bearer dca:1" => {
            v.minted += 1;
            ok(json!({ "api_key": format!("mk-{}", v.minted), "user_email": "muse@x", "subs_tier_name": "Pro" }))
        }
        // GitHub answers "not yet" with a 200, then the Copilot token names the API host.
        ("POST", "/login/device/code") => ok(json!({
            "device_code": "gh-dev", "user_code": "GH-12", "verification_uri": "https://github.com/login/device", "interval": 0, "expires_in": 900,
        })),
        ("POST", "/login/oauth/access_token") => match poll("github") {
            1 => ok(json!({ "error": "authorization_pending" })),
            _ => ok(json!({ "access_token": "gho_1", "token_type": "bearer" })),
        },
        ("GET", "/copilot_internal/v2/token") if auth == "token gho_1" => {
            let n = poll("copilot");
            ok(json!({ "token": format!("cop-{n}"), "expires_at": 4_000_000_000u64, "endpoints": { "api": base }, "sku": "copilot_for_individuals" }))
        }
        ("GET", "/user") => ok(json!({ "login": "octo", "email": null })),
        // Kilo: 202 until approved.
        ("POST", "/api/device-auth/codes") => ok(json!({ "code": "KILO-1", "verificationUrl": "https://app.kilo.ai/device-auth?code=KILO-1", "expiresIn": 300 })),
        ("GET", "/api/device-auth/codes/KILO-1") => match poll("kilo") {
            1 => (202, "application/json", "{}".into()),
            _ => ok(json!({ "status": "approved", "token": "kilo-tok", "userEmail": "kilo@x" })),
        },
        // CodeBuddy: an envelope, and 11217 while the user signs in.
        ("POST", "/v2/plugin/auth/state") => ok(json!({ "code": 0, "data": { "state": "cb-state", "authUrl": "https://www.codebuddy.ai/login?state=cb-state" } })),
        ("GET", "/v2/plugin/auth/token") => match poll("codebuddy") {
            1 => ok(json!({ "code": 11217, "msg": "login ing..." })),
            _ => ok(json!({ "code": 0, "data": { "accessToken": jwt(json!({ "email": "cb@x" })), "refreshToken": "cbr", "expiresIn": 86400 } })),
        },
        // Claude: the pasted code is exchanged as JSON.
        ("POST", "/v1/oauth/token") => {
            let b: Value = serde_json::from_str(&r.body).unwrap_or_default();
            match (b["grant_type"].as_str(), b["code"].as_str(), b["code_verifier"].as_str()) {
                (Some("authorization_code"), Some("claude-code"), Some(v)) if !v.is_empty() => ok(json!({
                    "access_token": "cl-1", "refresh_token": "clr", "expires_in": 3600,
                    "account": { "email_address": "claude@x" }, "organization": { "name": "Acme" },
                })),
                _ => refused(400, json!({ "error": "invalid_grant" })),
            }
        }
        // What each client's own usage view reads.
        ("GET", "/api/oauth/usage") if auth == "Bearer cl-1" && r.headers.get("anthropic-beta").is_some_and(|b| b.contains("oauth-2025-04-20")) => {
            ok(json!({ "five_hour": { "utilization": 42.0, "resets_at": "2026-12-01T05:00:00+00:00" }, "seven_day": null }))
        }
        ("GET", "/copilot_internal/user") if auth == "token gho_1" => ok(json!({
            "copilot_plan": "individual", "quota_reset_date_utc": "2026-12-01T00:00:00.000Z",
            "quota_snapshots": { "premium_interactions": { "entitlement": 300, "remaining": 270, "percent_remaining": 90.0 } },
        })),
        ("GET", "/usages") if auth == "Bearer kimi-fresh" => ok(json!({ "usage": { "limit": "100", "used": "25", "resetTime": "2026-12-01T00:00:00Z" } })),
        ("GET", "/models") => ok(json!({ "data": [
            { "id": "gpt-5", "model_picker_enabled": true, "capabilities": { "type": "chat" } },
            { "id": "hidden", "model_picker_enabled": false },
            // A free plan hides every model from the picker; the policy says which it may use.
            { "id": "gpt-6-luna", "model_picker_enabled": false, "policy": { "state": "enabled" }, "capabilities": { "type": "chat" } },
            { "id": "gpt-6-sol", "model_picker_enabled": false, "policy": { "state": "disabled" }, "capabilities": { "type": "chat" } },
            { "id": "text-embedding-3-small", "model_picker_enabled": false, "capabilities": { "type": "embeddings" } },
        ] })),
        ("POST", "/chat/completions") if ["Bearer cop-2", "Bearer kimi-fresh", "Bearer workos:cline-1", "Bearer kilo-tok"].contains(&auth.as_str()) => {
            sse(CHAT)
        }
        ("POST", "/messages") if auth == "Bearer cl-1" => sse(MESSAGES),
        ("POST", "/responses") if auth == "Bearer mk-2" => sse(RESPONSES),
        _ => refused(401, json!({ "error": "unauthorized" })),
    }
}

/// The vendor, on its own thread so every test can reach it.
fn vendor() -> (String, Arc<Mutex<Vendor>>) {
    static VENDOR: std::sync::OnceLock<(String, Arc<Mutex<Vendor>>)> = std::sync::OnceLock::new();
    VENDOR
        .get_or_init(|| {
            let state = Arc::new(Mutex::new(Vendor::default()));
            let (tx, rx) = std::sync::mpsc::channel();
            let shared = state.clone();
            std::thread::spawn(move || {
                let rt = tokio::runtime::Runtime::new().unwrap();
                rt.block_on(async move {
                    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
                    let base = format!("http://{}", listener.local_addr().unwrap());
                    tx.send(base.clone()).unwrap();
                    loop {
                        let (mut sock, _) = listener.accept().await.unwrap();
                        let (state, base) = (shared.clone(), base.clone());
                        tokio::spawn(async move {
                            let Some(seen) = read(&mut sock).await else { return };
                            let (status, kind, body) = {
                                let mut v = state.lock().unwrap();
                                v.seen.push(seen.clone());
                                respond(&mut v, &base, &seen)
                            };
                            let head = format!("HTTP/1.1 {status} X\r\ncontent-type: {kind}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n", body.len());
                            let _ = sock.write_all(format!("{head}{body}").as_bytes()).await;
                            sock.shutdown().await.ok();
                        });
                    }
                });
            });
            let base = rx.recv().unwrap();
            oauth::use_server_for_tests(base.clone());
            (base, state)
        })
        .clone()
}

async fn read(sock: &mut tokio::net::TcpStream) -> Option<Seen> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        let n = sock.read(&mut chunk).await.ok()?;
        buf.extend_from_slice(&chunk[..n]);
        let text = String::from_utf8_lossy(&buf).into_owned();
        if let Some((head, body)) = text.split_once("\r\n\r\n") {
            let headers: HashMap<String, String> =
                head.lines().skip(1).filter_map(|l| l.split_once(": ")).map(|(k, v)| (k.to_lowercase(), v.to_owned())).collect();
            let len = headers.get("content-length").and_then(|l| l.parse().ok()).unwrap_or(0);
            if body.len() >= len || n == 0 {
                let mut first = head.split_whitespace();
                let (method, target) = (first.next()?.to_owned(), first.next()?.to_owned());
                return Some(Seen { method, target, headers, body: body.to_owned() });
            }
        }
        if n == 0 {
            return None;
        }
    }
}

fn last(state: &Arc<Mutex<Vendor>>, method: &str, path: &str) -> Seen {
    let v = state.lock().unwrap();
    v.seen.iter().rev().find(|s| s.method == method && s.target.split('?').next() == Some(path)).cloned().unwrap_or_else(|| {
        panic!("no {method} {path} among {:?}", v.seen.iter().map(|s| &s.target).collect::<Vec<_>>())
    })
}

/// The last request to `path` that carried `auth`: the tests share the
/// vendor and talk to it at the same time.
fn sent(state: &Arc<Mutex<Vendor>>, path: &str, auth: &str) -> Seen {
    let v = state.lock().unwrap();
    let mine = |s: &&Seen| s.method == "POST" && s.target.split('?').next() == Some(path) && s.headers.get("authorization").is_some_and(|a| a == auth);
    v.seen.iter().rev().find(mine).cloned().unwrap_or_else(|| panic!("no POST {path} with {auth}"))
}

async fn sign_in(id: &str, again: Option<&OAuthToken>) -> OAuthToken {
    let http = reqwest::Client::new();
    let login = Login::start(&http, id, again).await.unwrap();
    assert!(login.polls(), "{id} signs in with a device code");
    let cb = login.callback().await.unwrap();
    login.finish(&http, cb).await.unwrap()
}

fn pool_of(id: &str, base: &str, t: &OAuthToken) -> (Pool, Store) {
    let store = Store::at(std::env::temp_dir().join(format!("sqwrt-oauth-{}-{id}", std::process::id())));
    let mut creds = Credentials::default();
    creds.set(id, &t.email, Secret::OAuth(t.clone()));
    store.save_credentials(&creds).unwrap();
    let s = oauth::service(id).unwrap();
    let config = ProviderConfig {
        id: id.into(),
        protocol: s.protocol,
        base_url: base.into(),
        strategy: Strategy::FillFirst,
        accounts: vec![t.email.clone()],
        models: vec![],
    };
    (Pool::new(reqwest::Client::new(), &config, &creds).unwrap().saving_to(store.clone()), store)
}

fn request(messages: Vec<Message>) -> Request {
    Request { model: "m".into(), system: Some("sys".into()), messages, tools: vec![], max_tokens: 100, effort: None, cache_key: None, web_search: false }
}

async fn answered(pool: &Pool, req: Request) -> Vec<StreamEvent> {
    pool.stream(req).map(|e| e.unwrap()).collect().await
}

fn saved(store: &Store, id: &str, label: &str) -> OAuthToken {
    match store.load_credentials().unwrap().get(id, label) {
        Some(Secret::OAuth(t)) => t.clone(),
        other => panic!("not saved: {other:?}"),
    }
}

#[tokio::test]
async fn kimi_signs_in_with_a_device_code_and_renews_from_the_same_device() {
    let (base, state) = vendor();
    let http = reqwest::Client::new();
    let login = Login::start(&http, "kimi", None).await.unwrap();
    assert_eq!(login.user_code(), Some("KIMI-1"));
    assert!(login.url().starts_with("https://www.kimi.com/") && !login.wants_paste());
    assert!(login.pasted("anything").is_err(), "a device sign-in has nothing to paste");
    let cb = login.callback().await.unwrap();
    let t = login.finish(&http, cb).await.unwrap();
    assert_eq!((t.email.as_str(), t.refresh_token.as_str()), ("kimi@x", "kr1"));
    let device = t.extra["device_id"].clone();
    let asked = last(&state, "POST", "/api/oauth/token");
    assert_eq!(asked.headers["x-msh-device-id"], device);
    assert_eq!(asked.headers["x-msh-platform"], "kimi_code_cli");

    // Expired: renewed first, from the same device, and the rotated token is saved.
    let mut stale = t.clone();
    stale.expires_at = 1;
    let (pool, store) = pool_of("kimi", &base, &stale);
    let events = answered(&pool, request(vec![Message::user_text("hi")])).await;
    assert!(events.contains(&StreamEvent::TextDelta("hi".into())), "{events:?}");
    let renewal = state.lock().unwrap().seen.iter().rev().find(|s| s.body.contains("grant_type=refresh_token")).cloned().unwrap();
    assert_eq!(renewal.headers["x-msh-device-id"], device);
    let chat = sent(&state, "/chat/completions", "Bearer kimi-fresh");
    assert_eq!(chat.headers["user-agent"], "kimi-code-cli/2.1.1");
    let kept = saved(&store, "kimi", "kimi@x");
    assert_eq!((kept.access_token.as_str(), kept.refresh_token.as_str()), ("kimi-fresh", "kr2"));

    let usage = pool.usage().await;
    let (label, Ok(Some(u))) = &usage[0] else { panic!("{usage:?}") };
    assert_eq!((label.as_str(), u.limits[0].name.as_str(), u.limits[0].used), ("kimi@x", "Weekly", 25.0));
}

#[tokio::test]
async fn copilot_trades_the_github_token_for_its_own_and_lists_only_what_its_picker_shows() {
    let (base, state) = vendor();
    let t = sign_in("copilot", None).await;
    assert_eq!((t.email.as_str(), t.access_token.as_str()), ("octo", "gho_1"));
    assert_eq!((t.api_key.as_str(), t.base_url.as_str()), ("cop-1", base.as_str()));
    assert_eq!(t.plan(), "Copilot · copilot for individuals");
    assert!(!t.extra["machine_id"].is_empty());

    // A refused Copilot token is traded again, then the turn goes through;
    // answering a tool call is the agent's turn.
    let (pool, store) = pool_of("copilot", "https://unused.example", &t);
    let turn = vec![
        Message::user_text("run it"),
        Message { role: Role::Assistant, content: vec![ContentBlock::ToolUse { id: "c1".into(), name: "bash".into(), input: json!({}) }] },
        Message { role: Role::User, content: vec![ContentBlock::ToolResult { tool_use_id: "c1".into(), content: "ok".into(), is_error: false }] },
    ];
    let events = answered(&pool, request(turn)).await;
    assert!(events.contains(&StreamEvent::TextDelta("hi".into())), "{events:?}");
    let chat = sent(&state, "/chat/completions", "Bearer cop-2");
    assert_eq!(chat.headers["x-initiator"], "agent");
    assert_eq!(chat.headers["copilot-integration-id"], "copilot-developer-cli");
    assert_eq!(chat.headers["x-client-machine-id"], t.extra["machine_id"]);
    assert_eq!(saved(&store, "copilot", "octo").api_key, "cop-2");

    let models = pool.models().await.unwrap();
    assert_eq!(models.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), ["gpt-5", "gpt-6-luna"]);

    // The quota is the GitHub account's, asked with the GitHub token.
    let usage = pool.usage().await;
    let Ok(Some(u)) = &usage[0].1 else { panic!("{usage:?}") };
    assert_eq!(u.plan.as_deref(), Some("Copilot Individual"));
    let premium = &u.limits[0];
    assert_eq!((premium.used, premium.note.as_deref(), premium.resets_at), (10.0, Some("270 of 300 left"), Some(1_796_083_200)));
}

#[tokio::test]
async fn grok_slows_down_when_asked_and_names_its_user() {
    let (_, state) = vendor();
    let t = sign_in("grok", None).await;
    assert_eq!((t.email.as_str(), t.extra["user_id"].as_str()), ("grok@x", "x-user"));
    assert!(t.expires_at > 0);
    let asked = last(&state, "POST", "/oauth2/device/code");
    assert!(asked.body.contains("referrer=grok-build") && asked.body.contains("grok-cli%3Aaccess"), "{}", asked.body);
}

#[tokio::test]
async fn muse_mints_its_key_and_mints_again_when_it_is_refused() {
    let (base, state) = vendor();
    let t = sign_in("muse", None).await;
    assert_eq!((t.email.as_str(), t.api_key.as_str(), t.refresh_token.as_str()), ("muse@x", "mk-1", "dca:1"));
    assert_eq!(t.plan(), "Muse Code · Pro");
    let (pool, store) = pool_of("muse", &base, &t);
    let events = answered(&pool, request(vec![Message::user_text("hi")])).await;
    assert!(events.contains(&StreamEvent::TextDelta("hi".into())), "{events:?}");
    let sent = sent(&state, "/responses", "Bearer mk-2");
    assert_eq!(sent.headers["x-client-id"], "tbh:exec");
    assert_eq!(sent.headers["x-tbh-session-id"], sent.headers["x-tbh-thread-id"]);
    assert_eq!(saved(&store, "muse", "muse@x").api_key, "mk-2");
}

#[tokio::test]
async fn kilo_and_codebuddy_poll_their_own_way() {
    let (base, state) = vendor();
    let http = reqwest::Client::new();
    let login = Login::start(&http, "kilo", None).await.unwrap();
    assert_eq!(login.user_code(), Some("KILO-1"));
    let cb = login.callback().await.unwrap();
    let t = login.finish(&http, cb).await.unwrap();
    assert_eq!((t.email.as_str(), t.access_token.as_str(), t.expires_at), ("kilo@x", "kilo-tok", 0));
    let (pool, _) = pool_of("kilo", &base, &t);
    answered(&pool, request(vec![Message::user_text("hi")])).await;
    assert_eq!(sent(&state, "/chat/completions", "Bearer kilo-tok").headers["x-kilocode-editorname"], "sqwrt");

    let login = Login::start(&http, "codebuddy", None).await.unwrap();
    assert_eq!((login.user_code(), login.url()), (None, "https://www.codebuddy.ai/login?state=cb-state"));
    let cb = login.callback().await.unwrap();
    let t = login.finish(&http, cb).await.unwrap();
    assert_eq!((t.email.as_str(), t.refresh_token.as_str()), ("cb@x", "cbr"));
    assert!(last(&state, "GET", "/v2/plugin/auth/token").target.contains("state=cb-state"));
    let (pool, _) = pool_of("codebuddy", &base, &t);
    assert!(pool.models().await.unwrap().iter().any(|m| m.id == "glm-5.3"), "CodeBuddy's list is its own");
}

#[tokio::test]
async fn claude_takes_its_code_pasted_and_says_it_is_claude_code() {
    let (base, state) = vendor();
    let http = reqwest::Client::new();
    let login = Login::start(&http, "claude", None).await.unwrap();
    assert!(login.wants_paste() && !login.polls() && login.user_code().is_none());
    let url = login.url().to_owned();
    assert!(url.contains("code_challenge_method=S256") && url.contains("prompt=login"), "{url}");
    let state_param = url.split("state=").nth(1).unwrap().split('&').next().unwrap().to_owned();
    assert!(login.pasted("claude-code#someone-else").is_err(), "another sign-in's code");
    let cb = login.pasted(&format!("claude-code#{state_param}")).unwrap();
    let t = login.finish(&http, cb).await.unwrap();
    assert_eq!((t.email.as_str(), t.plan().as_str()), ("claude@x", "Claude · Acme"));

    let (pool, _) = pool_of("claude", &base, &t);
    let events = answered(&pool, request(vec![Message::user_text("hi")])).await;
    assert!(events.contains(&StreamEvent::TextDelta("hi".into())), "{events:?}");
    let sent = sent(&state, "/messages", "Bearer cl-1");
    assert_eq!(sent.target, "/messages?beta=true");
    assert!(sent.headers["anthropic-beta"].contains("oauth-2025-04-20") && !sent.headers.contains_key("x-api-key"));
    let body: Value = serde_json::from_str(&sent.body).unwrap();
    assert_eq!(body["system"][0]["text"], "You are Claude Code, Anthropic's official CLI for Claude.");
    assert_eq!(body["system"][1]["text"], "sys");

    // Claude Code's `/usage`, asked as Claude Code.
    let usage = pool.usage().await;
    let Ok(Some(u)) = &usage[0].1 else { panic!("{usage:?}") };
    let read: Vec<_> = u.limits.iter().map(|l| (l.name.as_str(), l.used, l.resets_at)).collect();
    assert_eq!(read, [("5-hour session", 42.0, Some(1_796_101_200))], "a null window is none");
    assert!(last(&state, "GET", "/api/oauth/usage").headers["user-agent"].starts_with("claude-cli/"));
}

#[tokio::test]
async fn cline_comes_back_to_the_loopback_with_its_tokens_in_the_code() {
    let (base, state) = vendor();
    let http = reqwest::Client::new();
    let login = Login::start(&http, "cline", None).await.unwrap();
    assert!(!login.polls() && !login.wants_paste());
    let redirect = login.url().split("callback_url=").nth(1).unwrap().split('&').next().unwrap().replace("%3A", ":").replace("%2F", "/");
    let code = STANDARD.encode(json!({ "accessToken": "cline-1", "refreshToken": "cr", "email": "cline@x", "expiresAt": "2099-01-01T00:00:00.000Z" }).to_string());
    let browser = tokio::spawn(async move {
        reqwest::get(format!("{redirect}?code={}", code.replace('+', "%2B").replace('=', "%3D"))).await.unwrap().text().await.unwrap()
    });
    let cb = login.callback().await.unwrap();
    assert!(browser.await.unwrap().contains("Signed in"));
    let t = login.finish(&http, cb).await.unwrap();
    assert_eq!((t.email.as_str(), t.bearer().as_str()), ("cline@x", "workos:cline-1"));
    assert_eq!(t.expires_at, 4_070_908_800);

    let (pool, _) = pool_of("cline", &base, &t);
    answered(&pool, request(vec![Message::user_text("hi")])).await;
    let sent = sent(&state, "/chat/completions", "Bearer workos:cline-1");
    assert_eq!((sent.headers["x-title"].as_str(), sent.headers["x-client-type"].as_str()), ("Cline", "sqwrt"));
}

#[tokio::test]
async fn signing_in_again_must_be_the_same_account() {
    vendor();
    let mut other = sign_in("kilo", None).await;
    other.email = "someone-else@x".into();
    let http = reqwest::Client::new();
    let login = Login::start(&http, "kilo", Some(&other)).await.unwrap();
    let cb = login.callback().await.unwrap();
    let err = login.finish(&http, cb).await.unwrap_err();
    assert!(format!("{err:#}").contains("different Kilo account"), "{err:#}");
}
