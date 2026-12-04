//! Google accounts signed in through the Gemini CLI's own OAuth client and
//! used against the Cloud Code Assist backend — the same route the Gemini CLI
//! and Antigravity take, so a Google account's plan pays instead of an API key.
//!
//! The request body is Gemini's (`contents`/`parts`), wrapped as
//! `{model, project, request}`; the answer streams as `{response: …}` events.
//! The project is per account and discovered on the first sign-in.

use std::collections::HashMap;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqwrt_llm::{ContentBlock, Effort, LlmError, Request, Role, StopReason, StreamEvent};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use crate::usage::{self, Limit, Usage};
use crate::{ModelInfo, finish_tool_call};

/// The Cloud Code Assist host; the provider's base URL. The daily host is the
/// one Antigravity itself talks to: the production one serves an older
/// catalogue, without Gemini 4 Hydrogen or Neon.
pub const BASE: &str = "https://daily-cloudcode-pa.googleapis.com";
/// Where users see their plan's limits.
pub const USAGE_URL: &str = "https://aistudio.google.com/usage";
/// The subscription an account pays for is not on the Cloud Code host.
const LICENSES: &str = "https://aicode.googleapis.com";
static LICENSES_BASE: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// Point the licence lookup at a fake server. Tests only.
#[doc(hidden)]
pub fn use_licenses_server_for_tests(base: String) {
    let _ = LICENSES_BASE.set(base);
}

fn licenses_url() -> &'static str {
    LICENSES_BASE.get().map_or(LICENSES, |b| b.as_str())
}

const AUTHORIZE: &str = "https://accounts.google.com/o/oauth2/v2/auth";
const TOKEN_PATH: &str = "/token";
static AUTH_BASE: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// Gemini 3 and later hand a function call back with a `thoughtSignature` and
/// answer the next request 400 unless it comes along. There are no call ids to
/// hang it on, so it is keyed by the call's name and arguments. A signature is
/// only demanded for the turn in progress, which is always the one just
/// streamed, so losing the map on restart costs nothing.
static SIGNATURES: std::sync::OnceLock<std::sync::Mutex<HashMap<String, String>>> =
    std::sync::OnceLock::new();
/// What Google documents for a call whose real signature is gone. Accepted,
/// but the model reasons worse, so it is the fallback and not the default.
const SKIP_SIGNATURE: &str = "skip_thought_signature_validator";

fn signatures() -> &'static std::sync::Mutex<HashMap<String, String>> {
    SIGNATURES.get_or_init(Default::default)
}

fn call_key(name: &str, args: &Value) -> String {
    format!("{name}\u{0}{args}")
}

fn remember_signature(name: &str, args: &Value, signature: &str) {
    let mut all = signatures().lock().unwrap_or_else(|e| e.into_inner());
    if all.len() > 1024 {
        all.clear();
    }
    all.insert(call_key(name, args), signature.to_owned());
}

/// Gemini 2.5 does not require the signature back; nothing before 3 does.
fn needs_signature(model: &str) -> bool {
    model.starts_with("gemini-") && !model.starts_with("gemini-2")
}

/// Point token requests at a fake server. Tests only.
#[doc(hidden)]
pub fn use_auth_server_for_tests(base: String) {
    let _ = AUTH_BASE.set(base);
}

fn token_url() -> String {
    format!("{}{TOKEN_PATH}", AUTH_BASE.get().map_or("https://oauth2.googleapis.com", |b| b.as_str()))
}

/// The OAuth client the Antigravity app itself is registered with. Google
/// gates the Cloud Code backend on it: a token minted by any other client is
/// answered 403 `PERMISSION_DENIED`. Like every installed app's secret, its
/// secret is public by design, but it is not kept here: it is read from
/// `SQWRT_GOOGLE_CLIENT_SECRET`.
const CLIENT_ID: &str = "1071006060591-tmhssin2h21lcre235vtolojh4g403ep.apps.googleusercontent.com";
const CLIENT_SECRET_ENV: &str = "SQWRT_GOOGLE_CLIENT_SECRET";

/// The client secret, or why there is none. A fake token server needs none.
fn client_secret() -> Result<String, String> {
    match std::env::var(CLIENT_SECRET_ENV) {
        Ok(s) if !s.is_empty() => Ok(s),
        _ if AUTH_BASE.get().is_some() => Ok(String::new()),
        _ => Err(format!("set {CLIENT_SECRET_ENV} to the Antigravity app's OAuth client secret")),
    }
}
const SCOPES: &str = "openid \
                      https://www.googleapis.com/auth/aicode \
                      https://www.googleapis.com/auth/cloud-platform \
                      https://www.googleapis.com/auth/cclog \
                      https://www.googleapis.com/auth/experimentsandconfigs \
                      https://www.googleapis.com/auth/userinfo.email \
                      https://www.googleapis.com/auth/userinfo.profile";
const CALLBACK: &str = "/oauth2callback";
/// Tried first for the loopback callback; any free port works after it.
const PORT: u16 = 8085;
const REFRESH_AHEAD: u64 = 300;
const LOGIN_TIMEOUT: Duration = Duration::from_secs(600);
/// Onboarding a new account is a long-running operation; poll it by name.
const ONBOARD_POLLS: usize = 60;
const ONBOARD_INTERVAL: Duration = Duration::from_secs(1);

/// One signed-in Google account.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoogleToken {
    pub email: String,
    pub access_token: String,
    pub refresh_token: String,
    /// Unix seconds.
    pub expires_at: u64,
    /// The Cloud Code Assist project the account bills against; discovered
    /// on the first sign-in.
    #[serde(default)]
    pub project: String,
    /// The plan that pays, as the backend names it ("free plan", "Google AI
    /// Pro"). Empty until looked up; `unknown` when the backend did not say.
    #[serde(default)]
    pub tier: String,
}

impl std::fmt::Debug for GoogleToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GoogleToken").field("email", &self.email).field("project", &self.project).finish_non_exhaustive()
    }
}

impl GoogleToken {
    pub fn expires_soon(&self) -> bool {
        self.expires_at <= now() + REFRESH_AHEAD
    }

    /// The subscription that pays, in words worth showing. Accounts signed in
    /// before the plan was looked up say just that they are on a plan.
    pub fn plan(&self) -> &str {
        match self.tier.as_str() {
            "" | "unknown" => "Google plan",
            tier => tier,
        }
    }
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn random(n: usize) -> String {
    let mut buf = vec![0u8; n];
    getrandom::fill(&mut buf).expect("system randomness");
    URL_SAFE_NO_PAD.encode(buf)
}

/// What the browser brought back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Callback {
    pub code: String,
}

/// A sign-in in progress: the browser URL and the loopback listener.
pub struct Login {
    url: String,
    listener: TcpListener,
    redirect_uri: String,
    state: String,
    verifier: String,
    /// The account being signed in again, which the result must match.
    email: Option<String>,
}

impl Login {
    /// Prepare a sign-in: a new account, or `again` to renew one.
    pub async fn start(again: Option<&GoogleToken>) -> Result<Self> {
        let listener = match TcpListener::bind(("127.0.0.1", PORT)).await {
            Ok(l) => l,
            Err(_) => TcpListener::bind(("127.0.0.1", 0)).await.context("opening the local callback port")?,
        };
        let port = listener.local_addr()?.port();
        let redirect_uri = format!("http://127.0.0.1:{port}{CALLBACK}");
        let (state, verifier) = (random(24), random(48));
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));

        let mut params = vec![
            ("client_id", CLIENT_ID.to_owned()),
            ("response_type", "code".to_owned()),
            ("redirect_uri", redirect_uri.clone()),
            ("scope", SCOPES.to_owned()),
            ("state", state.clone()),
            ("code_challenge_method", "S256".to_owned()),
            ("code_challenge", challenge),
            // Offline is what hands back a refresh token; consent forces a new one.
            ("access_type", "offline".to_owned()),
            ("prompt", "consent".to_owned()),
        ];
        if let Some(t) = again {
            params.push(("login_hint", t.email.clone()));
        }
        let query: Vec<String> = params.iter().map(|(k, v)| format!("{k}={}", encode(v))).collect();
        Ok(Self {
            url: format!("{AUTHORIZE}?{}", query.join("&")),
            listener,
            redirect_uri,
            state,
            verifier,
            email: again.map(|t| t.email.clone()),
        })
    }

    /// Open this in the browser. It carries a login hint, so it is not for logs.
    pub fn url(&self) -> &str {
        &self.url
    }

    /// Wait for the browser to come back to the loopback address.
    pub async fn callback(&self) -> Result<Callback> {
        let wait = async {
            loop {
                let (mut sock, _) = self.listener.accept().await?;
                let mut buf = vec![0u8; 8192];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let head = String::from_utf8_lossy(&buf[..n]).into_owned();
                let target = head.split_whitespace().nth(1).unwrap_or("/").to_owned();
                let Some(query) = target.strip_prefix(CALLBACK).map(|q| q.trim_start_matches('?').to_owned()) else {
                    let _ = sock.write_all(b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n").await;
                    continue;
                };
                let result = self.parse(&query);
                let page = match &result {
                    Ok(_) => "<h3>Signed in. You can close this tab and go back to sqwrt.</h3>".to_owned(),
                    Err(e) => format!("<h3>Sign-in did not finish</h3><p>{}</p>", html(&format!("{e:#}"))),
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: text/html; charset=utf-8\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{page}",
                    page.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
                return result;
            }
        };
        tokio::time::timeout(LOGIN_TIMEOUT, wait).await.context("the sign-in timed out")?
    }

    /// The URL the browser was sent to, pasted by hand when the browser runs
    /// on another machine and cannot reach the loopback address.
    pub fn pasted(&self, url: &str) -> Result<Callback> {
        let query = url.split_once('?').map_or(url, |(_, q)| q);
        self.parse(query.trim())
    }

    fn parse(&self, query: &str) -> Result<Callback> {
        let params: HashMap<String, String> = query
            .split('&')
            .filter_map(|kv| kv.split_once('='))
            .map(|(k, v)| (decode(k), decode(v)))
            .collect();
        if params.get("state") != Some(&self.state) {
            bail!("the answer does not belong to this sign-in (state mismatch)");
        }
        if let Some(err) = params.get("error") {
            if err == "access_denied" {
                bail!("access was declined in the browser");
            }
            bail!("{err}: {}", params.get("error_description").map_or("", |d| d.as_str()));
        }
        let code = params.get("code").context("no authorization code in the answer")?.clone();
        Ok(Callback { code })
    }

    /// Exchange the code, find out who signed in and which project pays.
    pub async fn finish(self, http: &reqwest::Client, cb: Callback) -> Result<GoogleToken> {
        let secret = client_secret().map_err(anyhow::Error::msg)?;
        let form = [
            ("grant_type", "authorization_code"),
            ("client_id", CLIENT_ID),
            ("client_secret", &secret),
            ("code", &cb.code),
            ("code_verifier", &self.verifier),
            ("redirect_uri", &self.redirect_uri),
        ];
        let tokens = token_request(http, &form).await.map_err(|e| anyhow::anyhow!("{e}"))?;
        let refresh_token = tokens.refresh_token.context("Google did not return a refresh token; sign in again")?;
        let email = userinfo(http, &tokens.access_token).await?;
        if self.email.as_ref().is_some_and(|e| *e != email) {
            bail!("a different Google account signed in than the one being renewed");
        }
        let mut token = GoogleToken {
            email,
            access_token: tokens.access_token,
            refresh_token,
            expires_at: now() + tokens.expires_in.unwrap_or(3600),
            project: String::new(),
            tier: String::new(),
        };
        let plan = project(http, &token).await?;
        token.project = plan.project;
        token.tier = plan.tier;
        Ok(token)
    }
}

#[derive(Deserialize)]
struct Tokens {
    access_token: String,
    refresh_token: Option<String>,
    expires_in: Option<u64>,
}

/// Why a token request failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TokenError {
    /// The refresh token is gone for good: sign in again.
    SignInAgain(String),
    /// Network trouble or a server error; the tokens may still be fine.
    Temporary(String),
}

impl std::fmt::Display for TokenError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TokenError::SignInAgain(why) => write!(f, "signed out ({why}); sign in again in /providers"),
            TokenError::Temporary(why) => f.write_str(why),
        }
    }
}

async fn token_request(http: &reqwest::Client, form: &[(&str, &str)]) -> Result<Tokens, TokenError> {
    let resp = http.post(token_url()).form(form).send().await.map_err(|e| TokenError::Temporary(e.to_string()))?;
    let status = resp.status();
    let text = resp.text().await.map_err(|e| TokenError::Temporary(e.to_string()))?;
    if status.is_success() {
        return serde_json::from_str(&text).map_err(|e| TokenError::Temporary(format!("unexpected token answer: {e}")));
    }
    let v: Value = serde_json::from_str(&text).unwrap_or_default();
    let code = v["error"].as_str().unwrap_or("").to_owned();
    let detail = v["error_description"].as_str().unwrap_or(&code).to_owned();
    let dead = ["invalid_grant", "invalid_client", "unauthorized_client"];
    if status.is_client_error() && dead.contains(&code.as_str()) {
        Err(TokenError::SignInAgain(code))
    } else {
        Err(TokenError::Temporary(format!("HTTP {status}: {}", if detail.is_empty() { text } else { detail })))
    }
}

/// A new access token for `t`. Google keeps the refresh token.
pub async fn refresh(http: &reqwest::Client, t: &GoogleToken) -> Result<GoogleToken, TokenError> {
    let secret = client_secret().map_err(TokenError::Temporary)?;
    let form = [
        ("grant_type", "refresh_token"),
        ("client_id", CLIENT_ID),
        ("client_secret", &secret),
        ("refresh_token", t.refresh_token.as_str()),
    ];
    let tokens = token_request(http, &form).await?;
    let mut next = t.clone();
    next.access_token = tokens.access_token;
    next.expires_at = now() + tokens.expires_in.unwrap_or(3600);
    if let Some(refresh) = tokens.refresh_token {
        next.refresh_token = refresh;
    }
    Ok(next)
}

/// End the session on Google's side.
pub async fn revoke(http: &reqwest::Client, t: &GoogleToken) -> Result<()> {
    http.post("https://oauth2.googleapis.com/revoke").form(&[("token", t.refresh_token.as_str())]).send().await?.error_for_status()?;
    Ok(())
}

async fn userinfo(http: &reqwest::Client, access: &str) -> Result<String> {
    let v: Value = http
        .get("https://www.googleapis.com/oauth2/v3/userinfo")
        .bearer_auth(access)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    Ok(v["email"].as_str().map(str::to_owned).unwrap_or_else(|| "google-account".into()))
}

/// Antigravity CLI's release, as it appears in the user agent.
const CLI_VERSION: &str = "1.5.19";

/// Antigravity's client fingerprint. Cloud Code Assist keys both the model
/// catalogue and generation on it: a bare `antigravity` is served a catalogue
/// without Gemini 4, and generation for those models answers 404.
pub(crate) fn fingerprint(rb: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
    rb.header(
        "user-agent",
        format!("antigravity/cli/{CLI_VERSION} (aidev_client; os_type=linux; arch=amd64; auth_method=consumer)"),
    )
}

/// A call to the Cloud Code Assist backend.
async fn call(http: &reqwest::Client, base: &str, access: &str, method: &str, body: Value) -> Result<Value> {
    let resp = fingerprint(http.post(format!("{}/{method}", base.trim_end_matches('/'))).bearer_auth(access).json(&body))
        .send()
        .await?;
    let status = resp.status();
    let text = resp.text().await?;
    if !status.is_success() {
        bail!("{method}: HTTP {status}: {text}");
    }
    Ok(serde_json::from_str(&text).unwrap_or(Value::Null))
}

/// A long-running operation is fetched by the name it came back with.
async fn get(http: &reqwest::Client, base: &str, access: &str, name: &str) -> Result<Value> {
    let resp = fingerprint(http.get(format!("{}/{name}", base.trim_end_matches('/'))).bearer_auth(access)).send().await?;
    let status = resp.status();
    let text = resp.text().await?;
    if !status.is_success() {
        bail!("{name}: HTTP {status}: {text}");
    }
    Ok(serde_json::from_str(&text).unwrap_or(Value::Null))
}

/// What an account's plan gives it: the project it bills against, and the
/// plan's own name, for the user to see.
pub struct Plan {
    pub project: String,
    pub tier: String,
}

/// The project an account bills against: the one it already has, or a new
/// one made by onboarding it.
pub async fn project(http: &reqwest::Client, t: &GoogleToken) -> Result<Plan> {
    project_at(http, BASE, t).await
}

pub(crate) async fn project_at(http: &reqwest::Client, base: &str, t: &GoogleToken) -> Result<Plan> {
    // What the Gemini CLI identifies itself with; the backend uses it to pick
    // a tier, and an empty one gets no managed project at all.
    let metadata = json!({
        "ideType": "IDE_UNSPECIFIED",
        "platform": "PLATFORM_UNSPECIFIED",
        "pluginType": "GEMINI",
    });
    let access = t.access_token.as_str();
    let load = call(http, base, access, "v1internal:loadCodeAssist", json!({ "metadata": metadata })).await?;
    let tier = license(http, t).await.unwrap_or_else(|| tier_name(&load));
    let plan = |project: String| Plan { project, tier: tier.clone() };
    if let Some(p) = project_of(&load) {
        return Ok(plan(p));
    }
    // A project this account used before is remembered in its global setting.
    if let Ok(setting) = get(http, base, access, "v1internal:getCodeAssistGlobalUserSetting").await
        && let Some(p) = project_of(&setting)
    {
        return Ok(plan(p));
    }
    // The default tier, or the legacy one that expects a user's own project.
    let tier_id = load["allowedTiers"]
        .as_array()
        .and_then(|tiers| tiers.iter().find(|t| t["isDefault"].as_bool() == Some(true)).or_else(|| tiers.first()))
        .and_then(|t| t["id"].as_str())
        .unwrap_or("legacy-tier")
        .to_owned();
    // The free tier refuses a project in the request; a paid one needs ours,
    // which is exactly what is missing here, so neither is named.
    let mut op = call(http, base, access, "v1internal:onboardUser", json!({ "tierId": tier_id, "metadata": metadata })).await?;
    for _ in 0..ONBOARD_POLLS {
        if let Some(p) = project_of(&op) {
            return Ok(plan(p));
        }
        // Onboarding is done when the operation says so; asking the same
        // operation again is the whole wait.
        let Some(name) = op["name"].as_str().filter(|_| op["done"].as_bool() != Some(true)) else {
            break;
        };
        tokio::time::sleep(ONBOARD_INTERVAL).await;
        op = get(http, base, access, name).await?;
    }
    bail!("Google created no Cloud Code Assist project for this account (tier `{tier_id}`): loadCodeAssist {load}, onboardUser {op}")
}

/// The subscription the account actually pays for. `loadCodeAssist` does not
/// know it: it answers the free tier even for an account on Google AI Pro, so
/// the licence is asked for separately and wins when it names a plan.
pub async fn license(http: &reqwest::Client, t: &GoogleToken) -> Option<String> {
    let resp = fingerprint(http.get(format!("{}/v1alpha:fetchLicenses", licenses_url())).bearer_auth(&t.access_token))
        .send()
        .await
        .ok()?
        .error_for_status()
        .ok()?;
    let v: Value = resp.json().await.ok()?;
    v["licenses"].as_array()?.first()?["tierDisplayName"].as_str().filter(|n| !n.is_empty()).map(str::to_owned)
}

/// The plan an account is on, in words a user recognises. `loadCodeAssist`
/// names the free one after the product itself, which says nothing, and a
/// paid one after the subscription.
fn tier_name(load: &Value) -> String {
    let current = &load["currentTier"];
    if current["id"].as_str() == Some("free-tier") {
        return "free plan".to_owned();
    }
    for t in [&load["paidTier"], current] {
        if let Some(name) = t["name"].as_str().filter(|n| !n.is_empty()) {
            return name.to_owned();
        }
    }
    "unknown".to_owned()
}

/// The project id, wherever the answer put it: a bare string, or an object
/// with an `id`, at the top level or inside an operation's `response`.
fn project_of(v: &Value) -> Option<String> {
    let id = |p: &Value| {
        p.as_str()
            .or_else(|| p["id"].as_str())
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    v.get("cloudaicompanionProject")
        .and_then(id)
        .or_else(|| v.pointer("/response/cloudaicompanionProject").and_then(id))
}

/// The models this account may use. Cloud Code Assist wants the project the
/// account bills against, or it answers 403.
///
/// `fetchAvailableModels` is gated on the client fingerprint and is answered
/// 403 to an account it does not recognise; its quota buckets still name every
/// model the account may call, so they are the fallback.
pub async fn models(http: &reqwest::Client, base: &str, access: &str, project: &str) -> Result<Vec<ModelInfo>, LlmError> {
    let catalogue = call(http, base, access, "v1internal:fetchAvailableModels", json!({ "project": project }))
        .await
        .map_err(|e| LlmError::Transport(e.to_string()));
    let models = match catalogue {
        Ok(v) => from_catalogue(&v),
        Err(refused) => match call(http, base, access, "v1internal:retrieveUserQuota", json!({ "project": project })).await {
            Ok(v) => from_quota(&v),
            Err(_) => return Err(refused),
        },
    };
    if models.is_empty() {
        return Err(LlmError::Decode("the account lists no usable models".into()));
    }
    Ok(models)
}

fn from_catalogue(v: &Value) -> Vec<ModelInfo> {
    let mut out = Vec::new();
    let mut push = |id: &str, m: &Value| {
        if !callable(id, m) {
            return;
        }
        let name = m["displayName"].as_str().filter(|n| *n != id).map(str::to_owned);
        let context = m["maxTokens"].as_u64().or_else(|| m["maxInputTokens"].as_u64()).filter(|n| *n > 0);
        out.push(ModelInfo { id: id.to_owned(), name, context, ..Default::default() });
    };
    match &v["models"] {
        Value::Object(map) => {
            for (id, m) in map {
                push(id, m);
            }
        }
        Value::Array(items) => {
            for m in items {
                if let Some(id) = m["id"].as_str().or_else(|| m["name"].as_str()) {
                    push(id, m);
                }
            }
        }
        _ => {}
    }
    tidy(out)
}

/// Internal and not-provisioned entries are listed but cannot be called.
fn callable(id: &str, m: &Value) -> bool {
    m["isInternal"].as_bool() != Some(true) && !id.contains("-disabled") && !id.starts_with("tab_")
}

/// What the account has left of each model's quota, as Antigravity shows it:
/// the catalogue's `quotaInfo`, else the quota buckets.
pub async fn usage(http: &reqwest::Client, base: &str, access: &str, project: &str) -> Result<Usage, LlmError> {
    let body = json!({ "project": project });
    let v = match call(http, base, access, "v1internal:fetchAvailableModels", body.clone()).await {
        Ok(v) => v,
        Err(refused) => call(http, base, access, "v1internal:retrieveUserQuota", body)
            .await
            .map_err(|_| LlmError::Transport(refused.to_string()))?,
    };
    Ok(quota(&v))
}

/// Models that share a quota answer the same share and reset time; they are
/// one limit, named after them.
fn quota(v: &Value) -> Usage {
    let mut each: Vec<(String, &Value)> = Vec::new();
    match &v["models"] {
        Value::Object(map) => {
            for (id, m) in map.iter().filter(|(id, m)| callable(id, m)) {
                let name = m["displayName"].as_str().filter(|n| !n.is_empty()).unwrap_or(id);
                each.push((name.to_owned(), &m["quotaInfo"]));
            }
        }
        Value::Array(items) => {
            for m in items {
                if let Some(id) = m["id"].as_str().or_else(|| m["name"].as_str()).filter(|id| callable(id, m)) {
                    each.push((m["displayName"].as_str().unwrap_or(id).to_owned(), &m["quotaInfo"]));
                }
            }
        }
        _ => {}
    }
    for b in v["buckets"].as_array().into_iter().flatten() {
        if let Some(id) = b["modelId"].as_str().filter(|id| !id.is_empty() && !id.starts_with("tab_")) {
            each.push((id.to_owned(), b));
        }
    }
    each.sort_by(|a, b| a.0.cmp(&b.0));
    each.dedup_by(|a, b| a.0 == b.0);

    // A quota is its share left, in ten-thousandths, and its reset.
    type Quota = (i64, Option<u64>);
    let mut groups: Vec<(Quota, Vec<String>)> = Vec::new();
    for (name, q) in each {
        let reset = q["resetTime"].as_str().and_then(usage::time);
        // A spent quota leaves its share out, being zero, but keeps its reset.
        let Some(left) = usage::number(&q["remainingFraction"]).or(reset.map(|_| 0.0)) else { continue };
        let key = ((left * 10_000.0).round() as i64, reset);
        match groups.iter_mut().find(|(k, _)| *k == key) {
            Some((_, names)) => names.push(name),
            None => groups.push((key, vec![name])),
        }
    }
    let limits = groups
        .into_iter()
        .map(|((left, reset), names)| {
            let first_word = |n: &String| n.split_whitespace().next().unwrap_or_default().to_owned();
            let family = first_word(&names[0]);
            let name = match names.len() {
                1 => names[0].clone(),
                _ if !family.is_empty() && names.iter().all(|n| first_word(n) == family) => format!("{family} models"),
                n => format!("{} +{}", names[0], n - 1),
            };
            let mut limit = Limit::new(name, 100.0 - left as f64 / 100.0, reset);
            if names.len() > 1 {
                limit.shared = names;
            }
            limit
        })
        .collect();
    Usage { plan: None, limits }
}

/// `{"buckets": [{"modelId": "gemini-…", "remainingFraction": 0.8}, …]}`.
fn from_quota(v: &Value) -> Vec<ModelInfo> {
    let out = v["buckets"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|b| b["modelId"].as_str())
        .filter(|id| !id.is_empty() && !id.starts_with("tab_"))
        .map(|id| ModelInfo { id: id.to_owned(), ..Default::default() })
        .collect();
    tidy(out)
}

fn tidy(mut models: Vec<ModelInfo>) -> Vec<ModelInfo> {
    models.sort_by(|a, b| a.id.cmp(&b.id));
    models.dedup_by(|a, b| a.id == b.id);
    models
}

/// Gemini's request body, wrapped for Cloud Code Assist.
pub(crate) fn body(req: &Request, project: &str) -> Value {
    // Gemini has no tool call ids: a result is matched to its call by name.
    let mut names: HashMap<&str, &str> = HashMap::new();
    for m in &req.messages {
        for block in &m.content {
            if let ContentBlock::ToolUse { id, name, .. } = block {
                names.insert(id, name);
            }
        }
    }

    let mut contents = Vec::new();
    for m in &req.messages {
        let mut parts = Vec::new();
        for block in &m.content {
            match block {
                ContentBlock::Text { text } => parts.push(json!({ "text": text })),
                ContentBlock::ToolUse { name, input, .. } => {
                    let mut part = json!({ "functionCall": { "name": name, "args": input } });
                    if needs_signature(&req.model) {
                        let signature = signatures()
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .get(&call_key(name, input))
                            .cloned()
                            .unwrap_or_else(|| SKIP_SIGNATURE.to_owned());
                        part["thoughtSignature"] = signature.into();
                    }
                    parts.push(part);
                }
                ContentBlock::ToolResult { tool_use_id, content, is_error } => {
                    let name = names.get(tool_use_id.as_str()).copied().unwrap_or("tool");
                    let content = if *is_error { format!("[error] {content}") } else { content.clone() };
                    parts.push(json!({ "functionResponse": { "name": name, "response": { "content": content } } }));
                }
                // Gemini's thinking travels as the call's signature instead.
                ContentBlock::Reasoning(_) => {}
                ContentBlock::Image(i) => parts.push(json!({ "inlineData": { "mimeType": i.media_type, "data": i.data } })),
            }
        }
        if parts.is_empty() {
            continue;
        }
        contents.push(json!({
            "role": match m.role { Role::User => "user", Role::Assistant => "model" },
            "parts": parts,
        }));
    }

    let mut generation = json!({ "maxOutputTokens": req.max_tokens });
    match req.effort.map(|e| thinking(&req.model, e)) {
        Some(Thinking::Level(level)) => generation["thinkingConfig"] = json!({ "thinkingLevel": level }),
        // A budget is on top of the answer's room, not carved out of it.
        Some(Thinking::Budget(n)) => {
            generation["thinkingConfig"] = json!({ "thinkingBudget": n });
            generation["maxOutputTokens"] = (req.max_tokens + n).into();
        }
        Some(Thinking::None) | None => {}
    }
    let mut request = json!({ "contents": contents, "generationConfig": generation });
    if let Some(system) = &req.system {
        request["systemInstruction"] = json!({ "parts": [{ "text": system }] });
    }
    let mut tools = Vec::new();
    if !req.tools.is_empty() {
        let declarations: Vec<Value> = req
            .tools
            .iter()
            .map(|t| json!({ "name": t.name, "description": t.description, "parameters": t.input_schema }))
            .collect();
        tools.push(json!({ "functionDeclarations": declarations }));
    }
    // Grounding with Google Search: what it read comes back as the answer's groundingMetadata.
    if req.web_search {
        tools.push(json!({ "googleSearch": {} }));
    }
    if !tools.is_empty() {
        request["tools"] = tools.into();
    }
    json!({ "model": req.model, "project": project, "request": request })
}

/// The body for Gemini's own API: the same request, not wrapped, and with
/// the model's thoughts asked for, which it otherwise keeps to itself.
pub(crate) fn api_body(req: &Request) -> Value {
    let mut request = body(req, "")["request"].take();
    if let Some(thinking) = request["generationConfig"].get_mut("thinkingConfig") {
        thinking["includeThoughts"] = true.into();
    }
    request
}

/// Where Gemini's own API streams `model`'s answer.
pub(crate) fn api_path(model: &str) -> String {
    format!("models/{model}:streamGenerateContent?alt=sse")
}

/// The models an AI Studio key may talk to, page by page.
pub async fn api_models(http: &reqwest::Client, base: &str, key: &str) -> Result<Vec<ModelInfo>, LlmError> {
    let mut out = Vec::new();
    let mut page = String::new();
    loop {
        let mut url = format!("{}/models?pageSize=1000", base.trim_end_matches('/'));
        if !page.is_empty() {
            url.push_str(&format!("&pageToken={page}"));
        }
        let v = usage::fetch(crate::authorize(http.get(url), crate::Protocol::Gemini, key)).await?;
        out.extend(from_api_list(&v));
        match v["nextPageToken"].as_str().filter(|t| !t.is_empty()) {
            Some(next) => page = next.to_owned(),
            None => break,
        }
    }
    if out.is_empty() {
        return Err(LlmError::Decode("the key lists no models that answer in text".into()));
    }
    Ok(tidy(out))
}

/// `{"models": [{"name": "models/gemini-3-pro", "displayName": …,
/// "inputTokenLimit": 1048576, "supportedGenerationMethods": ["generateContent", …]}]}`;
/// what cannot generate content, embeddings and the like, stays out.
fn from_api_list(v: &Value) -> Vec<ModelInfo> {
    v["models"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|m| m["supportedGenerationMethods"].as_array().is_some_and(|ms| ms.iter().any(|x| x == "generateContent")))
        .filter_map(|m| {
            let id = m["name"].as_str()?.trim_start_matches("models/").to_owned();
            if !crate::discover::converses(&json!({ "id": id })) {
                return None;
            }
            let name = m["displayName"].as_str().filter(|n| *n != id).map(str::to_owned);
            let context = m["inputTokenLimit"].as_u64().filter(|n| *n > 0);
            Some(ModelInfo { id, name, context, ..Default::default() })
        })
        .collect()
}

/// How a Gemini model takes effort.
#[derive(Debug, PartialEq)]
enum Thinking {
    /// Gemini 3 and later: a named level.
    Level(&'static str),
    /// Gemini 2: a token budget for thinking.
    Budget(u32),
    /// Not a Gemini model (the other models Antigravity serves): leave it be.
    None,
}

fn thinking(model: &str, effort: Effort) -> Thinking {
    if model.starts_with("gemini-2") {
        return Thinking::Budget(match effort {
            Effort::Low => 1024,
            Effort::Medium => 8192,
            _ => 24_576,
        });
    }
    if !model.starts_with("gemini-") {
        return Thinking::None;
    }
    Thinking::Level(match effort {
        Effort::Low => "low",
        Effort::Medium => "medium",
        Effort::High => "high",
        Effort::XHigh | Effort::Max => "xhigh",
    })
}

/// The efforts a model offers through Cloud Code Assist.
pub(crate) fn efforts(model: &str) -> &'static [Effort] {
    const TWO: &[Effort] = &[Effort::Low, Effort::Medium, Effort::High];
    const LATER: &[Effort] = &[Effort::Low, Effort::Medium, Effort::High, Effort::XHigh];
    match thinking(model, Effort::Low) {
        Thinking::Budget(_) => TWO,
        Thinking::Level(_) => LATER,
        Thinking::None => &[],
    }
}

/// The error a mid-stream `error` event carries.
fn failure(err: &Value) -> LlmError {
    let code = err["status"].as_str().or(err["code"].as_str()).unwrap_or("error");
    let message = err["message"].as_str().unwrap_or("");
    LlmError::Api { status: err["code"].as_u64().unwrap_or(200) as u16, body: format!("{code}: {message}") }
}

pub(crate) fn parse(resp: reqwest::Response) -> futures::stream::BoxStream<'static, Result<StreamEvent, LlmError>> {
    use eventsource_stream::Eventsource;
    use futures::StreamExt;

    Box::pin(async_stream::try_stream! {
        let mut events = resp.bytes_stream().eventsource();
        let mut calls: Vec<(String, Value)> = Vec::new();
        let mut stop = StopReason::EndTurn;
        let mut usage: Option<sqwrt_llm::Tokens> = None;
        let mut finished = false;

        while let Some(ev) = events.next().await {
            let ev = ev.map_err(|e| LlmError::Transport(e.to_string()))?;
            if ev.data == "[DONE]" {
                break;
            }
            let v: Value = serde_json::from_str(&ev.data).map_err(|e| LlmError::Decode(e.to_string()))?;
            if let Some(err) = v.get("error") {
                Err::<(), _>(failure(err))?;
            }
            // Each event wraps the candidate in `response`; some servers send it bare.
            let r = if v.get("response").is_some() { &v["response"] } else { &v };
            for candidate in r["candidates"].as_array().into_iter().flatten() {
                for part in candidate["content"]["parts"].as_array().into_iter().flatten() {
                    // A part marked as a thought is thinking, not the answer.
                    if let Some(text) = part["text"].as_str().filter(|t| !t.is_empty()) {
                        if part["thought"].as_bool() == Some(true) {
                            yield StreamEvent::ReasoningDelta(text.to_owned());
                        } else {
                            yield StreamEvent::TextDelta(text.to_owned());
                        }
                    }
                    if let Some(call) = part.get("functionCall") {
                        let name = call["name"].as_str().unwrap_or("").to_owned();
                        let args = call.get("args").cloned().unwrap_or_else(|| json!({}));
                        if let Some(signature) = part["thoughtSignature"].as_str() {
                            remember_signature(&name, &args, signature);
                        }
                        calls.push((name, args));
                    }
                }
                for source in grounding(&candidate["groundingMetadata"]) {
                    yield StreamEvent::Source(source);
                }
                if candidate["finishReason"].is_string() {
                    finished = true;
                }
                match candidate["finishReason"].as_str() {
                    Some("MAX_TOKENS") => stop = StopReason::MaxTokens,
                    Some("STOP") | None => {}
                    Some(other) => stop = StopReason::Other(other.to_owned()),
                }
            }
            // The prompt count includes the cached part; thoughts are
            // counted apart from the answer but paid as output.
            if let Some(u) = r.get("usageMetadata").filter(|u| u.is_object()) {
                let n = |k: &str| u[k].as_u64().unwrap_or(0);
                usage = Some(sqwrt_llm::Tokens {
                    input: n("promptTokenCount"),
                    output: n("candidatesTokenCount") + n("thoughtsTokenCount"),
                    cache_read: n("cachedContentTokenCount"),
                    cache_write: 0,
                });
            }
        }
        // A connection cut mid-answer must not pass for a finished one.
        if !finished {
            Err::<(), _>(LlmError::Transport("the stream ended before the answer did".into()))?;
        }

        if let Some(usage) = usage {
            yield StreamEvent::Usage(usage);
        }
        let has_calls = !calls.is_empty();
        for (index, (name, args)) in calls.into_iter().enumerate() {
            yield finish_tool_call(String::new(), name, &args.to_string(), index as u64);
        }
        if has_calls && stop == StopReason::EndTurn {
            stop = StopReason::ToolUse;
        }
        yield StreamEvent::Done { stop };
    })
}

/// The pages a grounded answer drew on, each with the first passage of the
/// answer that rests on it. Their URLs redirect through Google to the page.
fn grounding(meta: &Value) -> Vec<sqwrt_llm::Source> {
    let chunks = meta["groundingChunks"].as_array().map(Vec::as_slice).unwrap_or_default();
    let mut out: Vec<sqwrt_llm::Source> = chunks
        .iter()
        .map(|c| sqwrt_llm::Source {
            url: c["web"]["uri"].as_str().unwrap_or_default().to_owned(),
            title: c["web"]["title"].as_str().unwrap_or_default().to_owned(),
            snippet: String::new(),
        })
        .collect();
    for support in meta["groundingSupports"].as_array().into_iter().flatten() {
        let text = support["segment"]["text"].as_str().unwrap_or_default();
        for i in support["groundingChunkIndices"].as_array().into_iter().flatten().filter_map(Value::as_u64) {
            if let Some(s) = out.get_mut(i as usize).filter(|s| s.snippet.is_empty()) {
                s.snippet = text.to_owned();
            }
        }
    }
    out.retain(|s| !s.url.is_empty());
    out
}

/// What a Cloud Code Assist error means for the user, when it is known.
pub fn explain(body: &str) -> Option<String> {
    if body.contains("RESOURCE_EXHAUSTED") {
        return Some(format!("Google plan limit reached · see limits: {USAGE_URL}"));
    }
    None
}

fn encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < bytes.len() => {
                match u8::from_str_radix(&s[i + 1..i + 3], 16) {
                    Ok(b) => {
                        out.push(b);
                        i += 2;
                    }
                    Err(_) => out.push(b'%'),
                }
            }
            b => out.push(b),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn html(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

#[cfg(test)]
mod tests {
    use sqwrt_llm::{Message, ToolSpec};

    use super::*;

    fn request() -> Request {
        Request {
            model: "gemini-3-pro".into(),
            system: Some("be brief".into()),
            messages: vec![
                Message::user_text("hi"),
                Message {
                    role: Role::Assistant,
                    content: vec![
                        ContentBlock::Text { text: "looking".into() },
                        ContentBlock::ToolUse { id: "call_1".into(), name: "bash".into(), input: json!({ "command": "ls" }) },
                    ],
                },
                Message {
                    role: Role::User,
                    content: vec![ContentBlock::ToolResult { tool_use_id: "call_1".into(), content: "a.txt".into(), is_error: true }],
                },
            ],
            tools: vec![ToolSpec { name: "bash".into(), description: "run".into(), input_schema: json!({ "type": "object" }) }],
            max_tokens: 100,
            effort: None,
            cache_key: None,
            web_search: false,
        }
    }

    #[test]
    fn effort_becomes_a_level_or_a_budget() {
        let config = |model: &str, effort| {
            let req = Request { model: model.into(), effort: Some(effort), ..request() };
            body(&req, "p")["request"]["generationConfig"].clone()
        };
        assert_eq!(config("gemini-4-hydrogen", Effort::XHigh)["thinkingConfig"], json!({ "thinkingLevel": "xhigh" }));
        let two = config("gemini-2.5-pro", Effort::Low);
        assert_eq!((two["thinkingConfig"]["thinkingBudget"].as_u64(), two["maxOutputTokens"].as_u64()), (Some(1024), Some(1124)));
        assert!(config("claude-sonnet-5", Effort::High).get("thinkingConfig").is_none());
        assert!(body(&request(), "p")["request"]["generationConfig"].get("thinkingConfig").is_none());
        assert_eq!(efforts("gemini-3-pro").last(), Some(&Effort::XHigh));
        assert!(efforts("gpt-oss-120b").is_empty());
    }

    #[test]
    fn wraps_the_body_for_cloud_code_assist() {
        let wrapped = body(&request(), "proj-1");
        assert_eq!((wrapped["model"].as_str(), wrapped["project"].as_str()), (Some("gemini-3-pro"), Some("proj-1")));
        let req = &wrapped["request"];
        assert_eq!(req["contents"][0]["role"], "user");
        assert_eq!(req["contents"][1]["parts"][1]["functionCall"]["name"], "bash");
        // Gemini 4 and 3 refuse a replayed call that lost its signature.
        assert_eq!(req["contents"][1]["parts"][1]["thoughtSignature"], SKIP_SIGNATURE);
        remember_signature("bash", &json!({ "command": "ls" }), "sig-1");
        assert_eq!(body(&request(), "proj-1")["request"]["contents"][1]["parts"][1]["thoughtSignature"], "sig-1");
        // The tool result names its call, which is all Gemini matches on.
        assert_eq!(req["contents"][2]["parts"][0]["functionResponse"]["name"], "bash");
        assert!(req["contents"][2]["parts"][0]["functionResponse"]["response"]["content"].as_str().unwrap().starts_with("[error]"));
        assert_eq!(req["systemInstruction"]["parts"][0]["text"], "be brief");
        assert_eq!(req["tools"][0]["functionDeclarations"][0]["name"], "bash");
        assert_eq!(req["generationConfig"]["maxOutputTokens"], 100);
    }

    #[tokio::test]
    async fn first_sign_in_url_and_callback() {
        let login = Login::start(None).await.unwrap();
        let url = login.url().to_owned();
        assert!(url.starts_with(AUTHORIZE), "{url}");
        for part in ["client_id=1071006060591", "code_challenge_method=S256", "access_type=offline", "prompt=consent"] {
            assert!(url.contains(part), "{part} in {url}");
        }
        assert!(url.contains("cloud-platform"));

        let state = login.state.clone();
        assert!(login.pasted("http://127.0.0.1/x?code=c&state=nope").is_err());
        assert_eq!(login.pasted(&format!("?code=c&state={state}")).unwrap().code, "c");
        let denied = login.pasted(&format!("?error=access_denied&state={state}")).unwrap_err();
        assert!(format!("{denied}").contains("declined"));
    }

    #[test]
    fn the_plan_is_named_the_way_a_user_knows_it() {
        let free = json!({ "currentTier": { "id": "free-tier", "name": "Antigravity" } });
        assert_eq!(tier_name(&free), "free plan");
        let pro = json!({ "currentTier": { "id": "standard-tier" }, "paidTier": { "id": "g1-pro-tier", "name": "Google AI Pro" } });
        assert_eq!(tier_name(&pro), "Google AI Pro");
        // The paid tier wins when both are named; a nameless one says so.
        let both = json!({ "currentTier": { "id": "standard-tier", "name": "Antigravity" }, "paidTier": { "name": "Google AI Ultra" } });
        assert_eq!(tier_name(&both), "Google AI Ultra");
        assert_eq!(tier_name(&json!({})), "unknown");
    }

    #[test]
    fn quota_errors_are_recognised() {
        assert!(explain(r#"{"error":{"code":429,"status":"RESOURCE_EXHAUSTED","message":"Quota exceeded"}}"#).is_some());
        assert_eq!(explain(r#"{"error":{"code":400,"status":"INVALID_ARGUMENT"}}"#), None);
    }

    #[tokio::test]
    async fn usage_counts_cache_and_thoughts_and_a_cut_stream_is_an_error() {
        let done = concat!(
            "data: {\"response\":{\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"hi\"}]},\"finishReason\":\"STOP\"}],",
            "\"usageMetadata\":{\"promptTokenCount\":40,\"cachedContentTokenCount\":30,\"candidatesTokenCount\":2,\"thoughtsTokenCount\":5}}}\n\n",
        );
        let events = crate::collect(parse(crate::sse(done).await)).await;
        assert_eq!(events[1], Ok(StreamEvent::Usage(sqwrt_llm::Tokens { input: 40, output: 7, cache_read: 30, cache_write: 0 })));
        assert_eq!(events[2], Ok(StreamEvent::Done { stop: StopReason::EndTurn }));

        let cut = "data: {\"response\":{\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"hi\"}]}}]}}\n\n";
        let events = crate::collect(parse(crate::sse(cut).await)).await;
        assert!(matches!(events.last(), Some(Err(e)) if e.starts_with("transport error")), "{events:?}");
    }

    #[test]
    fn images_go_inline() {
        let req = Request { messages: vec![Message::user("look", vec![sqwrt_llm::Image { media_type: "image/png".into(), data: "AAAA".into() }])], ..request() };
        let parts = &body(&req, "p")["request"]["contents"][0]["parts"];
        assert_eq!(parts[1], json!({ "inlineData": { "mimeType": "image/png", "data": "AAAA" } }));
    }

    #[test]
    fn models_that_share_a_quota_are_one_limit() {
        let week = "2026-12-07T00:00:00Z";
        let v = json!({ "models": {
            "gemini-4-hydrogen": { "displayName": "Gemini 4 Hydrogen", "quotaInfo": { "remainingFraction": 0.75, "resetTime": week } },
            "gemini-4-neon": { "displayName": "Gemini 4 Neon", "quotaInfo": { "remainingFraction": 0.75, "resetTime": week } },
            "claude-opus-5": { "displayName": "Claude Opus 5", "quotaInfo": { "resetTime": "2026-12-01T05:00:00Z" } },
            "chat_internal": { "isInternal": true, "quotaInfo": { "remainingFraction": 1 } },
            "no-quota": { "displayName": "No quota" },
        } });
        let read: Vec<_> = quota(&v).limits.into_iter().map(|l| (l.name, l.used, l.shared)).collect();
        assert_eq!(read, [
            ("Claude Opus 5".to_owned(), 100.0, vec![]),
            ("Gemini models".to_owned(), 25.0, vec!["Gemini 4 Hydrogen".to_owned(), "Gemini 4 Neon".to_owned()]),
        ], "a spent quota leaves its share out but not its reset");
        let buckets = json!({ "buckets": [{ "modelId": "gemini-3-pro", "remainingFraction": 0.5, "resetTime": week }] });
        assert_eq!(quota(&buckets).limits[0].used, 50.0);
    }

    #[test]
    fn gemini_api_lists_what_generates_and_takes_the_body_unwrapped() {
        let v = json!({ "models": [
            { "name": "models/gemini-3-pro", "displayName": "Gemini 3 Pro", "inputTokenLimit": 1_048_576, "supportedGenerationMethods": ["generateContent", "countTokens"] },
            { "name": "models/gemini-embedding-001", "supportedGenerationMethods": ["embedContent"] },
            { "name": "models/imagen-4", "supportedGenerationMethods": ["generateContent"] },
        ] });
        let read: Vec<_> = from_api_list(&v).into_iter().map(|m| (m.id, m.name, m.context)).collect();
        assert_eq!(read, [("gemini-3-pro".to_owned(), Some("Gemini 3 Pro".to_owned()), Some(1_048_576))]);

        let req = Request { effort: Some(Effort::High), ..request() };
        let b = api_body(&req);
        assert!(b.get("project").is_none() && b["contents"].is_array(), "not wrapped: {b}");
        assert_eq!(b["generationConfig"]["thinkingConfig"]["includeThoughts"], true);
        assert_eq!(api_path("gemini-3-pro"), "models/gemini-3-pro:streamGenerateContent?alt=sse");
    }

    #[tokio::test]
    async fn grounding_with_search_names_its_pages_with_what_rests_on_them() {
        let req = Request { web_search: true, tools: vec![], ..request() };
        assert_eq!(body(&req, "p")["request"]["tools"], json!([{ "googleSearch": {} }]));
        assert_eq!(body(&request(), "p")["request"]["tools"].as_array().unwrap().len(), 1, "no search unless asked");

        let stream = concat!(
            "data: {\"response\":{\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"A converter.\"}]},\"finishReason\":\"STOP\",",
            "\"groundingMetadata\":{\"webSearchQueries\":[\"htmd\"],",
            "\"groundingChunks\":[{\"web\":{\"uri\":\"https://vertexaisearch.cloud.google.com/grounding-api-redirect/a\",\"title\":\"docs.rs\"}},{\"web\":{\"uri\":\"https://vertexaisearch.cloud.google.com/grounding-api-redirect/b\",\"title\":\"github.com\"}}],",
            "\"groundingSupports\":[{\"segment\":{\"text\":\"A converter.\"},\"groundingChunkIndices\":[1]}]}}]}}\n\n",
        );
        let events = crate::collect(parse(crate::sse(stream).await)).await;
        let page = |id: &str, title: &str, snippet: &str| {
            Ok(StreamEvent::Source(sqwrt_llm::Source {
                url: format!("https://vertexaisearch.cloud.google.com/grounding-api-redirect/{id}"),
                title: title.into(),
                snippet: snippet.into(),
            }))
        };
        assert_eq!(
            events,
            vec![
                Ok(StreamEvent::TextDelta("A converter.".into())),
                page("a", "docs.rs", ""),
                page("b", "github.com", "A converter."),
                Ok(StreamEvent::Done { stop: StopReason::EndTurn }),
            ]
        );
    }
}
