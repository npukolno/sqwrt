//! Kiro accounts signed in the way `kiro-cli login` does, and used against
//! the Kiro Runtime Service — so a Kiro subscription pays instead of an API
//! key.
//!
//! One browser page, `app.kiro.dev/signin`, offers every way in: Google,
//! GitHub, AWS Builder ID, IAM Identity Center and an organisation's own
//! OIDC provider. It redirects back to a loopback listener with a
//! `login_option` saying which it was, and the ones that are not social need
//! a second leg of their own — the browser is sent straight on to it from
//! the same listener.
//!
//! The chat request is JSON; the answer is an AWS binary event stream.

use std::collections::HashMap;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqwrt_llm::{ContentBlock, Effort, LlmError, Reasoning, ReasoningFormat, Request, Role, StopReason, StreamEvent};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use crate::usage::{self, Limit, Usage};
use crate::{ModelInfo, finish_tool_call};

/// The sign-in page that offers every method; also the provider's base URL,
/// which the runtime host is derived from per account.
pub const PORTAL: &str = "https://app.kiro.dev/signin";
/// The default runtime host, and the provider's stored base URL. The region
/// that actually answers comes from the account's profile ARN.
pub const BASE: &str = "https://runtime.us-east-1.kiro.dev";
/// Where users see what is left of their plan.
pub const USAGE_URL: &str = "https://app.kiro.dev/account";
/// Kiro's own auth service, which mints tokens for Google and GitHub.
const AUTH: &str = "https://prod.us-east-1.auth.desktop.kiro.dev";
/// AWS Builder ID's start URL; an Identity Center has its own.
const BUILDER_START: &str = "https://view.awsapps.com/start";

static AUTH_BASE: std::sync::OnceLock<String> = std::sync::OnceLock::new();
static API_BASE: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// Point token requests at a fake server. Tests only.
#[doc(hidden)]
pub fn use_auth_server_for_tests(base: String) {
    let _ = AUTH_BASE.set(base);
}

/// Point the runtime and control plane at a fake server. Tests only.
#[doc(hidden)]
pub fn use_api_server_for_tests(base: String) {
    let _ = API_BASE.set(base);
}

fn auth_base() -> &'static str {
    AUTH_BASE.get().map_or(AUTH, |b| b.as_str())
}

fn oidc_base(region: &str) -> String {
    match API_BASE.get() {
        Some(b) => b.clone(),
        None => format!("https://oidc.{region}.amazonaws.com"),
    }
}

/// The profile every social account bills against, shipped in kiro-cli and
/// in the sign-in portal alike.
const SOCIAL_PROFILE: &str = "arn:aws:codewhisperer:us-east-1:699475941385:profile/EHGA3GRVQMUK";
/// The same, for AWS Builder ID.
const BUILDER_PROFILE: &str = "arn:aws:codewhisperer:us-east-1:638616132270:profile/AAAACCCCXXXX";

/// The scopes a Builder ID or Identity Center registration asks for.
const SSO_SCOPES: [&str; 5] = [
    "codewhisperer:completions",
    "codewhisperer:analysis",
    "codewhisperer:conversations",
    "codewhisperer:transformations",
    "codewhisperer:taskassist",
];

/// The ports Kiro tells administrators to register for their IdP, in the
/// order it tries them. An external provider accepts no others, so the
/// listener takes the first of these that is free rather than any port.
const PORTS: [u16; 10] = [3128, 4649, 6588, 8008, 9091, 49153, 50153, 51153, 52153, 53153];

const CALLBACK: &str = "/oauth/callback";
/// Where the portal sends everything that needs a second leg.
const SIGNIN_CALLBACK: &str = "/signin/callback";
const REFRESH_AHEAD: u64 = 180;
const LOGIN_TIMEOUT: Duration = Duration::from_secs(900);

/// How an account signs in, which decides how it is renewed and what the
/// requests must say about it.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "method", rename_all = "snake_case")]
pub enum Auth {
    /// Google or GitHub, through Kiro's own auth service.
    Social { provider: String },
    /// AWS Builder ID or an IAM Identity Center, through AWS SSO OIDC. The
    /// client registration is this account's own, so renewing it cannot
    /// disturb the Kiro IDE's or kiro-cli's session.
    Sso {
        client_id: String,
        client_secret: String,
        /// The region of `oidc.{region}.amazonaws.com`, not of the runtime.
        region: String,
        start_url: String,
    },
    /// An organisation's own OIDC provider (Entra, Okta).
    ExternalIdp { client_id: String, token_endpoint: String, issuer: String, scopes: String },
}

impl Auth {
    /// The `TokenType` header the runtime and control plane want, when they
    /// want one: a social token is sent without it.
    fn token_type(&self) -> Option<&'static str> {
        match self {
            Auth::Social { .. } => None,
            Auth::Sso { .. } => Some("SSO_OIDC"),
            Auth::ExternalIdp { .. } => Some("EXTERNAL_IDP"),
        }
    }

    /// How the account is named where a user sees it.
    fn how(&self) -> String {
        match self {
            Auth::Social { provider } => provider.clone(),
            Auth::Sso { start_url, .. } if start_url == BUILDER_START => "AWS Builder ID".into(),
            Auth::Sso { .. } => "IAM Identity Center".into(),
            Auth::ExternalIdp { .. } => "your organization".into(),
        }
    }
}

/// One signed-in Kiro account.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KiroToken {
    pub email: String,
    pub auth: Auth,
    pub access_token: String,
    pub refresh_token: String,
    /// Unix seconds.
    pub expires_at: u64,
    /// The profile the account bills against; its region picks the hosts.
    pub profile_arn: String,
    /// The subscription that pays, as the control plane names it. Empty
    /// until looked up.
    #[serde(default)]
    pub plan_name: String,
}

impl std::fmt::Debug for KiroToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KiroToken").field("email", &self.email).field("profile", &self.profile_arn).finish_non_exhaustive()
    }
}

impl KiroToken {
    pub fn expires_soon(&self) -> bool {
        self.expires_at <= now() + REFRESH_AHEAD
    }

    /// The subscription that pays, in words worth showing.
    pub fn plan(&self) -> String {
        match self.plan_name.as_str() {
            "" => format!("Kiro plan · {}", self.auth.how()),
            plan => format!("{plan} · {}", self.auth.how()),
        }
    }

    /// The region that answers for this account: the one inside the profile
    /// ARN, which is where its Q Developer profile lives.
    pub fn region(&self) -> &str {
        self.profile_arn.split(':').nth(3).filter(|r| !r.is_empty()).unwrap_or("us-east-1")
    }

    /// Where chat goes.
    pub fn runtime(&self) -> String {
        match API_BASE.get() {
            Some(b) => b.clone(),
            None => format!("https://runtime.{}.kiro.dev", self.region()),
        }
    }

    /// Where models, usage and profiles come from.
    pub fn management(&self) -> String {
        match API_BASE.get() {
            Some(b) => b.clone(),
            None => format!("https://management.{}.kiro.dev", self.region()),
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

fn challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

/// What the browser brought back: a code, and for a social sign-in the
/// option it was for, which the token exchange has to repeat verbatim.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Callback {
    code: String,
    social: Option<String>,
}

/// The second leg a non-social sign-in needs after the portal: its own
/// OAuth flow, against AWS or the organisation's provider.
#[derive(Clone)]
enum Leg {
    Sso { client_id: String, client_secret: String, region: String, start_url: String, verifier: String, state: String },
    Idp { client_id: String, token_endpoint: String, issuer: String, scopes: String, verifier: String, state: String },
}

/// A sign-in in progress: the portal URL and the loopback listener that
/// every leg comes back to.
pub struct Login {
    url: String,
    listener: TcpListener,
    origin: String,
    state: String,
    verifier: String,
    http: reqwest::Client,
    /// Set when the portal handed the sign-in on to a second leg.
    leg: std::sync::Mutex<Option<Leg>>,
    /// The account being signed in again, which the result must match.
    email: Option<String>,
}

impl Login {
    /// Prepare a sign-in: a new account, or `again` to renew one.
    pub async fn start(http: &reqwest::Client, again: Option<&KiroToken>) -> Result<Self> {
        let mut listener = None;
        for port in PORTS {
            if let Ok(l) = TcpListener::bind(("127.0.0.1", port)).await {
                listener = Some(l);
                break;
            }
        }
        let listener = match listener {
            Some(l) => l,
            // Only an organisation's own provider insists on a registered
            // port; everything else takes any, so a busy machine still works.
            None => TcpListener::bind(("127.0.0.1", 0)).await.context("opening the local callback port")?,
        };
        let port = listener.local_addr()?.port();
        let origin = format!("http://localhost:{port}");
        let (state, verifier) = (random(24), random(32));
        let params = [
            ("state", state.clone()),
            ("code_challenge", challenge(&verifier)),
            ("code_challenge_method", "S256".to_owned()),
            ("redirect_uri", origin.clone()),
            // What kiro-cli itself says it is; the portal maps it to KiroCLI.
            ("redirect_from", "kirocli".to_owned()),
        ];
        let query: Vec<String> = params.iter().map(|(k, v)| format!("{k}={}", encode(v))).collect();
        Ok(Self {
            url: format!("{PORTAL}?{}", query.join("&")),
            listener,
            origin,
            state,
            verifier,
            http: http.clone(),
            leg: std::sync::Mutex::new(None),
            email: again.map(|t| t.email.clone()),
        })
    }

    pub fn url(&self) -> &str {
        &self.url
    }

    /// Wait for the browser. A sign-in that is not social comes back twice:
    /// once from the portal saying which way the user chose, and once from
    /// that way's own provider, which the first answer sends the browser on
    /// to.
    pub async fn callback(&self) -> Result<Callback> {
        let wait = async {
            loop {
                let (mut sock, _) = self.listener.accept().await?;
                let mut buf = vec![0u8; 16384];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let head = String::from_utf8_lossy(&buf[..n]).into_owned();
                let target = head.split_whitespace().nth(1).unwrap_or("/").to_owned();
                let (path, query) = target.split_once('?').unwrap_or((target.as_str(), ""));
                if path != CALLBACK && path != SIGNIN_CALLBACK {
                    let _ = sock.write_all(b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n").await;
                    continue;
                }
                match self.arrived(query).await {
                    // Done: tell the portal to show that it worked.
                    Ok(Arrived::Done(cb)) => {
                        let _ = sock.write_all(redirect(&format!("{PORTAL}?auth_status=success&redirect_from=kirocli")).as_bytes()).await;
                        return Ok(cb);
                    }
                    // The user picked a way in that has its own sign-in: the
                    // browser goes straight there.
                    Ok(Arrived::GoOn(url)) => {
                        let _ = sock.write_all(redirect(&url).as_bytes()).await;
                    }
                    Err(e) => {
                        let message = format!("{e:#}");
                        let url = format!("{PORTAL}?auth_status=error&error_message={}", encode(&message));
                        let _ = sock.write_all(redirect(&url).as_bytes()).await;
                        return Err(e);
                    }
                }
            }
        };
        tokio::time::timeout(LOGIN_TIMEOUT, wait).await.context("the sign-in timed out")?
    }

    /// The URL the browser ended up on, pasted by hand when the browser runs
    /// on another machine. Only a social sign-in can finish this way: the
    /// others need the browser to follow a second redirect.
    pub fn pasted(&self, url: &str) -> Result<Callback> {
        let query = url.split_once('?').map_or(url, |(_, q)| q);
        let params = params(query.trim());
        match params.get("login_option").map(String::as_str) {
            Some("google") | Some("github") | None => {}
            Some(other) => bail!("`{other}` has to finish in the browser; sqwrt cannot carry it on from a pasted address"),
        }
        self.social(&params).or_else(|e| match self.leg.lock().unwrap().clone() {
            Some(_) => self.second(&params),
            None => Err(e),
        })
    }

    async fn arrived(&self, query: &str) -> Result<Arrived> {
        let params = params(query);
        if let Some(err) = params.get("error") {
            let detail = params.get("error_description").map_or("", |d| d.as_str());
            bail!("{err}{}{detail}", if detail.is_empty() { "" } else { ": " });
        }
        // No option means this is the second leg coming back.
        let Some(option) = params.get("login_option").cloned() else {
            return self.second(&params).map(Arrived::Done);
        };
        match option.as_str() {
            "google" | "github" => self.social(&params).map(Arrived::Done),
            "builderid" | "awsidc" => self.start_sso(&params).await.map(Arrived::GoOn),
            "external_idp" => self.start_idp(&params).await.map(Arrived::GoOn),
            "internal" => bail!("that sign-in is for Amazon employees only"),
            other => bail!("unknown sign-in option `{other}`"),
        }
    }

    /// Google and GitHub: the portal already has the code.
    fn social(&self, params: &HashMap<String, String>) -> Result<Callback> {
        if params.get("state") != Some(&self.state) {
            bail!("the answer does not belong to this sign-in (state mismatch)");
        }
        let code = params.get("code").context("no authorization code in the answer")?.clone();
        let social = params.get("login_option").cloned().unwrap_or_else(|| "google".into());
        Ok(Callback { code, social: Some(social) })
    }

    /// Builder ID and Identity Center: register a client of our own, then
    /// send the browser to AWS.
    async fn start_sso(&self, params: &HashMap<String, String>) -> Result<String> {
        if params.get("state") != Some(&self.state) {
            bail!("the answer does not belong to this sign-in (state mismatch)");
        }
        let start_url = params.get("issuer_url").cloned().unwrap_or_else(|| BUILDER_START.to_owned());
        let region = params.get("idc_region").cloned().unwrap_or_else(|| "us-east-1".into());
        let redirect_uri = self.sso_redirect();
        // sqwrt's own registration, so renewing this account's token can
        // never cost the Kiro IDE or kiro-cli theirs.
        let body = json!({
            "clientName": "sqwrt",
            "clientType": "public",
            "scopes": SSO_SCOPES,
            "grantTypes": ["authorization_code", "refresh_token"],
            "redirectUris": [redirect_uri],
            "issuerUrl": start_url,
        });
        let registered: Value = post_json(&self.http, &format!("{}/client/register", oidc_base(&region)), &body)
            .await
            .context("registering sqwrt with AWS")?;
        let client_id = registered["clientId"].as_str().context("AWS returned no client id")?.to_owned();
        let client_secret = registered["clientSecret"].as_str().unwrap_or_default().to_owned();
        let (verifier, state) = (random(32), random(24));
        let authorize = format!(
            "{}/authorize?response_type=code&client_id={}&redirect_uri={}&scopes={}&state={}&code_challenge={}&code_challenge_method=S256",
            oidc_base(&region),
            encode(&client_id),
            encode(&redirect_uri),
            encode(&SSO_SCOPES.join(",")),
            encode(&state),
            challenge(&verifier),
        );
        *self.leg.lock().unwrap() =
            Some(Leg::Sso { client_id, client_secret, region, start_url, verifier, state });
        Ok(authorize)
    }

    /// An organisation's own provider: discover it, then send the browser there.
    async fn start_idp(&self, params: &HashMap<String, String>) -> Result<String> {
        let issuer = params.get("issuer_url").context("the portal named no OIDC issuer")?.clone();
        let client_id = params.get("client_id").context("the portal named no OIDC client")?.clone();
        let scopes = params.get("scopes").context("the portal named no OIDC scopes")?.clone();
        if !issuer.starts_with("https://") {
            bail!("the OIDC issuer `{issuer}` is not https");
        }
        let discovery: Value = self
            .http
            .get(format!("{}/.well-known/openid-configuration", issuer.trim_end_matches('/')))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        // The issuer must answer for itself, or the token endpoint is not
        // the one this organisation's tokens belong to.
        if discovery["issuer"].as_str().unwrap_or_default().trim_end_matches('/') != issuer.trim_end_matches('/') {
            bail!("{issuer} describes a different issuer; refusing to send a sign-in there");
        }
        let endpoint = |k: &str| -> Result<String> {
            let url = discovery[k].as_str().unwrap_or_default();
            if !url.starts_with("https://") {
                bail!("{issuer} has no https {k}");
            }
            Ok(url.to_owned())
        };
        let (authorization_endpoint, token_endpoint) = (endpoint("authorization_endpoint")?, endpoint("token_endpoint")?);
        let (verifier, state) = (random(32), random(24));
        let mut authorize = format!(
            "{authorization_endpoint}?response_type=code&client_id={}&redirect_uri={}&scope={}&state={}&code_challenge={}&code_challenge_method=S256&response_mode=query",
            encode(&client_id),
            encode(&self.idp_redirect()),
            encode(&scopes),
            encode(&state),
            challenge(&verifier),
        );
        if let Some(hint) = params.get("login_hint") {
            authorize.push_str(&format!("&login_hint={}", encode(hint)));
        }
        *self.leg.lock().unwrap() =
            Some(Leg::Idp { client_id, token_endpoint, issuer, scopes, verifier, state });
        Ok(authorize)
    }

    /// The second leg's answer, checked against the state it was started with.
    fn second(&self, params: &HashMap<String, String>) -> Result<Callback> {
        let leg = self.leg.lock().unwrap().clone().context("no sign-in is waiting for this answer")?;
        let expected = match &leg {
            Leg::Sso { state, .. } | Leg::Idp { state, .. } => state.clone(),
        };
        if params.get("state") != Some(&expected) {
            bail!("the answer does not belong to this sign-in (state mismatch)");
        }
        let code = params.get("code").context("no authorization code in the answer")?.clone();
        Ok(Callback { code, social: None })
    }

    /// AWS accepts any port on a registered `127.0.0.1`, and refuses
    /// `localhost` outright.
    fn sso_redirect(&self) -> String {
        format!("http://127.0.0.1:{}{CALLBACK}", self.port())
    }

    /// An organisation registers `http://localhost:{port}/oauth/callback`.
    fn idp_redirect(&self) -> String {
        format!("{}{CALLBACK}", self.origin)
    }

    fn port(&self) -> u16 {
        self.listener.local_addr().map(|a| a.port()).unwrap_or(0)
    }

    /// Exchange the answer for tokens, then find out which profile pays,
    /// who signed in and what their plan is.
    pub async fn finish(self, http: &reqwest::Client, cb: Callback) -> Result<KiroToken> {
        let leg = self.leg.lock().unwrap().clone();
        let (auth, tokens) = match (&cb.social, leg) {
            (Some(option), _) => {
                let provider = if option == "github" { "Github" } else { "Google" };
                let body = json!({
                    "code": cb.code,
                    "code_verifier": self.verifier,
                    // Cognito signed the code for this exact address.
                    "redirect_uri": format!("{}{CALLBACK}?login_option={option}", self.origin),
                });
                let v: Value = post_json(http, &format!("{}/oauth/token", auth_base()), &body)
                    .await
                    .context("exchanging the sign-in for a token")?;
                (Auth::Social { provider: provider.to_owned() }, Tokens::social(&v)?)
            }
            (None, Some(Leg::Sso { client_id, client_secret, region, start_url, verifier, .. })) => {
                let body = json!({
                    "clientId": client_id,
                    "clientSecret": client_secret,
                    "grantType": "authorization_code",
                    "code": cb.code,
                    "codeVerifier": verifier,
                    "redirectUri": self.sso_redirect(),
                });
                let v: Value = post_json(http, &format!("{}/token", oidc_base(&region)), &body)
                    .await
                    .context("exchanging the sign-in with AWS")?;
                (Auth::Sso { client_id, client_secret, region, start_url }, Tokens::sso(&v)?)
            }
            (None, Some(Leg::Idp { client_id, token_endpoint, issuer, scopes, verifier, .. })) => {
                let form = [
                    ("grant_type", "authorization_code"),
                    ("client_id", client_id.as_str()),
                    ("code", cb.code.as_str()),
                    ("redirect_uri", &self.idp_redirect()),
                    ("code_verifier", verifier.as_str()),
                    ("scope", scopes.as_str()),
                ];
                let v: Value = post_form(http, &token_endpoint, &form).await.context("exchanging the sign-in with your provider")?;
                (Auth::ExternalIdp { client_id, token_endpoint, issuer, scopes }, Tokens::idp(&v)?)
            }
            (None, None) => bail!("the answer does not belong to this sign-in"),
        };

        let mut token = KiroToken {
            email: String::new(),
            auth,
            access_token: tokens.access_token,
            refresh_token: tokens.refresh_token,
            expires_at: now() + tokens.expires_in,
            profile_arn: tokens.profile_arn.unwrap_or_default(),
            plan_name: String::new(),
        };
        if token.profile_arn.is_empty() {
            token.profile_arn = profile(http, &token).await?;
        }
        let (email, plan) = whoami(http, &token).await;
        token.email = email.or_else(|| claim_email(&token.access_token)).unwrap_or_else(|| "kiro-account".into());
        token.plan_name = plan.unwrap_or_default();
        if self.email.as_ref().is_some_and(|e| *e != token.email) {
            bail!("a different Kiro account signed in than the one being renewed");
        }
        Ok(token)
    }
}

/// What a callback led to.
enum Arrived {
    Done(Callback),
    /// Send the browser here to carry on.
    GoOn(String),
}

fn redirect(url: &str) -> String {
    format!("HTTP/1.1 302 Found\r\nlocation: {url}\r\ncontent-length: 0\r\nconnection: close\r\n\r\n")
}

/// The pieces of a token answer, however the endpoint named them.
struct Tokens {
    access_token: String,
    refresh_token: String,
    expires_in: u64,
    profile_arn: Option<String>,
}

impl Tokens {
    fn social(v: &Value) -> Result<Self> {
        Ok(Self {
            access_token: v["accessToken"].as_str().context("no access token in the answer")?.to_owned(),
            refresh_token: v["refreshToken"].as_str().context("no refresh token in the answer")?.to_owned(),
            expires_in: v["expiresIn"].as_u64().unwrap_or(3600),
            profile_arn: v["profileArn"].as_str().filter(|a| !a.is_empty()).map(str::to_owned),
        })
    }

    fn sso(v: &Value) -> Result<Self> {
        Ok(Self {
            access_token: v["accessToken"].as_str().context("no access token in the answer")?.to_owned(),
            refresh_token: v["refreshToken"].as_str().context("AWS returned no refresh token; sign in again")?.to_owned(),
            expires_in: v["expiresIn"].as_u64().unwrap_or(3600),
            profile_arn: None,
        })
    }

    fn idp(v: &Value) -> Result<Self> {
        Ok(Self {
            access_token: v["access_token"].as_str().context("no access token in the answer")?.to_owned(),
            refresh_token: v["refresh_token"]
                .as_str()
                .context("your provider returned no refresh token; the sign-in needs the offline_access scope")?
                .to_owned(),
            expires_in: v["expires_in"].as_u64().unwrap_or(3600),
            profile_arn: None,
        })
    }
}

// ── tokens ──────────────────────────────────────────────────────────────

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

/// A new access token for `t`. Every path here rotates its refresh token, so
/// the answer's one replaces the old.
pub async fn refresh(http: &reqwest::Client, t: &KiroToken) -> Result<KiroToken, TokenError> {
    let (text, status) = match &t.auth {
        Auth::Social { .. } => {
            send(http.post(format!("{}/refreshToken", auth_base())).json(&json!({ "refreshToken": t.refresh_token }))).await?
        }
        Auth::Sso { client_id, client_secret, region, .. } => {
            let body = json!({
                "clientId": client_id,
                "clientSecret": client_secret,
                "grantType": "refresh_token",
                "refreshToken": t.refresh_token,
            });
            send(http.post(format!("{}/token", oidc_base(region))).json(&body)).await?
        }
        Auth::ExternalIdp { client_id, token_endpoint, scopes, .. } => {
            let form = [
                ("grant_type", "refresh_token"),
                ("client_id", client_id.as_str()),
                ("refresh_token", t.refresh_token.as_str()),
                ("scope", scopes.as_str()),
            ];
            send(http.post(token_endpoint).form(&form)).await?
        }
    };
    let v: Value = serde_json::from_str(&text).unwrap_or_default();
    if !status.is_success() {
        // Every one of these endpoints answers a refused refresh token with
        // a 400 or a 401; anything else may yet work.
        let why = v["error"]
            .as_str()
            .or_else(|| v["message"].as_str())
            .unwrap_or("refused")
            .to_owned();
        return Err(if status.as_u16() == 400 || status.as_u16() == 401 {
            TokenError::SignInAgain(why)
        } else {
            TokenError::Temporary(format!("HTTP {status}: {why}"))
        });
    }
    let field = |camel: &str, snake: &str| v[camel].as_str().or_else(|| v[snake].as_str()).map(str::to_owned);
    let access = field("accessToken", "access_token").ok_or_else(|| TokenError::Temporary("no access token in the answer".into()))?;
    let mut next = t.clone();
    next.access_token = access;
    next.expires_at = now() + v["expiresIn"].as_u64().or_else(|| v["expires_in"].as_u64()).unwrap_or(3600);
    // A path that keeps its refresh token says nothing about it.
    if let Some(rt) = field("refreshToken", "refresh_token") {
        next.refresh_token = rt;
    }
    if let Some(arn) = v["profileArn"].as_str().filter(|a| !a.is_empty()) {
        next.profile_arn = arn.to_owned();
    }
    Ok(next)
}

async fn send(rb: reqwest::RequestBuilder) -> Result<(String, reqwest::StatusCode), TokenError> {
    let resp = rb.send().await.map_err(|e| TokenError::Temporary(e.to_string()))?;
    let status = resp.status();
    let text = resp.text().await.map_err(|e| TokenError::Temporary(e.to_string()))?;
    Ok((text, status))
}

/// End the session where the vendor can end it. AWS SSO OIDC has no way to
/// revoke a refresh token, and an organisation's provider is not ours to
/// call, so only a social sign-in is really signed out.
pub async fn revoke(http: &reqwest::Client, t: &KiroToken) -> Result<()> {
    match &t.auth {
        Auth::Social { .. } => {
            http.post(format!("{}/logout", auth_base()))
                .json(&json!({ "refreshToken": t.refresh_token }))
                .send()
                .await?
                .error_for_status()?;
            Ok(())
        }
        _ => bail!("this sign-in can only be ended in the account's own settings"),
    }
}

/// The `email` an OIDC access token carries, for a provider that has no
/// usage endpoint to ask.
fn claim_email(access: &str) -> Option<String> {
    let claims: Value = access
        .split('.')
        .nth(1)
        .and_then(|p| URL_SAFE_NO_PAD.decode(p.trim_end_matches('=')).ok())
        .and_then(|b| serde_json::from_slice(&b).ok())?;
    ["email", "preferred_username", "upn", "unique_name"]
        .iter()
        .find_map(|k| claims[*k].as_str())
        .map(str::to_owned)
}

// ── control plane ───────────────────────────────────────────────────────

/// A call to the control plane or the runtime, with whatever this account's
/// sign-in has to say about itself.
fn authorized(rb: reqwest::RequestBuilder, t: &KiroToken) -> reqwest::RequestBuilder {
    let rb = rb.bearer_auth(&t.access_token).header("accept", "application/json");
    match t.auth.token_type() {
        Some(kind) => rb.header("TokenType", kind),
        None => rb,
    }
}

/// Headers every chat request carries on top of the bearer.
pub(crate) fn chat_headers(rb: reqwest::RequestBuilder, t: &KiroToken) -> reqwest::RequestBuilder {
    let rb = rb
        .header("accept", "application/vnd.amazon.eventstream")
        // Keep what is sent here out of AWS's service improvement.
        .header("x-amzn-codewhisperer-optout", "true");
    match t.auth.token_type() {
        Some(kind) => rb.header("TokenType", kind),
        None => rb,
    }
}

async fn post_json(http: &reqwest::Client, url: &str, body: &Value) -> Result<Value> {
    let resp = http.post(url).json(body).send().await?;
    let status = resp.status();
    let text = resp.text().await?;
    if !status.is_success() {
        bail!("HTTP {status}: {}", explain(&text).unwrap_or(text));
    }
    Ok(serde_json::from_str(&text).unwrap_or(Value::Null))
}

async fn post_form(http: &reqwest::Client, url: &str, form: &[(&str, &str)]) -> Result<Value> {
    let resp = http.post(url).form(form).header("accept", "application/json").send().await?;
    let status = resp.status();
    let text = resp.text().await?;
    if !status.is_success() {
        bail!("HTTP {status}: {text}");
    }
    Ok(serde_json::from_str(&text).unwrap_or(Value::Null))
}

/// The profile this account bills against. Social and Builder ID accounts
/// share a public one; an organisation's accounts each have their own, and
/// the control plane lists them.
async fn profile(http: &reqwest::Client, t: &KiroToken) -> Result<String> {
    match &t.auth {
        Auth::Social { .. } => return Ok(SOCIAL_PROFILE.to_owned()),
        Auth::Sso { start_url, .. } if start_url == BUILDER_START => return Ok(BUILDER_PROFILE.to_owned()),
        _ => {}
    }
    // A Q Developer profile lives in one of these whatever the home region is.
    let regions = match API_BASE.get() {
        Some(_) => vec!["us-east-1"],
        None => vec!["us-east-1", "eu-central-1", "us-west-2"],
    };
    let mut refusals = Vec::new();
    for region in regions {
        let url = match API_BASE.get() {
            Some(b) => format!("{b}/List-Available-Profiles"),
            None => format!("https://management.{region}.kiro.dev/List-Available-Profiles"),
        };
        let resp = authorized(http.post(url), t).json(&json!({})).send().await;
        let found = match resp {
            Ok(r) if r.status().is_success() => r.json::<Value>().await.unwrap_or(Value::Null),
            Ok(r) => {
                refusals.push(format!("{region}: HTTP {}", r.status()));
                continue;
            }
            Err(e) => {
                refusals.push(format!("{region}: {e}"));
                continue;
            }
        };
        // More than one is possible; the first is the one kiro-cli offers
        // first, and an account can be signed in again to change it.
        if let Some(arn) = found["profiles"].as_array().and_then(|p| p.first()).and_then(|p| p["arn"].as_str()) {
            return Ok(arn.to_owned());
        }
    }
    bail!(
        "this Kiro account has no Q Developer profile sqwrt may use{}{}",
        if refusals.is_empty() { "" } else { ": " },
        refusals.join(", ")
    )
}

/// Who signed in and what pays for them.
async fn whoami(http: &reqwest::Client, t: &KiroToken) -> (Option<String>, Option<String>) {
    let url = format!(
        "{}/Get-Usage-Limits?origin=KIRO_CLI&profileArn={}&resourceType=AGENTIC_REQUEST&isEmailRequired=true",
        t.management(),
        encode(&t.profile_arn)
    );
    let Ok(resp) = authorized(http.get(url), t).send().await else { return (None, None) };
    if !resp.status().is_success() {
        return (None, None);
    }
    let v: Value = resp.json().await.unwrap_or(Value::Null);
    let email = v["userInfo"]["email"].as_str().filter(|e| !e.is_empty()).map(str::to_owned);
    let plan = v["subscriptionInfo"]["subscriptionTitle"].as_str().filter(|p| !p.is_empty()).map(titlecase);
    (email, plan)
}

/// What the account's plan has used of its credits this month.
pub async fn usage(http: &reqwest::Client, t: &KiroToken) -> Result<Usage, LlmError> {
    let url = format!(
        "{}/Get-Usage-Limits?origin=KIRO_CLI&profileArn={}&resourceType=AGENTIC_REQUEST",
        t.management(),
        encode(&t.profile_arn)
    );
    Ok(limits(&usage::fetch(authorized(http.get(url), t)).await?))
}

/// `{"nextDateReset": 1785542400.0, "subscriptionInfo": {"subscriptionTitle":
/// "KIRO POWER"}, "usageBreakdownList": [{"displayNamePlural": "Credits",
/// "currentUsageWithPrecision": 3733.89, "usageLimitWithPrecision": 10000.0,
/// "freeTrialInfo": {…}, "bonuses": [{"displayName": "kiroween26",
/// "currentUsage": 2814.1, "usageLimit": 4000.0, "expiresAt": …,
/// "status": "ACTIVE"}]}]}`. The month's credits come first, then what
/// trials and bonus codes add until they run out.
fn limits(v: &Value) -> Usage {
    let reset = usage::number(&v["nextDateReset"]).map(|n| n as u64);
    let mut out = Vec::new();
    for b in v["usageBreakdownList"].as_array().into_iter().flatten() {
        let unit = b["displayNamePlural"].as_str().or_else(|| b["displayName"].as_str()).unwrap_or("Credits");
        let counted = |b: &Value, name: String, resets_at: Option<u64>| {
            let of = usage::number(&b["usageLimitWithPrecision"]).or_else(|| usage::number(&b["usageLimit"])).filter(|of| *of > 0.0)?;
            let used = usage::number(&b["currentUsageWithPrecision"]).or_else(|| usage::number(&b["currentUsage"])).unwrap_or(0.0);
            let note = format!("{} of {} {} used", usage::amount(used), usage::amount(of), unit.to_lowercase());
            Some(Limit::new(name, used * 100.0 / of, resets_at).note(note))
        };
        out.extend(counted(b, unit.to_owned(), usage::number(&b["nextDateReset"]).map(|n| n as u64).or(reset)));
        let trial = &b["freeTrialInfo"];
        if trial["freeTrialStatus"].as_str() == Some("ACTIVE") {
            let ends = usage::number(&trial["freeTrialExpiry"]).map(|n| n as u64);
            out.extend(counted(trial, "Free trial".to_owned(), ends).map(Limit::ending));
        }
        for bonus in b["bonuses"].as_array().into_iter().flatten().filter(|x| x["status"].as_str().is_none_or(|s| s == "ACTIVE")) {
            let name = bonus["displayName"].as_str().or_else(|| bonus["bonusCode"].as_str()).unwrap_or("bonus");
            let ends = usage::number(&bonus["expiresAt"]).map(|n| n as u64);
            out.extend(counted(bonus, format!("Bonus · {name}"), ends).map(Limit::ending));
        }
    }
    let plan = v["subscriptionInfo"]["subscriptionTitle"].as_str().filter(|p| !p.is_empty()).map(titlecase);
    Usage { plan, limits: out }
}

/// `KIRO FREE` is how the control plane shouts it; users read `Kiro Free`.
fn titlecase(s: &str) -> String {
    s.split_whitespace()
        .map(|w| {
            let mut c = w.chars();
            match c.next() {
                Some(first) => format!("{}{}", first.to_uppercase(), c.as_str().to_lowercase()),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// The models this account may use, as its plan allows.
pub async fn models(http: &reqwest::Client, t: &KiroToken) -> Result<Vec<ModelInfo>, LlmError> {
    let url = format!(
        "{}/List-Available-Models?origin=KIRO_CLI&profileArn={}",
        t.management(),
        encode(&t.profile_arn)
    );
    let resp = authorized(http.get(url), t).send().await.map_err(|e| LlmError::Transport(e.to_string()))?;
    let status = resp.status();
    let text = resp.text().await.map_err(|e| LlmError::Transport(e.to_string()))?;
    if !status.is_success() {
        return Err(LlmError::Api { status: status.as_u16(), body: explain(&text).unwrap_or(text) });
    }
    let v: Value = serde_json::from_str(&text).map_err(|e| LlmError::Decode(e.to_string()))?;
    let mut models: Vec<ModelInfo> = v["models"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|m| {
            let id = m["modelId"].as_str().filter(|id| !id.is_empty())?.to_owned();
            let (efforts, default_effort) = listed_efforts(&m["additionalModelRequestFieldsSchema"]);
            Some(ModelInfo {
                name: m["modelName"].as_str().filter(|n| *n != id).map(str::to_owned),
                context: m["tokenLimits"]["maxInputTokens"].as_u64().filter(|n| *n > 0),
                vision: m["supportedInputTypes"]
                    .as_array()
                    .map(|kinds| kinds.iter().any(|k| k == "IMAGE")),
                efforts,
                default_effort,
                price: None,
                id,
            })
        })
        .collect();
    if models.is_empty() {
        return Err(LlmError::Decode("the account lists no usable models".into()));
    }
    models.sort_by(|a, b| a.id.cmp(&b.id));
    models.dedup_by(|a, b| a.id == b.id);
    Ok(models)
}

/// The efforts a model's own schema allows, and the one it runs at by
/// default. Kiro ships a JSON Schema per model; the levels live in an enum
/// under `output_config.effort` (Claude) or `reasoning.effort` (the rest),
/// and a model with no schema takes no effort at all.
fn listed_efforts(schema: &Value) -> (Option<Vec<Effort>>, Option<Effort>) {
    let props = &schema["properties"];
    let effort = [&props["output_config"]["properties"]["effort"], &props["reasoning"]["properties"]["effort"]]
        .into_iter()
        .find(|e| e["enum"].is_array());
    let Some(effort) = effort else { return (Some(Vec::new()), None) };
    let mut levels: Vec<Effort> = effort["enum"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str())
        .filter_map(|name| name.parse().ok())
        .collect();
    levels.sort();
    levels.dedup();
    let default = effort["default"].as_str().and_then(|d| d.parse().ok());
    (Some(levels), default)
}

/// Which knob a model takes its effort through. The model list ships a
/// schema per model saying so, but a request only carries the model's id, so
/// the family it belongs to decides — as it does for Gemini.
fn effort_field(model: &str) -> Option<&'static str> {
    // Claude 4.5 and the open-weight models take no additional fields at
    // all, and answer 400 to any.
    if model.starts_with("claude-") {
        let old = ["claude-opus-4.5", "claude-sonnet-4.5", "claude-haiku-4.5"];
        return (!old.contains(&model)).then_some("output_config");
    }
    let thinks = ["gpt-", "grok-", "kimi-"];
    thinks.iter().any(|p| model.starts_with(p)).then_some("reasoning")
}

/// The efforts a model takes when its own list said nothing.
pub(crate) fn efforts(model: &str) -> &'static [Effort] {
    match effort_field(model) {
        Some(_) => &Effort::ALL,
        None => &[],
    }
}

// ── the chat request ────────────────────────────────────────────────────

/// `generateAssistantResponse`'s body: the conversation, the tools and
/// whatever the model takes for thinking.
pub(crate) fn body(req: &Request, profile_arn: &str) -> Value {
    let mut turns: Vec<Value> = Vec::new();
    for m in &req.messages {
        let turn = match m.role {
            Role::User => user_turn(m, &req.model),
            Role::Assistant => assistant_turn(m),
        };
        // A merged turn keeps the strict alternation the service insists on,
        // which compaction can otherwise break.
        match (turns.last_mut(), m.role) {
            (Some(last), Role::User) if last.get("userInputMessage").is_some() => merge_user(last, turn),
            (Some(last), Role::Assistant) if last.get("assistantResponseMessage").is_some() => merge_assistant(last, turn),
            _ => turns.push(turn),
        }
    }
    // The system prompt rides on the first user message: the service's own
    // `systemPrompt` field is only filled by kiro-cli behind an experiment.
    if let Some(system) = &req.system
        && let Some(first) = turns.first_mut().and_then(|t| t.get_mut("userInputMessage"))
    {
        let content = first["content"].as_str().unwrap_or_default();
        first["content"] = format!("{system}\n\n{content}").into();
    }
    // The last turn is the one being answered, and it must be the user's.
    let mut current = match turns.pop() {
        Some(t) if t.get("userInputMessage").is_some() => t,
        last => {
            turns.extend(last);
            json!({ "userInputMessage": { "content": "Continue.", "modelId": req.model, "origin": ORIGIN } })
        }
    };
    if !req.tools.is_empty() {
        let tools: Vec<Value> = req
            .tools
            .iter()
            .map(|t| {
                json!({ "toolSpecification": {
                    "name": t.name,
                    // An empty description is refused, and a very long one
                    // belongs in the prompt.
                    "description": if t.description.is_empty() { format!("Tool: {}", t.name) } else { t.description.clone() },
                    "inputSchema": { "json": schema(&t.input_schema) },
                } })
            })
            .collect();
        current["userInputMessage"]["userInputMessageContext"]["tools"] = tools.into();
    }

    let mut state = json!({
        "currentMessage": current,
        "chatTriggerType": "MANUAL",
        "history": turns,
        "agentTaskType": "vibe",
    });
    if let Some(id) = &req.cache_key {
        state["conversationId"] = id.clone().into();
        state["rootConversationId"] = id.clone().into();
    }
    let mut body = json!({ "conversationState": state, "profileArn": profile_arn });
    if let Some(fields) = thinking(&req.model, req.effort, req.max_tokens) {
        body["additionalModelRequestFields"] = fields;
    }
    body
}

/// How this account's client names itself; the model list is keyed on it too.
const ORIGIN: &str = "KIRO_CLI";

fn user_turn(m: &sqwrt_llm::Message, model: &str) -> Value {
    let mut text = String::new();
    let mut results = Vec::new();
    let mut images = Vec::new();
    for block in &m.content {
        match block {
            ContentBlock::Text { text: t } => {
                if !text.is_empty() {
                    text.push('\n');
                }
                text.push_str(t);
            }
            ContentBlock::ToolResult { tool_use_id, content, is_error } => results.push(json!({
                "toolUseId": tool_use_id,
                "status": if *is_error { "error" } else { "success" },
                "content": [{ "text": content }],
            })),
            ContentBlock::Image(i) => {
                if let Some(format) = i.media_type.strip_prefix("image/") {
                    images.push(json!({ "format": format, "source": { "bytes": i.data } }));
                }
            }
            // Thinking is the assistant's; a user turn carries none.
            ContentBlock::Reasoning(_) | ContentBlock::ToolUse { .. } => {}
        }
    }
    // Content may only be empty when tool results stand in for it.
    if text.trim().is_empty() && results.is_empty() {
        text = "Continue.".into();
    }
    let mut message = json!({ "content": text, "modelId": model, "origin": ORIGIN });
    if !images.is_empty() {
        message["images"] = images.into();
    }
    if !results.is_empty() {
        message["userInputMessageContext"]["toolResults"] = results.into();
    }
    json!({ "userInputMessage": message })
}

fn assistant_turn(m: &sqwrt_llm::Message) -> Value {
    let mut text = String::new();
    let mut uses = Vec::new();
    let mut reasoning = None;
    for block in &m.content {
        match block {
            ContentBlock::Text { text: t } => {
                if !text.is_empty() {
                    text.push('\n');
                }
                text.push_str(t);
            }
            ContentBlock::ToolUse { id, name, input } => {
                uses.push(json!({ "toolUseId": id, "name": name, "input": input }))
            }
            // Only what this service issued verifies here; a signature that
            // does not match is refused outright.
            ContentBlock::Reasoning(r) if r.format == ReasoningFormat::Kiro => {
                reasoning = Some(match (&r.data, r.text.is_empty()) {
                    (Some(data), true) => json!({ "redactedContent": data }),
                    (Some(data), false) => json!({ "reasoningText": { "text": r.text, "signature": data } }),
                    (None, _) => json!({ "reasoningText": { "text": r.text } }),
                });
            }
            ContentBlock::Reasoning(_) | ContentBlock::ToolResult { .. } | ContentBlock::Image(_) => {}
        }
    }
    let mut message = json!({ "content": text });
    if !uses.is_empty() {
        message["toolUses"] = uses.into();
    }
    if let Some(r) = reasoning {
        message["reasoningContent"] = r;
    }
    json!({ "assistantResponseMessage": message })
}

fn merge_user(into: &mut Value, extra: Value) {
    let (a, b) = (&mut into["userInputMessage"], &extra["userInputMessage"]);
    let joined = format!("{}\n{}", a["content"].as_str().unwrap_or_default(), b["content"].as_str().unwrap_or_default());
    a["content"] = joined.trim().into();
    for (from, to) in [("images", "images")] {
        if let Some(more) = b[from].as_array() {
            let list = a[to].as_array().cloned().unwrap_or_default();
            a[to] = [list, more.clone()].concat().into();
        }
    }
    if let Some(more) = b["userInputMessageContext"]["toolResults"].as_array() {
        let list = a["userInputMessageContext"]["toolResults"].as_array().cloned().unwrap_or_default();
        a["userInputMessageContext"]["toolResults"] = [list, more.clone()].concat().into();
    }
}

fn merge_assistant(into: &mut Value, extra: Value) {
    let (a, b) = (&mut into["assistantResponseMessage"], &extra["assistantResponseMessage"]);
    let joined = format!("{}\n{}", a["content"].as_str().unwrap_or_default(), b["content"].as_str().unwrap_or_default());
    a["content"] = joined.trim().into();
    if let Some(more) = b["toolUses"].as_array() {
        let list = a["toolUses"].as_array().cloned().unwrap_or_default();
        a["toolUses"] = [list, more.clone()].concat().into();
    }
}

/// A tool's schema as the service takes it: it validates strictly and
/// answers 400 to `additionalProperties` or an empty `required`.
fn schema(input: &Value) -> Value {
    let mut out = input.clone();
    prune(&mut out);
    if out.get("type").is_none() {
        out["type"] = "object".into();
    }
    out
}

fn prune(v: &mut Value) {
    match v {
        Value::Object(map) => {
            map.remove("additionalProperties");
            if map.get("required").is_some_and(|r| r.as_array().is_some_and(|a| a.is_empty())) {
                map.remove("required");
            }
            for (_, child) in map.iter_mut() {
                prune(child);
            }
        }
        Value::Array(items) => items.iter_mut().for_each(prune),
        _ => {}
    }
}

/// `additionalModelRequestFields` for a model that takes thinking, and
/// nothing for one that does not: a model with no schema answers 400 to the
/// field being there at all.
fn thinking(model: &str, effort: Option<Effort>, max_tokens: u32) -> Option<Value> {
    let effort = effort?;
    match effort_field(model)? {
        "output_config" => Some(json!({
            // Adaptive is what Kiro's own client asks for: the model
            // decides how much to think, up to the effort.
            "thinking": { "type": "adaptive", "display": "summarized" },
            "output_config": { "effort": effort.name() },
            "max_tokens": effort.max_tokens(max_tokens).clamp(1024, 64_000),
        })),
        _ => Some(json!({ "reasoning": { "effort": effort.name() } })),
    }
}

// ── the answer: an AWS event stream ─────────────────────────────────────

/// One message of an AWS event stream.
#[derive(Debug, PartialEq)]
struct Frame {
    /// `event`, `exception` or `error`.
    message_type: String,
    /// The event's or exception's name.
    name: String,
    payload: Vec<u8>,
}

/// The next whole frame in `buf`, if one has arrived yet. Frames are
/// length-prefixed and checksummed twice, so a wrong length is caught
/// before it is trusted.
fn frame(buf: &mut Vec<u8>) -> Result<Option<Frame>, LlmError> {
    const PRELUDE: usize = 12;
    if buf.len() < PRELUDE {
        return Ok(None);
    }
    let be = |at: usize| u32::from_be_bytes([buf[at], buf[at + 1], buf[at + 2], buf[at + 3]]) as usize;
    let (total, headers_len) = (be(0), be(4));
    if crc32fast::hash(&buf[..8]) != be(8) as u32 {
        return Err(LlmError::Decode("the answer's framing is damaged".into()));
    }
    // A length this wrong means the stream is not what it claims to be.
    if total < PRELUDE + 4 + headers_len || total > 64 * 1024 * 1024 {
        return Err(LlmError::Decode(format!("the answer claims a {total}-byte frame")));
    }
    if buf.len() < total {
        return Ok(None);
    }
    if crc32fast::hash(&buf[..total - 4]) != be(total - 4) as u32 {
        return Err(LlmError::Decode("the answer's checksum does not match".into()));
    }
    let headers = read_headers(&buf[PRELUDE..PRELUDE + headers_len]);
    let payload = buf[PRELUDE + headers_len..total - 4].to_vec();
    buf.drain(..total);
    let header = |name: &str| headers.get(name).cloned().unwrap_or_default();
    let message_type = header(":message-type");
    let name = match message_type.as_str() {
        "exception" => header(":exception-type"),
        "error" => header(":error-code"),
        _ => header(":event-type"),
    };
    Ok(Some(Frame { message_type, name, payload }))
}

/// A frame's headers. Every value type is skipped correctly so that a
/// header we do not know cannot throw the rest out of step.
fn read_headers(mut bytes: &[u8]) -> HashMap<String, String> {
    let mut out = HashMap::new();
    while bytes.len() >= 2 {
        let name_len = bytes[0] as usize;
        if bytes.len() < 1 + name_len + 1 {
            break;
        }
        let name = String::from_utf8_lossy(&bytes[1..1 + name_len]).into_owned();
        let kind = bytes[1 + name_len];
        bytes = &bytes[1 + name_len + 1..];
        let (value, used) = match kind {
            0 => (Some("true".to_owned()), 0),
            1 => (Some("false".to_owned()), 0),
            2 => (None, 1),
            3 => (None, 2),
            4 => (None, 4),
            5 | 8 => (None, 8),
            9 => (None, 16),
            6 | 7 => {
                if bytes.len() < 2 {
                    break;
                }
                let len = u16::from_be_bytes([bytes[0], bytes[1]]) as usize;
                if bytes.len() < 2 + len {
                    break;
                }
                let v = (kind == 7).then(|| String::from_utf8_lossy(&bytes[2..2 + len]).into_owned());
                (v, 2 + len)
            }
            _ => break,
        };
        if bytes.len() < used {
            break;
        }
        bytes = &bytes[used..];
        if let Some(v) = value {
            out.insert(name, v);
        }
    }
    out
}

pub(crate) fn parse(resp: reqwest::Response, model: String) -> futures::stream::BoxStream<'static, Result<StreamEvent, LlmError>> {
    use futures::StreamExt;

    Box::pin(async_stream::try_stream! {
        let mut bytes = resp.bytes_stream();
        let mut buf: Vec<u8> = Vec::new();
        // Tool calls arrive as fragments of their arguments, in order, one
        // call at a time, and are only whole at the call's last frame.
        let mut calls: Vec<(String, String, String)> = Vec::new();
        let mut reasoning = String::new();
        let mut signature: Option<String> = None;
        let mut stop = StopReason::EndTurn;
        let mut usage: Option<sqwrt_llm::Tokens> = None;
        let mut ended = false;

        loop {
            while let Some(f) = frame(&mut buf)? {
                let v: Value = serde_json::from_slice(&f.payload).unwrap_or(Value::Null);
                if f.message_type == "exception" || f.message_type == "error" {
                    let message = v["message"].as_str().unwrap_or_default();
                    let reason = v["reason"].as_str().unwrap_or_default();
                    let body = [f.name.as_str(), reason, message].iter().filter(|p| !p.is_empty()).cloned().collect::<Vec<_>>().join(": ");
                    Err::<(), _>(LlmError::Api { status: status_of(&f.name), body })?;
                }
                match f.name.as_str() {
                    "assistantResponseEvent" => {
                        if let Some(text) = v["content"].as_str().filter(|t| !t.is_empty()) {
                            yield StreamEvent::TextDelta(text.to_owned());
                        }
                    }
                    "reasoningContentEvent" => {
                        if let Some(text) = v["text"].as_str().filter(|t| !t.is_empty()) {
                            reasoning.push_str(text);
                            yield StreamEvent::ReasoningDelta(text.to_owned());
                        }
                        // The signature comes last, in its own frame, and
                        // is what lets the thinking be sent back.
                        if let Some(sig) = v["signature"].as_str().filter(|s| !s.is_empty()) {
                            signature = Some(sig.to_owned());
                        }
                        if let Some(redacted) = v["redactedContent"].as_str().filter(|s| !s.is_empty()) {
                            signature = Some(redacted.to_owned());
                        }
                    }
                    "toolUseEvent" => {
                        let id = v["toolUseId"].as_str().unwrap_or_default().to_owned();
                        let name = v["name"].as_str().unwrap_or_default().to_owned();
                        let call = match calls.iter_mut().find(|(i, _, _)| *i == id) {
                            Some(c) => c,
                            None => {
                                calls.push((id, name, String::new()));
                                calls.last_mut().expect("just pushed")
                            }
                        };
                        match &v["input"] {
                            // The schema says fragments; the legacy host
                            // sends a growing object instead.
                            Value::String(part) => call.2.push_str(part),
                            Value::Object(_) => call.2 = v["input"].to_string(),
                            _ => {}
                        }
                    }
                    "metadataEvent" => {
                        match v["stopReason"].as_str() {
                            Some("MAX_TOKENS") => stop = StopReason::MaxTokens,
                            Some("END_TURN") | Some("TOOL_USE") | None => {}
                            Some(other) => stop = StopReason::Other(other.to_owned()),
                        }
                        if let Some(u) = v.get("tokenUsage").filter(|u| u.is_object()) {
                            let n = |k: &str| u[k].as_u64().unwrap_or(0);
                            usage = Some(sqwrt_llm::Tokens {
                                input: n("uncachedInputTokens") + n("cacheReadInputTokens") + n("cacheWriteInputTokens"),
                                output: n("outputTokens"),
                                cache_read: n("cacheReadInputTokens"),
                                cache_write: n("cacheWriteInputTokens"),
                            });
                        }
                        ended = true;
                    }
                    // Credits spent, context used, licence attribution: not
                    // ours to show, and harmless to pass over.
                    _ => {}
                }
            }
            match bytes.next().await {
                Some(chunk) => buf.extend_from_slice(&chunk.map_err(|e| LlmError::Transport(e.to_string()))?),
                None => break,
            }
        }

        if !reasoning.is_empty() || signature.is_some() {
            yield StreamEvent::Reasoning(Reasoning {
                format: ReasoningFormat::Kiro,
                model,
                text: reasoning,
                data: signature,
                id: None,
                issuer: None,
            });
        }
        if let Some(usage) = usage {
            yield StreamEvent::Usage(usage);
        }
        let had_calls = !calls.is_empty();
        for (index, (id, name, args)) in calls.into_iter().enumerate() {
            yield finish_tool_call(id, name, &args, index as u64);
        }
        if had_calls && stop == StopReason::EndTurn {
            stop = StopReason::ToolUse;
        }
        // A stream cut mid-answer must not pass for a finished one.
        if !ended && !had_calls {
            Err::<(), _>(LlmError::Transport("the stream ended before the answer did".into()))?;
        }
        yield StreamEvent::Done { stop };
    })
}

/// The status an exception carries when it arrives inside the stream, where
/// HTTP has already answered 200, so the pool can treat it as it would the
/// same exception before the stream.
fn status_of(exception: &str) -> u16 {
    match exception {
        "ThrottlingException" | "throttlingError" => 429,
        "ServiceQuotaExceededException" => 402,
        "AccessDeniedException" => 403,
        "ValidationException" | "validationError" => 400,
        "ServiceUnavailableException" | "serviceUnavailableError" => 503,
        _ => 500,
    }
}

/// What a Kiro error means for the user, when it is known. The reason codes
/// are the service's own; the message is what it says about them.
pub fn explain(body: &str) -> Option<String> {
    let v: Value = serde_json::from_str(body).unwrap_or_default();
    let reason = v["reason"].as_str().unwrap_or_default();
    let message = v["message"].as_str().unwrap_or_default();
    let said = |what: &str| format!("{what} · see what is left of your plan: {USAGE_URL}");
    match reason {
        "MONTHLY_REQUEST_COUNT" | "OVERAGE_REQUEST_LIMIT_EXCEEDED" => Some(said("Kiro plan limit reached")),
        "DAILY_REQUEST_COUNT" => Some(said("Kiro daily limit reached")),
        "CREDIT_CONSUMPTION_RATE_EXCEEDED" => Some(said("Kiro credits are being spent too fast")),
        "USER_REQUEST_RATE_EXCEEDED" | "SERVICE_REQUEST_RATE_EXCEEDED" => Some("Kiro is throttling this account".into()),
        "MODEL_REQUIRES_USER_OPT_IN" => Some(format!("this model has to be allowed for your account first at {USAGE_URL}")),
        "TEMPORARILY_SUSPENDED" => Some("this Kiro account is suspended".into()),
        "INVALID_MODEL_ID" => Some("this model is not on the account's plan".into()),
        "CONTENT_LENGTH_EXCEEDS_THRESHOLD" | "PROMPT_TOO_LONG" => Some("the conversation is longer than the model takes".into()),
        _ if message.contains("profileArn") => Some("this account's Kiro profile is missing; sign in again".into()),
        _ => None,
    }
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
            b'%' if i + 2 < bytes.len() => match u8::from_str_radix(&s[i + 1..i + 3], 16) {
                Ok(b) => {
                    out.push(b);
                    i += 2;
                }
                Err(_) => out.push(b'%'),
            },
            b => out.push(b),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn params(query: &str) -> HashMap<String, String> {
    query
        .split('&')
        .filter_map(|kv| kv.split_once('='))
        .map(|(k, v)| (decode(k), decode(v)))
        .collect()
}

/// An event stream frame, for tests and nothing else: the two checksums make
/// one tedious to write by hand.
#[cfg(test)]
pub(crate) fn encode_frame(name: &str, payload: &str) -> Vec<u8> {
    let mut headers = Vec::new();
    for (k, v) in [(":event-type", name), (":message-type", "event")] {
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
    let crc = crc32fast::hash(&out);
    out.extend_from_slice(&crc.to_be_bytes());
    out
}

#[cfg(test)]
mod tests {
    use sqwrt_llm::{Message, ToolSpec};

    use super::*;

    fn request() -> Request {
        Request {
            model: "claude-sonnet-5.5".into(),
            system: Some("be brief".into()),
            messages: vec![
                Message::user_text("list src"),
                Message {
                    role: Role::Assistant,
                    content: vec![
                        ContentBlock::Text { text: "looking".into() },
                        ContentBlock::Reasoning(Reasoning {
                            format: ReasoningFormat::Kiro,
                            model: "claude-sonnet-5.5".into(),
                            text: "ls then".into(),
                            data: Some("sig-1".into()),
                            id: None,
                            issuer: None,
                        }),
                        ContentBlock::ToolUse { id: "tooluse_1".into(), name: "bash".into(), input: json!({ "command": "ls" }) },
                    ],
                },
                Message {
                    role: Role::User,
                    content: vec![ContentBlock::ToolResult {
                        tool_use_id: "tooluse_1".into(),
                        content: "main.rs".into(),
                        is_error: false,
                    }],
                },
            ],
            tools: vec![ToolSpec {
                name: "bash".into(),
                description: String::new(),
                input_schema: json!({ "type": "object", "properties": {}, "required": [], "additionalProperties": false }),
            }],
            max_tokens: 4096,
            effort: Some(Effort::High),
            cache_key: Some("sess-1".into()),
            web_search: false,
        }
    }

    #[test]
    fn the_conversation_alternates_and_pairs_its_tools() {
        let body = body(&request(), "arn:p");
        let state = &body["conversationState"];
        assert_eq!(body["profileArn"], "arn:p");
        assert_eq!(state["conversationId"], "sess-1");
        // The system prompt rides on the first user message.
        let first = &state["history"][0]["userInputMessage"];
        assert_eq!(first["content"], "be brief\n\nlist src");
        assert_eq!(first["origin"], "KIRO_CLI");
        // The assistant's thinking goes back as it came, signature and all.
        let answer = &state["history"][1]["assistantResponseMessage"];
        assert_eq!(answer["reasoningContent"]["reasoningText"]["signature"], "sig-1");
        assert_eq!(answer["toolUses"][0]["input"]["command"], "ls");
        // The turn being answered is the user's, and carries the results
        // and the tools.
        let current = &state["currentMessage"]["userInputMessage"];
        assert_eq!(current["userInputMessageContext"]["toolResults"][0]["toolUseId"], "tooluse_1");
        assert_eq!(current["userInputMessageContext"]["toolResults"][0]["status"], "success");
        // Empty content is only allowed because results stand in for it.
        assert_eq!(current["content"], "");
        let tool = &current["userInputMessageContext"]["tools"][0]["toolSpecification"];
        assert_eq!(tool["description"], "Tool: bash");
        let schema = &tool["inputSchema"]["json"];
        assert!(schema.get("additionalProperties").is_none() && schema.get("required").is_none(), "{schema}");
        assert_eq!(state["history"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn effort_goes_where_the_model_takes_it() {
        let fields = |model: &str| {
            let req = Request { model: model.into(), ..request() };
            body(&req, "p").get("additionalModelRequestFields").cloned()
        };
        let claude = fields("claude-opus-5.5").unwrap();
        assert_eq!(claude["output_config"]["effort"], "high");
        assert_eq!(claude["thinking"]["type"], "adaptive");
        assert_eq!(claude["max_tokens"], 4096);
        assert_eq!(fields("gpt-5.6-sol").unwrap(), json!({ "reasoning": { "effort": "high" } }));
        // Claude 4.5 and the open-weight models answer 400 to the field.
        assert_eq!(fields("claude-sonnet-4.5"), None);
        assert_eq!(fields("qwen3-coder-next"), None);
        assert!(efforts("claude-opus-4.6").contains(&Effort::Max) && efforts("glm-5").is_empty());
    }

    #[test]
    fn a_models_own_schema_says_which_efforts_it_takes() {
        let claude = json!({ "properties": { "output_config": { "properties": {
            "effort": { "enum": ["low", "medium", "high", "xhigh", "max"], "default": "medium" } } } } });
        assert_eq!(listed_efforts(&claude), (Some(Effort::ALL.to_vec()), Some(Effort::Medium)));
        let gpt = json!({ "properties": { "reasoning": { "properties": {
            "effort": { "enum": ["none", "low", "high"], "default": "high" } } } } });
        // `none` is not a level sqwrt has; the ones it does are kept in order.
        assert_eq!(listed_efforts(&gpt), (Some(vec![Effort::Low, Effort::High]), Some(Effort::High)));
        assert_eq!(listed_efforts(&Value::Null), (Some(Vec::new()), None));
    }

    #[tokio::test]
    async fn the_event_stream_is_read_frame_by_frame() {
        let mut body = Vec::new();
        for (name, payload) in [
            ("assistantResponseEvent", r#"{"content":"on "}"#),
            ("assistantResponseEvent", r#"{"content":"it"}"#),
            ("reasoningContentEvent", r#"{"text":"hmm"}"#),
            ("reasoningContentEvent", r#"{"signature":"sig"}"#),
            ("toolUseEvent", r#"{"toolUseId":"t1","name":"bash","input":"{\"command\":"}"#),
            ("toolUseEvent", r#"{"toolUseId":"t1","input":"\"ls\"}","stop":true}"#),
            ("contextUsageEvent", r#"{"contextUsagePercentage":4.9}"#),
            ("metadataEvent", r#"{"stopReason":"TOOL_USE","tokenUsage":{"uncachedInputTokens":10,"cacheReadInputTokens":5,"outputTokens":3,"totalTokens":18}}"#),
        ] {
            body.extend_from_slice(&encode_frame(name, payload));
        }
        let events = crate::collect(parse(crate::bytes(&body).await, "claude-sonnet-5.5".into())).await;
        assert_eq!(events[0], Ok(StreamEvent::TextDelta("on ".into())));
        assert_eq!(events[2], Ok(StreamEvent::ReasoningDelta("hmm".into())));
        assert_eq!(
            events[3],
            Ok(StreamEvent::Reasoning(Reasoning {
                format: ReasoningFormat::Kiro,
                model: "claude-sonnet-5.5".into(),
                text: "hmm".into(),
                data: Some("sig".into()),
                id: None,
                issuer: None,
            }))
        );
        assert_eq!(
            events[4],
            Ok(StreamEvent::Usage(sqwrt_llm::Tokens { input: 15, output: 3, cache_read: 5, cache_write: 0 }))
        );
        assert_eq!(events[5], Ok(StreamEvent::ToolUse { id: "t1".into(), name: "bash".into(), input: json!({ "command": "ls" }) }));
        assert_eq!(events[6], Ok(StreamEvent::Done { stop: StopReason::ToolUse }));
    }

    #[tokio::test]
    async fn a_damaged_or_cut_stream_is_an_error() {
        // A frame whose checksum does not match is not read on trust.
        let mut bad = encode_frame("assistantResponseEvent", r#"{"content":"hi"}"#);
        let last = bad.len() - 1;
        bad[last] ^= 0xff;
        let events = crate::collect(parse(crate::bytes(&bad).await, "m".into())).await;
        assert!(matches!(&events[0], Err(e) if e.contains("checksum")), "{events:?}");

        // A stream that stops before the metadata event did not finish.
        let cut = encode_frame("assistantResponseEvent", r#"{"content":"hi"}"#);
        let events = crate::collect(parse(crate::bytes(&cut).await, "m".into())).await;
        assert!(matches!(events.last(), Some(Err(e)) if e.starts_with("transport error")), "{events:?}");
    }

    #[tokio::test]
    async fn an_exception_in_the_stream_carries_its_status() {
        let frame = exception("ValidationException", r#"{"message":"too long","reason":"CONTENT_LENGTH_EXCEEDS_THRESHOLD"}"#);
        let events = crate::collect(parse(crate::bytes(&frame).await, "m".into())).await;
        assert!(matches!(&events[0], Err(e) if e.contains("400") && e.contains("CONTENT_LENGTH")), "{events:?}");
    }

    /// The same framing, for a frame that is an exception rather than an event.
    fn exception(name: &str, payload: &str) -> Vec<u8> {
        let mut headers = Vec::new();
        for (k, v) in [(":exception-type", name), (":message-type", "exception")] {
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

    #[test]
    fn the_region_comes_from_the_profile() {
        let token = |arn: &str| KiroToken {
            email: "a@b".into(),
            auth: Auth::Social { provider: "Google".into() },
            access_token: "a".into(),
            refresh_token: "r".into(),
            expires_at: 0,
            profile_arn: arn.into(),
            plan_name: "Kiro Free".into(),
        };
        let eu = token("arn:aws:codewhisperer:eu-central-1:1:profile/X");
        assert_eq!(eu.region(), "eu-central-1");
        assert_eq!(eu.runtime(), "https://runtime.eu-central-1.kiro.dev");
        assert_eq!(eu.management(), "https://management.eu-central-1.kiro.dev");
        assert_eq!(token("").region(), "us-east-1");
        assert_eq!(token("").plan(), "Kiro Free · Google");
        assert!(token("").expires_soon());
    }

    #[test]
    fn a_sign_in_only_takes_its_own_answer() {
        assert_eq!(titlecase("KIRO PRO+"), "Kiro Pro+");
        assert_eq!(status_of("ThrottlingException"), 429);
        assert!(explain(r#"{"reason":"MONTHLY_REQUEST_COUNT"}"#).is_some());
        assert_eq!(explain(r#"{"reason":"REQUEST_BODY_INVALID"}"#), None);
    }

    #[tokio::test]
    async fn the_portal_url_says_who_is_asking_and_where_to_come_back() {
        let login = Login::start(&reqwest::Client::new(), None).await.unwrap();
        let url = login.url().to_owned();
        assert!(url.starts_with(PORTAL), "{url}");
        for part in ["code_challenge_method=S256", "redirect_from=kirocli", "redirect_uri=http%3A%2F%2Flocalhost%3A"] {
            assert!(url.contains(part), "{part} in {url}");
        }
        // Google and GitHub finish from a pasted address; the others cannot.
        let state = login.state.clone();
        let good = format!("http://localhost/oauth/callback?login_option=google&code=c&state={state}");
        assert_eq!(login.pasted(&good).unwrap(), Callback { code: "c".into(), social: Some("google".into()) });
        assert!(login.pasted("?login_option=google&code=c&state=nope").is_err());
        let sso = format!("?login_option=builderid&state={state}");
        assert!(format!("{:#}", login.pasted(&sso).unwrap_err()).contains("finish in the browser"));
    }

    #[test]
    fn credits_are_read_as_a_share_with_the_amount_beside_it() {
        let v = json!({
            "nextDateReset": 1_796_083_200.0,
            "subscriptionInfo": { "subscriptionTitle": "KIRO POWER" },
            "usageBreakdownList": [{
                "displayName": "Credit", "displayNamePlural": "Credits",
                "currentUsageWithPrecision": 3733.89, "usageLimitWithPrecision": 10000.0,
                "freeTrialInfo": { "freeTrialStatus": "EXPIRED", "currentUsage": 50, "usageLimit": 50 },
                "bonuses": [
                    { "bonusCode": "kiroween26-0d6067eb9d31", "displayName": "kiroween26", "currentUsage": 2814.1, "usageLimit": 4000.0,
                      "expiresAt": 1_798_790_400.0, "status": "ACTIVE" },
                    { "displayName": "spent", "currentUsage": 10, "usageLimit": 10, "status": "EXPIRED" },
                ],
            }],
        });
        let u = limits(&v);
        assert_eq!(u.plan.as_deref(), Some("Kiro Power"));
        let read: Vec<_> = u.limits.iter().map(|l| (l.name.as_str(), (l.used * 100.0).round() / 100.0, l.resets_at, l.ends, l.note.as_deref())).collect();
        assert_eq!(read, [
            ("Credits", 37.34, Some(1_796_083_200), false, Some("3,733.9 of 10,000 credits used")),
            ("Bonus · kiroween26", 70.35, Some(1_798_790_400), true, Some("2,814.1 of 4,000 credits used")),
        ], "an ended trial or bonus is no limit");
    }
}
