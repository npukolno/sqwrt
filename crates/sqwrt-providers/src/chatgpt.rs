//! Sign in with ChatGPT, the official way for open-source tools to use a
//! ChatGPT plan: <https://developers.openai.com/siwc/token-sharing-open-source>.
//!
//! The first sign-in registers sqwrt as an agent of the user's account
//! (`client_id=dynamic_agent_client`) and returns an issued client id, which
//! later sign-ins and refreshes reuse. Each install is one agent host with a
//! stable `ext_agent_host_id`. Tokens are used as a bearer on the public
//! Responses API; access tokens last an hour, refresh tokens rotate.

use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::net::TcpListener;

pub use crate::signin::TokenError;
use crate::signin::{self, challenge, now, random};

pub const ISSUER: &str = "https://auth.openai.com";
const AUTHORIZE: &str = "https://auth.openai.com/api/accounts/authorize";
const TOKEN_PATH: &str = "/api/accounts/oauth/token";
const DISCOVERY: &str = "https://auth.openai.com/.well-known/openid-configuration";

static AUTH_BASE: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// Point token requests at a fake server. Tests only.
#[doc(hidden)]
pub fn use_auth_server_for_tests(base: String) {
    let _ = AUTH_BASE.set(base);
}

fn token_url() -> String {
    format!("{}{TOKEN_PATH}", AUTH_BASE.get().map_or(ISSUER, |b| b.as_str()))
}
/// The API the tokens are for, and the base URL of the provider.
pub const RESOURCE: &str = "https://api.openai.com/v1";
/// Where users see and limit what apps use of their plan.
pub const USAGE_URL: &str = "https://chatgpt.com/settings/usage";
const SCOPES: &str = "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct";
/// The scope that allows inference on the plan.
const PLAN_SCOPE: &str = "chatgpt.tokens.use.direct";
const DYNAMIC: &str = "dynamic_agent_client";
/// The name sqwrt registers under; the same on every install.
const AGENT_NAME: &str = "sqwrt";
const CALLBACK: &str = "/auth/callback";
/// Tried first for the loopback callback; any free port works after it.
const PORT: u16 = 1455;
/// Refresh this long before the access token expires.
const REFRESH_AHEAD: u64 = 300;
const LOGIN_TIMEOUT: Duration = Duration::from_secs(600);

/// One signed-in ChatGPT account.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanToken {
    pub email: String,
    /// The ID token's verified subject.
    pub subject: String,
    /// Issued at the first sign-in of this account; never `dynamic_agent_client`.
    pub client_id: String,
    pub id_token: String,
    pub access_token: String,
    pub refresh_token: String,
    /// Unix seconds.
    pub expires_at: u64,
    pub scopes: Vec<String>,
}

impl std::fmt::Debug for PlanToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PlanToken").field("email", &self.email).field("expires_at", &self.expires_at).finish_non_exhaustive()
    }
}

impl PlanToken {
    /// The subscription that pays, in words worth showing: the plan type
    /// the ID token carries (verified at sign-in), else just that it is one.
    pub fn plan(&self) -> String {
        let claims = signin::claims(&self.id_token);
        let kind = claims["https://api.openai.com/auth"]["chatgpt_plan_type"].as_str();
        match kind {
            Some(k) if !k.is_empty() => {
                let mut name = k.to_owned();
                name[..1].make_ascii_uppercase();
                format!("ChatGPT {name}")
            }
            _ => "ChatGPT plan".into(),
        }
    }

    /// Whether the user allowed sqwrt to use their plan.
    pub fn plan_enabled(&self) -> bool {
        self.scopes.iter().any(|s| s == PLAN_SCOPE)
    }

    pub fn expires_soon(&self) -> bool {
        signin::expires_soon(self.expires_at, REFRESH_AHEAD)
    }
}

/// This install's agent host id, created once: `urn:uuid:…`.
pub fn host_id(dir: &Path) -> Result<String> {
    let path = dir.join("host_id");
    if let Ok(id) = std::fs::read_to_string(&path)
        && id.trim().starts_with("urn:uuid:")
    {
        return Ok(id.trim().to_owned());
    }
    std::fs::create_dir_all(dir)?;
    let id = format!("urn:uuid:{}", uuid::Uuid::new_v4().hyphenated());
    std::fs::write(&path, &id).with_context(|| format!("writing {}", path.display()))?;
    Ok(id)
}

/// What the browser brought back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Callback {
    pub code: String,
    /// Set on a first registration.
    pub client_id: Option<String>,
}

/// A sign-in in progress: the browser URL and the loopback listener.
pub struct Login {
    url: String,
    listener: TcpListener,
    redirect_uri: String,
    state: String,
    nonce: String,
    verifier: String,
    /// The account's issued client id when signing in again.
    client_id: Option<String>,
    /// The account being signed in again, which the result must match.
    subject: Option<String>,
}

impl Login {
    /// Prepare a sign-in: a new account, or `again` to renew one.
    pub async fn start(dir: &Path, again: Option<&PlanToken>) -> Result<Self> {
        let listener = signin::bind(&[PORT]).await?;
        let port = listener.local_addr()?.port();
        let redirect_uri = format!("http://127.0.0.1:{port}{CALLBACK}");
        let (state, nonce, verifier) = (random(24), random(24), random(48));
        let challenge = challenge(&verifier);
        let host = host_id(dir)?;

        let mut params = vec![
            ("response_type", "code".to_owned()),
            ("redirect_uri", redirect_uri.clone()),
            ("scope", SCOPES.to_owned()),
            ("resource", RESOURCE.to_owned()),
            ("state", state.clone()),
            ("nonce", nonce.clone()),
            ("code_challenge_method", "S256".to_owned()),
            ("code_challenge", challenge),
            ("ext_agent_host_id", host),
        ];
        match again {
            Some(t) => {
                params.push(("client_id", t.client_id.clone()));
                params.push(("id_token_hint", t.id_token.clone()));
                params.push(("login_hint", t.email.clone()));
            }
            None => {
                params.push(("client_id", DYNAMIC.to_owned()));
                params.push(("agent_name_hint", AGENT_NAME.to_owned()));
            }
        }
        Ok(Self {
            url: format!("{AUTHORIZE}?{}", signin::query(&params)),
            listener,
            redirect_uri,
            state,
            nonce,
            verifier,
            client_id: again.map(|t| t.client_id.clone()),
            subject: again.map(|t| t.subject.clone()),
        })
    }

    /// Open this in the browser. It carries an ID token when signing in
    /// again, so it is not for logs.
    pub fn url(&self) -> &str {
        &self.url
    }

    /// Wait for the browser to come back to the loopback address.
    pub async fn callback(&self) -> Result<Callback> {
        signin::callback(&self.listener, CALLBACK, LOGIN_TIMEOUT, |query| self.parse(query)).await
    }

    /// The URL the browser was sent to, pasted by hand when the browser runs
    /// on another machine and cannot reach the loopback address.
    pub fn pasted(&self, url: &str) -> Result<Callback> {
        let query = url.split_once('?').map_or(url, |(_, q)| q);
        self.parse(query.trim())
    }

    fn parse(&self, query: &str) -> Result<Callback> {
        let params = signin::params(query);
        let code = signin::code(&params, &self.state)?;
        let client_id = params.get("client_id").cloned();
        match (&self.client_id, &client_id) {
            (None, None) => bail!("registration did not finish: no client id came back"),
            (Some(saved), Some(got)) if saved != got => bail!("the answer is for another registration"),
            _ => {}
        }
        Ok(Callback { code, client_id })
    }

    /// Exchange the code and check who signed in.
    pub async fn finish(self, http: &reqwest::Client, cb: Callback) -> Result<PlanToken> {
        let client_id = self.client_id.clone().or(cb.client_id).context("no client id")?;
        let form = [
            ("grant_type", "authorization_code"),
            ("client_id", &client_id),
            ("code", &cb.code),
            ("code_verifier", &self.verifier),
            ("redirect_uri", &self.redirect_uri),
            ("resource", RESOURCE),
        ];
        let tokens = token_request(http, &form).await.map_err(|e| anyhow::anyhow!("{e}"))?;
        let id_token = tokens.id_token.clone().context("the answer has no ID token")?;
        let claims = verify_id_token(http, &id_token, &client_id, Some(&self.nonce)).await?;
        if self.subject.as_ref().is_some_and(|s| *s != claims.sub) {
            bail!("a different ChatGPT account signed in than the one being renewed");
        }
        let token = PlanToken {
            email: claims.email.unwrap_or_else(|| claims.sub.clone()),
            subject: claims.sub,
            client_id,
            id_token,
            access_token: tokens.access_token,
            refresh_token: tokens.refresh_token.context("the answer has no refresh token")?,
            expires_at: now() + tokens.expires_in.unwrap_or(3600),
            scopes: tokens.scope.split_whitespace().map(str::to_owned).collect(),
        };
        Ok(token)
    }
}

#[derive(Deserialize)]
struct Tokens {
    access_token: String,
    refresh_token: Option<String>,
    id_token: Option<String>,
    expires_in: Option<u64>,
    #[serde(default)]
    scope: String,
}

async fn token_request(http: &reqwest::Client, form: &[(&str, &str)]) -> Result<Tokens, TokenError> {
    let resp = crate::send(http.post(token_url()).form(form), " · a sign-in's tokens").await.map_err(|e| TokenError::Temporary(e.to_string()))?;
    let status = resp.status();
    let text = crate::text(resp).await.map_err(|e| TokenError::Temporary(e.to_string()))?;
    if status.is_success() {
        return serde_json::from_str(&text).map_err(|e| TokenError::Temporary(format!("unexpected token answer: {e}")));
    }
    let v: Value = serde_json::from_str(&text).unwrap_or_default();
    let code = v["error"].as_str().or(v["code"].as_str()).unwrap_or("").to_owned();
    let detail = v["error_description"].as_str().unwrap_or(&code).to_owned();
    let dead = [
        "invalid_grant",
        "invalid_refresh_token",
        "token_expired",
        "refresh_token_expired",
        "refresh_token_invalidated",
        "refresh_token_reused",
        "invalid_client",
    ];
    if status.is_client_error() && dead.contains(&code.as_str()) {
        Err(TokenError::SignInAgain(code))
    } else {
        Err(TokenError::Temporary(format!("HTTP {status}: {}", if detail.is_empty() { text } else { detail })))
    }
}

/// New access and refresh tokens for `t`; the old refresh token stops working.
pub async fn refresh(http: &reqwest::Client, t: &PlanToken) -> Result<PlanToken, TokenError> {
    let form = [
        ("grant_type", "refresh_token"),
        ("client_id", t.client_id.as_str()),
        ("refresh_token", t.refresh_token.as_str()),
        ("resource", RESOURCE),
    ];
    let tokens = token_request(http, &form).await?;
    let mut next = t.clone();
    next.access_token = tokens.access_token;
    next.refresh_token = tokens.refresh_token.ok_or_else(|| TokenError::Temporary("no refresh token in the answer".into()))?;
    next.expires_at = now() + tokens.expires_in.unwrap_or(3600);
    if !tokens.scope.is_empty() {
        next.scopes = tokens.scope.split_whitespace().map(str::to_owned).collect();
    }
    if let Some(id) = tokens.id_token {
        next.id_token = id;
    }
    Ok(next)
}

/// End the renewable session on OpenAI's side.
pub async fn revoke(http: &reqwest::Client, t: &PlanToken) -> Result<()> {
    let config: Value = crate::send(http.get(DISCOVERY), "").await?.error_for_status()?.json().await?;
    let endpoint = config["revocation_endpoint"].as_str().context("no revocation endpoint")?;
    let form = [("token", t.refresh_token.as_str()), ("token_type_hint", "refresh_token"), ("client_id", &t.client_id)];
    crate::send(http.post(endpoint).form(&form), "").await?.error_for_status()?;
    Ok(())
}

#[derive(Deserialize)]
struct Claims {
    sub: String,
    email: Option<String>,
    nonce: Option<String>,
}

async fn verify_id_token(http: &reqwest::Client, token: &str, client_id: &str, nonce: Option<&str>) -> Result<Claims> {
    use jsonwebtoken::jwk::JwkSet;
    use jsonwebtoken::{DecodingKey, Validation, decode, decode_header};

    let config: Value = crate::send(http.get(DISCOVERY), "").await?.error_for_status()?.json().await?;
    let jwks_uri = config["jwks_uri"].as_str().context("no jwks_uri in OpenAI's OpenID configuration")?;
    let keys: JwkSet = crate::send(http.get(jwks_uri), "").await?.error_for_status()?.json().await?;
    let header = decode_header(token).context("reading the ID token")?;
    let kid = header.kid.context("the ID token names no key")?;
    let jwk = keys.find(&kid).context("the ID token's key is not among OpenAI's keys")?;
    let key = DecodingKey::from_jwk(jwk)?;
    let mut validation = Validation::new(header.alg);
    validation.set_issuer(&[ISSUER]);
    validation.set_audience(&[client_id]);
    let claims = decode::<Claims>(token, &key, &validation).context("the ID token did not verify")?.claims;
    if nonce.is_some() && claims.nonce.as_deref() != nonce {
        bail!("the ID token was not issued for this sign-in (nonce mismatch)");
    }
    Ok(claims)
}

/// What a ChatGPT-plan error code means for the user, when it is one.
pub fn explain(code: &str) -> Option<String> {
    Some(match code {
        "subscription_sharing_usage_limit_exceeded" => {
            format!("ChatGPT plan usage limit reached (the plan's or sqwrt's own) · manage usage: {USAGE_URL}")
        }
        "subscription_sharing_usage_unavailable" | "subscription_sharing_user_unavailable" => {
            "ChatGPT could not check plan usage right now; try again shortly".into()
        }
        "subscription_sharing_user_not_eligible" => {
            "this ChatGPT account or workspace cannot use its plan in other apps".into()
        }
        "subscription_sharing_invalid_user" => "ChatGPT did not accept the sign-in; sign in again in /providers".into(),
        "subscription_sharing_unsupported_capability" => "the ChatGPT plan route does not support part of this request".into(),
        "subscription_sharing_route_not_supported" => "the ChatGPT plan route does not support this endpoint".into(),
        "chatpass_v2_scope_not_authorized" | "chatpass_v2_invalid_authorization_context" => {
            "the sign-in does not allow using the ChatGPT plan; sign in again and allow it".into()
        }
        _ => return None,
    })
}

/// The error code of an API error body: `{"error": {"code": …}}`, or the
/// `detail` text of an admission failure.
pub fn error_code(body: &str) -> Option<String> {
    let v: Value = serde_json::from_str(body).ok()?;
    v.pointer("/error/code").and_then(Value::as_str).map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn first_sign_in_url_and_callback() {
        let dir = std::env::temp_dir().join(format!("sqwrt-chatgpt-{}", std::process::id()));
        let login = Login::start(&dir, None).await.unwrap();
        let url = login.url().to_owned();
        assert!(url.starts_with(AUTHORIZE));
        for part in ["client_id=dynamic_agent_client", "agent_name_hint=sqwrt", "code_challenge_method=S256", "ext_agent_host_id=urn%3Auuid%3A"] {
            assert!(url.contains(part), "{part} in {url}");
        }
        assert!(url.contains("chatgpt.tokens.use.direct") && url.contains("resource=https%3A%2F%2Fapi.openai.com%2Fv1"));
        assert_eq!(host_id(&dir).unwrap(), host_id(&dir).unwrap(), "the host id is stable");

        // The browser comes back to the loopback address.
        let redirect = login.redirect_uri.clone();
        let state = login.state.clone();
        let browser = tokio::spawn(async move {
            let other = reqwest::get(redirect.replace(CALLBACK, "/favicon.ico")).await.unwrap();
            assert_eq!(other.status(), 404);
            let page = reqwest::get(format!("{redirect}?code=abc&state={state}&client_id=oaiapp_1&scope=openid+email"))
                .await
                .unwrap()
                .text()
                .await
                .unwrap();
            assert!(page.contains("Signed in"));
        });
        let cb = login.callback().await.unwrap();
        browser.await.unwrap();
        assert_eq!(cb, Callback { code: "abc".into(), client_id: Some("oaiapp_1".into()) });

        assert!(login.pasted("http://127.0.0.1/auth/callback?code=x&state=nope&client_id=a").is_err());
        let denied = login.pasted(&format!("?error=access_denied&state={}", login.state)).unwrap_err();
        assert!(format!("{denied}").contains("declined"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn signing_in_again_keeps_the_registration() {
        let dir = std::env::temp_dir().join(format!("sqwrt-chatgpt-again-{}", std::process::id()));
        let saved = PlanToken {
            email: "me@example.com".into(),
            subject: "user-1".into(),
            client_id: "oaiapp_1".into(),
            id_token: "old.id.token".into(),
            access_token: String::new(),
            refresh_token: String::new(),
            expires_at: 0,
            scopes: vec![],
        };
        let login = Login::start(&dir, Some(&saved)).await.unwrap();
        assert!(login.url().contains("client_id=oaiapp_1") && !login.url().contains("agent_name_hint"));
        assert!(login.url().contains("login_hint=me%40example.com"));
        let state = login.state.clone();
        assert_eq!(login.pasted(&format!("?code=c&state={state}")).unwrap().client_id, None);
        assert!(login.pasted(&format!("?code=c&state={state}&client_id=oaiapp_2")).is_err(), "another registration");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn codes() {
        assert!(explain("subscription_sharing_usage_limit_exceeded").unwrap().contains(USAGE_URL));
        assert_eq!(explain("rate_limit"), None);
        assert_eq!(error_code(r#"{"error":{"code":"x","message":"y"}}"#).as_deref(), Some("x"));
    }
}
