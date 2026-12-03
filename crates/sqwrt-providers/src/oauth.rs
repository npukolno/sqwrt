//! Coding subscriptions that sign in through their vendor's own client and
//! are then used the way that client uses them: Kimi Code, Grok, GitHub
//! Copilot, Cline, Kilo, MegaBrain, Muse Code, Claude and CodeBuddy.
//!
//! They share one kind of token and differ in small ways. Most sign in with
//! a device code: the user opens a page and confirms or types a code, while
//! the sign-in asks the vendor until it is through, so it works with a
//! browser on any machine. Cline sends the browser back to the loopback
//! address with a code, and Claude to a page that shows the code to paste.
//!
//! Every wire protocol here is one sqwrt already speaks. What a service adds
//! is how its token is renewed and the headers its own client sends.

use std::collections::{BTreeMap, HashMap};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use base64::Engine;
use base64::engine::general_purpose::{STANDARD_NO_PAD, URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqwrt_llm::{ContentBlock, LlmError, Request};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

pub use crate::chatgpt::TokenError;
use crate::usage::{self, Limit, Usage, number, time};
use crate::{ModelInfo, Protocol};

/// Which vendor a token belongs to, and so how it is renewed and sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Kimi,
    GrokBuild,
    XaiApi,
    Copilot,
    Cline,
    Kilo,
    MegaBrain,
    Muse,
    Claude,
    CodeBuddy,
    CodeBuddyCn,
    Devin,
}

#[derive(Debug)]
pub struct Service {
    /// The provider id, as in `copilot/gpt-5`.
    pub id: &'static str,
    /// How the vendor is named on screen: "Continue with {name}".
    pub name: &'static str,
    /// The catalog's line for it.
    pub title: &'static str,
    pub protocol: Protocol,
    /// The API the provider is stored with; an account can name its own.
    pub base: &'static str,
    pub usage_url: &'static str,
    /// Shown once, after the first account signs in.
    pub first_time: &'static str,
    /// What signing in risks, shown before the first sign-in.
    pub risk: Option<&'static str>,
    pub kind: Kind,
}

/// Every service sqwrt signs in to this way, most used first.
pub const SERVICES: &[Service] = &[
    Service {
        id: "claude",
        name: "Claude",
        title: "Claude Pro / Max plan",
        protocol: Protocol::Anthropic,
        base: "https://api.anthropic.com/v1",
        usage_url: "https://claude.ai/settings/usage",
        first_time: "You're using your Claude plan through the OAuth client of Claude Code: requests count against the \
                     plan's limits. Usage is at https://claude.ai/settings/usage",
        risk: Some("Anthropic's terms allow a Claude plan only in Anthropic's own apps and Claude Code, and sqwrt is neither: \
               it signs in as Claude Code and says it is Claude Code in every request so the API answers.\n\
               Anthropic looks for exactly this and has refused, limited and banned accounts for it, paid plans \
               included. There is no appeal through sqwrt, and a ban takes the whole Claude account with it: its \
               chats, projects and subscription.\n\
               Going ahead is entirely at your own risk. Use an account you can afford to lose."),
        kind: Kind::Claude,
    },
    Service {
        id: "copilot",
        name: "GitHub",
        title: "GitHub Copilot plan",
        protocol: Protocol::OpenAi,
        base: "https://api.githubcopilot.com",
        usage_url: "https://github.com/settings/copilot/features",
        first_time: "You're using your GitHub Copilot plan through the Copilot CLI's OAuth app: requests count as premium \
                     requests of the plan. Usage is at https://github.com/settings/copilot/features",
        risk: Some("GitHub Copilot's API is for GitHub's own clients: sqwrt signs in with the Copilot CLI's OAuth app and sends \
               the headers that client sends.\n\
               GitHub's terms do not allow other clients, and it has suspended Copilot for accounts that used them \
               heavily. A suspension can reach the GitHub account itself.\n\
               Keep the use moderate, or use an account you can afford to lose."),
        kind: Kind::Copilot,
    },
    Service {
        id: "kimi",
        name: "Kimi",
        title: "Kimi Code · sign in",
        protocol: Protocol::OpenAi,
        base: "https://api.kimi.com/coding/v1",
        usage_url: "https://www.kimi.com/code",
        first_time: "You're using your Kimi Code membership through the Kimi Code CLI's sign-in: requests count against \
                     the membership's limits. Usage is at https://www.kimi.com/code",
        risk: Some("Kimi Code's membership is meant for coding tools, but sqwrt signs in with the Kimi Code CLI's own client and \
               sends its device headers, so to Moonshot it looks like that CLI.\n\
               Moonshot can refuse clients that are not its own, and then this provider stops working; an account can \
               also be limited."),
        kind: Kind::Kimi,
    },
    Service {
        id: "grok",
        name: "Grok",
        title: "Grok Build · SuperGrok",
        protocol: Protocol::Responses,
        base: "https://cli-chat-proxy.grok.com/v1",
        usage_url: "https://grok.com/?_s=usage",
        first_time: "You're using your SuperGrok plan through the Grok Build CLI's sign-in and the endpoint that CLI talks \
                     to: requests count against the plan.",
        risk: Some("The Grok Build endpoint is not a published API: sqwrt signs in with the Grok CLI's client and says it is that \
               CLI in every request.\n\
               xAI can change the endpoint or refuse clients that are not its own, and then this provider stops working; \
               an account can also be limited or suspended."),
        kind: Kind::GrokBuild,
    },
    Service {
        id: "xai-plan",
        name: "xAI",
        title: "xAI API · Grok sign-in",
        protocol: Protocol::Responses,
        base: "https://api.x.ai/v1",
        usage_url: "https://console.x.ai",
        first_time: "You're using the xAI API with your Grok account's sign-in, through the Grok CLI's OAuth client. \
                     Your subscription's or team's limits apply; see https://console.x.ai",
        risk: Some("sqwrt signs in to the xAI API with the Grok CLI's OAuth client, not one of its own.\n\
               xAI can refuse that, and then this provider stops working; an account can also be limited."),
        kind: Kind::XaiApi,
    },
    Service {
        id: "cline",
        name: "Cline",
        title: "Cline · ClinePass",
        protocol: Protocol::OpenAi,
        base: "https://api.cline.bot/api/v1",
        usage_url: "https://app.cline.bot/dashboard",
        first_time: "You're using your Cline account: requests spend its credits or ClinePass. Usage is at \
                     https://app.cline.bot/dashboard",
        risk: Some("sqwrt signs in to Cline the way the Cline extension does and sends Cline's client headers.\n\
               Cline can refuse other clients, and then this provider stops working; an account can also be limited."),
        kind: Kind::Cline,
    },
    Service {
        id: "kilo",
        name: "Kilo",
        title: "Kilo Code account",
        protocol: Protocol::OpenAi,
        base: "https://api.kilo.ai/api/openrouter",
        usage_url: "https://app.kilo.ai/profile",
        first_time: "You're using your Kilo account: requests spend its credits. Usage is at https://app.kilo.ai/profile",
        risk: Some("sqwrt signs in with Kilo's device sign-in for editors. Kilo can refuse clients it does not know, and then \
               this provider stops working."),
        kind: Kind::Kilo,
    },
    Service {
        id: "megabrain",
        name: "MegaBrain",
        title: "MegaBrain account",
        protocol: Protocol::OpenAi,
        base: "https://api.getmegabrain.com/api/openrouter",
        usage_url: "https://getmegabrain.com",
        first_time: "You're using your MegaBrain account: requests spend its credits.",
        risk: Some("sqwrt signs in with MegaBrain's device sign-in for editors. MegaBrain can refuse clients it does not know, \
               and then this provider stops working."),
        kind: Kind::MegaBrain,
    },
    Service {
        id: "muse",
        name: "Meta",
        title: "Muse Code (Meta)",
        protocol: Protocol::Responses,
        base: "https://api.meta.ai/v1",
        usage_url: "https://www.meta.ai",
        first_time: "You're using your Muse Code subscription through the Muse Code CLI's sign-in: requests count against \
                     the subscription.",
        risk: Some("Muse Code's subscription key is meant for Meta's own Muse Code client: sqwrt signs in with that client's \
               OAuth app and says it is that client in every request.\n\
               Meta refuses requests it does not attribute to its client, and can suspend the subscription or the Meta \
               account."),
        kind: Kind::Muse,
    },
    Service {
        id: "codebuddy",
        name: "CodeBuddy",
        title: "CodeBuddy (Tencent)",
        protocol: Protocol::OpenAi,
        base: "https://www.codebuddy.ai/v2",
        usage_url: "https://www.codebuddy.ai",
        first_time: "You're using your CodeBuddy account through the CodeBuddy CLI's sign-in: requests count against its \
                     plan.",
        risk: Some("CodeBuddy's chat endpoint is the one its CLI talks to, not a published API: sqwrt signs in the way the CLI \
               does and sends its headers.\n\
               Tencent can refuse other clients, and then this provider stops working; an account can also be locked."),
        kind: Kind::CodeBuddy,
    },
    Service {
        id: "codebuddy-cn",
        name: "CodeBuddy",
        title: "CodeBuddy CN (Tencent)",
        protocol: Protocol::OpenAi,
        base: "https://copilot.tencent.com/v2",
        usage_url: "https://copilot.tencent.com",
        first_time: "You're using your CodeBuddy CN account through the CodeBuddy CLI's sign-in: requests count against \
                     its plan.",
        risk: Some("CodeBuddy's chat endpoint is the one its CLI talks to, not a published API: sqwrt signs in the way the CLI \
               does and sends its headers.\n\
               Tencent can refuse other clients, and then this provider stops working; an account can also be locked."),
        kind: Kind::CodeBuddyCn,
    },
    Service {
        id: "devin",
        name: "Devin",
        title: "Devin · CLI agent",
        protocol: Protocol::Acp,
        base: crate::devin::BASE,
        usage_url: "https://app.devin.ai",
        first_time: "You're using your Devin account through the Devin CLI's own agent, which sqwrt runs as its model: \
                     requests count against the account's plan. Pick a Claude or GPT model; SWE models call tools \
                     natively and answer nothing here.",
        // The Devin CLI is Cognition's own client, signed in its own way.
        risk: None,
        kind: Kind::Devin,
    },
];

pub fn service(id: &str) -> Option<&'static Service> {
    SERVICES.iter().find(|s| s.id == id)
}

fn kind_of(id: &str) -> Option<Kind> {
    service(id).map(|s| s.kind)
}

// ── what the vendors' own clients are registered as ────────────────────

const KIMI_CLIENT: &str = "17e5f671-d194-4dfb-9706-5516cb48c098";
const KIMI_DEVICE: &str = "https://auth.kimi.com/api/oauth/device_authorization";
const KIMI_TOKEN: &str = "https://auth.kimi.com/api/oauth/token";
const KIMI_VERSION: &str = "2.1.1";

const GROK_CLIENT: &str = "b1a00492-073a-47ea-816f-4c329264a828";
const GROK_DEVICE: &str = "https://auth.x.ai/oauth2/device/code";
const GROK_TOKEN: &str = "https://auth.x.ai/oauth2/token";
const GROK_SCOPES: &str = "openid profile email offline_access grok-cli:access api:access conversations:read \
                           conversations:write workspaces:read workspaces:write";
const GROK_VERSION: &str = "1.0.41";

const COPILOT_CLIENT: &str = "Iv1.b507a08c87ecfe98";
const GITHUB_DEVICE: &str = "https://github.com/login/device/code";
const GITHUB_TOKEN: &str = "https://github.com/login/oauth/access_token";
const GITHUB_USER: &str = "https://api.github.com/user";
const COPILOT_TOKEN: &str = "https://api.github.com/copilot_internal/v2/token";
/// What the plan allows and has left, as Copilot's own clients ask.
const COPILOT_USER: &str = "https://api.github.com/copilot_internal/user";
const COPILOT_VERSION: &str = "1.0.91";
const COPILOT_API_VERSION: &str = "2026-08-01";

const CLINE_API: &str = "https://api.cline.bot/api/v1";

const MUSE_CLIENT: &str = "1031625952748946";
const MUSE_DEVICE: &str = "https://auth.meta.com/oidc/device/authorization/";
const MUSE_TOKEN: &str = "https://auth.meta.com/oidc/device/token/";
const MUSE_MINT: &str = "https://api.meta.ai/muse-code/key";
const MUSE_AUTH_AGENT: &str = "muse-code/1.0.2";
const MUSE_VERSION: &str = "1.4.14";
const MUSE_BUILD: &str = "dec7d7497fecdad135ec5835a8161dbc92e55b58";

const CLAUDE_CLIENT: &str = "9d1c250a-e61b-44d9-88ed-5944d1962f5e";
const CLAUDE_AUTHORIZE: &str = "https://claude.ai/oauth/authorize";
const CLAUDE_TOKEN: &str = "https://api.anthropic.com/v1/oauth/token";
/// Claude's sign-in shows the code on this page rather than coming back to sqwrt.
const CLAUDE_REDIRECT: &str = "https://platform.claude.com/oauth/code/callback";
const CLAUDE_SCOPES: &str = "org:create_api_key user:profile user:inference user:sessions:claude_code user:mcp_servers";
const CLAUDE_VERSION: &str = "2.1.280";
/// What Claude Code's `/usage` reads.
const CLAUDE_USAGE: &str = "https://api.anthropic.com/api/oauth/usage";
/// The API answers a plan's token only for requests that say they are Claude Code.
const CLAUDE_IDENTITY: &str = "You are Claude Code, Anthropic's official CLI for Claude.";

const CODEBUDDY: &str = "https://www.codebuddy.ai";
const CODEBUDDY_CN: &str = "https://copilot.tencent.com";
const CODEBUDDY_VERSION: &str = "2.175.0";
const CODEBUDDY_CN_VERSION: &str = "2.108.1";
/// What CodeBuddy answers while the user has not finished signing in.
const CODEBUDDY_PENDING: i64 = 11217;

/// The Devin CLI's own browser sign-in: it registered this loopback address, so the port is fixed.
const DEVIN_AUTHORIZE: &str = "https://app.devin.ai/auth/cli/continue";
const DEVIN_TOKEN: &str = "https://api.devin.ai/auth/cli/token";
const DEVIN_PORT: u16 = 59653;
/// What the Devin CLI puts in front of the session token it is given.
const DEVIN_TOKEN_PREFIX: &str = "devin-session-token$";

const DEVICE_GRANT: &str = "urn:ietf:params:oauth:grant-type:device_code";
const CALLBACK: &str = "/callback";
const REFRESH_AHEAD: u64 = 300;
const LOGIN_TIMEOUT: Duration = Duration::from_secs(900);

static SERVER: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// Send every request of these sign-ins to a fake server. Tests only.
#[doc(hidden)]
pub fn use_server_for_tests(base: String) {
    let _ = SERVER.set(base);
}

/// `url`, on the fake server when there is one.
fn at(url: &str) -> String {
    match SERVER.get() {
        Some(base) => {
            let rest = url.split_once("://").map_or(url, |(_, r)| r);
            format!("{base}{}", rest.find('/').map_or("", |i| &rest[i..]))
        }
        None => url.to_owned(),
    }
}

// ── the token ───────────────────────────────────────────────────────────

/// One signed-in account of any of these services.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OAuthToken {
    /// The service's id, which says how the rest is used.
    pub service: String,
    pub email: String,
    pub access_token: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub refresh_token: String,
    /// Unix seconds; 0 when the access token does not expire.
    #[serde(default)]
    pub expires_at: u64,
    /// What requests carry when it is not the access token: Copilot's
    /// short-lived token, Muse Code's subscription key.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub api_key: String,
    #[serde(default)]
    pub api_expires_at: u64,
    /// The account's own API host, when the vendor names one.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub base_url: String,
    /// The plan, when the vendor says.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub plan: String,
    /// What the vendor ties the account to: a device id, a user id.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub extra: BTreeMap<String, String>,
}

impl std::fmt::Debug for OAuthToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OAuthToken")
            .field("service", &self.service)
            .field("email", &self.email)
            .field("expires_at", &self.expires_at)
            .finish_non_exhaustive()
    }
}

impl OAuthToken {
    fn new(service: &Service) -> Self {
        Self {
            service: service.id.into(),
            email: String::new(),
            access_token: String::new(),
            refresh_token: String::new(),
            expires_at: 0,
            api_key: String::new(),
            api_expires_at: 0,
            base_url: String::new(),
            plan: String::new(),
            extra: BTreeMap::new(),
        }
    }

    pub fn kind(&self) -> Option<Kind> {
        kind_of(&self.service)
    }

    /// The plan in words worth showing.
    pub fn plan(&self) -> String {
        match (&self.plan, service(&self.service)) {
            (p, _) if !p.is_empty() => p.clone(),
            (_, Some(s)) => s.title.into(),
            _ => self.service.clone(),
        }
    }

    /// Requests go with a key minted from the access token.
    fn needs_key(&self) -> bool {
        matches!(self.kind(), Some(Kind::Copilot | Kind::Muse))
    }

    pub fn expires_soon(&self) -> bool {
        let soon = |at: u64| at != 0 && at <= now() + REFRESH_AHEAD;
        soon(self.expires_at) || (self.needs_key() && (self.api_key.is_empty() || soon(self.api_expires_at)))
    }

    /// What goes in the `Authorization` header.
    pub fn bearer(&self) -> String {
        match self.kind() {
            Some(Kind::Copilot | Kind::Muse) => self.api_key.clone(),
            // Cline's API takes its auth provider's token by that provider's name.
            Some(Kind::Cline) => format!("workos:{}", self.access_token),
            _ => self.access_token.clone(),
        }
    }

    fn base<'a>(&'a self, fallback: &'a str) -> &'a str {
        if self.base_url.is_empty() { fallback } else { &self.base_url }
    }

    /// Take a token answer: a new access token, and a new refresh token when it rotates.
    fn renewed(&mut self, v: &Value, default_life: u64) {
        if let Some(a) = v["access_token"].as_str() {
            self.access_token = a.to_owned();
        }
        if let Some(r) = v["refresh_token"].as_str().filter(|r| !r.is_empty()) {
            self.refresh_token = r.to_owned();
        }
        let life = v["expires_in"].as_u64().or_else(|| v["expires_in"].as_str()?.parse().ok()).unwrap_or(default_life);
        self.expires_at = if life == 0 { 0 } else { now() + life };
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

/// The claims of a JWT, unverified: only to name the account.
fn claims(jwt: &str) -> Value {
    jwt.split('.')
        .nth(1)
        .and_then(|p| URL_SAFE_NO_PAD.decode(p.trim_end_matches('=')).ok())
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn named(c: &Value) -> Option<String> {
    ["email", "preferred_username", "name", "user_id", "sub"]
        .iter()
        .find_map(|k| c[*k].as_str().filter(|s| !s.is_empty()))
        .map(str::to_owned)
}

// ── what each vendor's client says about itself ─────────────────────────

type Headers = Vec<(&'static str, String)>;

fn with(rb: reqwest::RequestBuilder, headers: Headers) -> reqwest::RequestBuilder {
    headers.into_iter().fold(rb, |rb, (k, v)| rb.header(k, v))
}

/// Printable ASCII, as header values must be.
fn ascii(s: &str) -> String {
    let s: String = s.chars().filter(|c| (' '..='~').contains(c)).collect();
    match s.trim() {
        "" => "unknown".into(),
        s => s.to_owned(),
    }
}

fn hostname() -> String {
    let name = std::fs::read_to_string("/etc/hostname").ok().or_else(|| std::env::var("HOSTNAME").ok());
    ascii(&name.or_else(|| std::env::var("COMPUTERNAME").ok()).unwrap_or_default())
}

fn os_release() -> String {
    ascii(&std::fs::read_to_string("/proc/sys/kernel/osrelease").unwrap_or_default())
}

fn os_name() -> &'static str {
    match std::env::consts::OS {
        "macos" => "macOS",
        "windows" => "Windows",
        "linux" => "Linux",
        other => other,
    }
}

/// The device Kimi ties an account to; refreshes must come from the same one.
fn kimi_identity(extra: &BTreeMap<String, String>) -> Headers {
    let release = os_release();
    vec![
        ("X-Msh-Platform", "kimi_code_cli".into()),
        ("X-Msh-Version", KIMI_VERSION.into()),
        ("X-Msh-Device-Name", hostname()),
        ("X-Msh-Device-Model", format!("{} {release} {}", os_name(), std::env::consts::ARCH)),
        ("X-Msh-Os-Version", release),
        ("X-Msh-Device-Id", extra.get("device_id").cloned().unwrap_or_default()),
    ]
}

fn grok_agent() -> String {
    format!("grok-shell/{GROK_VERSION} ({}; {})", std::env::consts::OS, std::env::consts::ARCH)
}

fn grok_auth_headers() -> Headers {
    vec![("x-grok-client-version", GROK_VERSION.into()), ("x-grok-client-surface", "ui".into())]
}

fn copilot_token_headers() -> Headers {
    vec![
        ("user-agent", "GithubCopilot/1.0".into()),
        ("editor-version", format!("copilot/{COPILOT_VERSION}")),
        ("editor-plugin-version", format!("copilot/{COPILOT_VERSION}")),
    ]
}

fn muse_auth_headers() -> Headers {
    vec![("user-agent", MUSE_AUTH_AGENT.into())]
}

/// One Muse Code session per sqwrt process, as one run of its CLI has.
fn muse_session() -> &'static str {
    static SESSION: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    SESSION.get_or_init(|| uuid::Uuid::now_v7().to_string())
}

fn codebuddy_host(kind: Kind) -> &'static str {
    if kind == Kind::CodeBuddyCn { CODEBUDDY_CN } else { CODEBUDDY }
}

fn codebuddy_agent(kind: Kind) -> String {
    let v = if kind == Kind::CodeBuddyCn { CODEBUDDY_CN_VERSION } else { CODEBUDDY_VERSION };
    format!("CLI/{v} CodeBuddy/{v}")
}

fn codebuddy_auth_headers(kind: Kind) -> Headers {
    let domain = codebuddy_host(kind).trim_start_matches("https://");
    vec![
        ("user-agent", codebuddy_agent(kind)),
        ("x-requested-with", "XMLHttpRequest".into()),
        ("x-domain", domain.into()),
        ("x-product", "SaaS".into()),
    ]
}

fn kilo_api(kind: Kind) -> &'static str {
    if kind == Kind::MegaBrain { "https://api.getmegabrain.com" } else { "https://api.kilo.ai" }
}

/// The headers and auth of a request to the service's API. `req` is the
/// chat request, when it is one; some clients describe the turn in headers.
pub(crate) fn request_headers(
    rb: reqwest::RequestBuilder,
    t: &OAuthToken,
    key: &str,
    req: Option<&Request>,
) -> reqwest::RequestBuilder {
    let Some(kind) = t.kind() else { return rb.bearer_auth(key) };
    let rb = rb.bearer_auth(key);
    let headers: Headers = match kind {
        Kind::Kimi => {
            let mut h = kimi_identity(&t.extra);
            h.push(("user-agent", format!("kimi-code-cli/{KIMI_VERSION}")));
            h
        }
        Kind::GrokBuild => {
            let mut h = vec![
                ("x-grok-client-version", GROK_VERSION.into()),
                ("x-grok-client-identifier", "grok-shell".into()),
                ("x-grok-client-mode", "headless".into()),
                ("user-agent", grok_agent()),
                ("x-xai-token-auth", "xai-grok-cli".into()),
                ("x-authenticateresponse", "authenticate-response".into()),
            ];
            if let Some(id) = t.extra.get("user_id") {
                h.push(("x-userid", id.clone()));
                h.push(("x-grok-user-id", id.clone()));
            }
            // A team's token speaks for the team, not for one person's address.
            if !matches!(t.extra.get("principal_type").map(String::as_str), Some("team" | "organization")) {
                h.push(("x-email", t.email.clone()));
            }
            if let Some(req) = req {
                h.push(("x-grok-model-override", req.model.clone()));
            }
            h
        }
        Kind::XaiApi | Kind::Devin => Vec::new(),
        Kind::Copilot => {
            let id = || uuid::Uuid::new_v4().to_string();
            // A turn that answers a tool call is the agent's, not the user's,
            // and is not billed as a premium request of its own.
            let last = req.and_then(|r| r.messages.last());
            let agent = last.is_some_and(|m| m.content.iter().any(|b| matches!(b, ContentBlock::ToolResult { .. })));
            let images = req.is_some_and(|r| r.messages.iter().any(|m| m.content.iter().any(|b| matches!(b, ContentBlock::Image(_)))));
            let mut h = vec![
                ("copilot-integration-id", "copilot-developer-cli".into()),
                ("editor-version", format!("copilot/{COPILOT_VERSION}")),
                ("user-agent", format!("copilot/{COPILOT_VERSION} ({}) term/unknown", std::env::consts::OS)),
                ("openai-intent", "conversation-agent".into()),
                ("x-interaction-type", "conversation-user".into()),
                ("copilot-harness-id", "copilot-sdk".into()),
                ("x-github-api-version", COPILOT_API_VERSION.into()),
                ("x-client-machine-id", t.extra.get("machine_id").cloned().unwrap_or_default()),
                ("x-initiator", if agent { "agent" } else { "user" }.into()),
                ("x-request-id", id()),
                ("x-interaction-id", id()),
                ("x-agent-task-id", id()),
                ("x-github-repository-nwo", "__no_repository__".into()),
                ("x-github-repository-host", "__no_repository__".into()),
            ];
            if req.is_some() {
                h.push(("x-stainless-helper-method", "stream".into()));
            }
            if images {
                h.push(("copilot-vision-request", "true".into()));
            }
            h
        }
        Kind::Cline => {
            let version = env!("CARGO_PKG_VERSION");
            vec![
                ("http-referer", "https://cline.bot".into()),
                ("x-title", "Cline".into()),
                ("user-agent", format!("Cline/{version}")),
                ("x-is-multiroot", "false".into()),
                ("x-client-type", "sqwrt".into()),
                ("x-client-version", version.into()),
                ("x-platform", std::env::consts::OS.into()),
                ("x-platform-version", os_release()),
                ("x-core-version", version.into()),
            ]
        }
        Kind::Kilo | Kind::MegaBrain => vec![("x-kilocode-editorname", "sqwrt".into())],
        Kind::Muse => {
            let os = std::env::consts::OS;
            let session = muse_session().to_owned();
            vec![
                (
                    "user-agent",
                    format!("muse-build/{MUSE_VERSION} (non-interactive; {os}-{}; build {MUSE_BUILD})", std::env::consts::ARCH),
                ),
                ("x-client-id", "tbh:exec".into()),
                ("x-tbh-session-id", session.clone()),
                ("x-meta-ai-gateway-session-id", session.clone()),
                ("x-tbh-thread-id", session.clone()),
                ("x-tbh-root-session-id", session),
                ("x-tbh-agent-role", "main".into()),
                ("traceparent", format!("00-{}-{}-01", hex(16), hex(8))),
            ]
        }
        Kind::Claude => vec![
            ("anthropic-version", crate::ANTHROPIC_VERSION.into()),
            ("anthropic-beta", "claude-code-20250219,oauth-2025-04-20,interleaved-thinking-2025-05-14".into()),
            ("user-agent", format!("claude-cli/{CLAUDE_VERSION} (external, cli)")),
            ("x-app", "cli".into()),
        ],
        Kind::CodeBuddy | Kind::CodeBuddyCn => {
            let mut h = vec![
                ("user-agent", codebuddy_agent(kind)),
                ("x-product", "SaaS".into()),
                ("x-ide-type", "CLI".into()),
                ("x-ide-name", "CLI".into()),
                ("x-requested-with", "XMLHttpRequest".into()),
                ("x-codebuddy-request", "1".into()),
            ];
            if kind == Kind::CodeBuddy {
                h.push(("x-ide-version", CODEBUDDY_VERSION.into()));
            }
            h
        }
    };
    with(rb, headers)
}

fn hex(n: usize) -> String {
    let mut buf = vec![0u8; n];
    getrandom::fill(&mut buf).expect("system randomness");
    buf.iter().map(|b| format!("{b:02x}")).collect()
}

/// Shape a chat request the way the service's client sends it; returns the path.
pub(crate) fn prepare(t: &OAuthToken, path: &'static str, body: &mut Value) -> &'static str {
    match t.kind() {
        Some(Kind::Claude) => {
            let identity = json!({ "type": "text", "text": CLAUDE_IDENTITY });
            match body["system"].as_array_mut() {
                Some(blocks) => blocks.insert(0, identity),
                None => body["system"] = json!([identity]),
            }
            "messages?beta=true"
        }
        _ => path,
    }
}

// ── signing in ──────────────────────────────────────────────────────────

/// What the vendor answered, to be turned into a token.
pub struct Callback(Answer);

enum Answer {
    /// A device sign-in went through: the token answer.
    Tokens(Value),
    /// The browser came back with a code.
    Code { code: String, state: Option<String> },
}

enum Step {
    /// Open `url`, confirm or type `user_code`; sqwrt asks until it is through.
    Device { code: String, user_code: Option<String>, url: String, interval: u64, deadline: Instant },
    /// Open `url`; the browser comes back to `listener`, or the code is pasted.
    Browser { url: String, listener: Option<TcpListener>, redirect_uri: String, state: String, verifier: String },
}

/// A sign-in in progress.
pub struct Login {
    service: &'static Service,
    http: reqwest::Client,
    /// The account being signed in again, which the answer must match.
    again: Option<String>,
    /// Carried into the token: what the vendor ties the account to.
    extra: BTreeMap<String, String>,
    step: Step,
}

impl Login {
    /// Prepare a sign-in to `id`: a new account, or `again` to renew one.
    pub async fn start(http: &reqwest::Client, id: &str, again: Option<&OAuthToken>) -> Result<Self> {
        let service = service(id).with_context(|| format!("no sign-in for `{id}`"))?;
        let mut extra = again.map(|t| t.extra.clone()).unwrap_or_default();
        let step = match service.kind {
            Kind::Kimi => {
                extra.entry("device_id".into()).or_insert_with(|| uuid::Uuid::new_v4().to_string());
                let rb = with(http.post(at(KIMI_DEVICE)), kimi_identity(&extra));
                device_code(rb.form(&[("client_id", KIMI_CLIENT)])).await?
            }
            Kind::GrokBuild | Kind::XaiApi => {
                let form = [("client_id", GROK_CLIENT), ("scope", GROK_SCOPES), ("referrer", "grok-build")];
                device_code(with(http.post(at(GROK_DEVICE)), grok_auth_headers()).form(&form)).await?
            }
            Kind::Copilot => {
                extra.entry("machine_id".into()).or_insert_with(|| uuid::Uuid::new_v4().to_string());
                device_code(http.post(at(GITHUB_DEVICE)).form(&[("client_id", COPILOT_CLIENT), ("scope", "read:user")])).await?
            }
            Kind::Muse => device_code(with(http.post(at(MUSE_DEVICE)), muse_auth_headers()).form(&[("client_id", MUSE_CLIENT)])).await?,
            Kind::Kilo | Kind::MegaBrain => {
                let url = at(&format!("{}/api/device-auth/codes", kilo_api(service.kind)));
                let v = answer(http.post(url).header("content-type", "application/json")).await.context("asking for a sign-in code")?;
                let code = v["code"].as_str().context("no code in the answer")?.to_owned();
                Step::Device {
                    url: page(v["verificationUrl"].as_str())?,
                    user_code: Some(code.clone()),
                    code,
                    interval: 3,
                    deadline: Instant::now() + Duration::from_secs(v["expiresIn"].as_u64().unwrap_or(300)),
                }
            }
            Kind::CodeBuddy | Kind::CodeBuddyCn => {
                let platform = if service.kind == Kind::CodeBuddyCn { "CLI" } else { "ide" };
                let url = at(&format!("{}/v2/plugin/auth/state?platform={platform}", codebuddy_host(service.kind)));
                let mut headers = codebuddy_auth_headers(service.kind);
                headers.extend([("x-no-authorization", "true".into()), ("x-no-user-id", "true".into())]);
                let rb = with(http.post(url), headers).header("content-type", "application/json").body("{}");
                let v = answer(rb).await.context("asking CodeBuddy for a sign-in")?;
                let Some(state) = v["data"]["state"].as_str().map(str::to_owned).or_else(|| v["data"]["state"].as_i64().map(|n| n.to_string())) else {
                    bail!("CodeBuddy did not start a sign-in: {}", v["msg"].as_str().unwrap_or("no state in the answer"));
                };
                Step::Device {
                    url: page(v["data"]["authUrl"].as_str().or(v["data"]["url"].as_str()))?,
                    user_code: None,
                    code: state,
                    interval: 5,
                    deadline: Instant::now() + Duration::from_secs(600),
                }
            }
            Kind::Cline => {
                let listener = TcpListener::bind(("127.0.0.1", 0)).await.context("opening the local callback port")?;
                let redirect_uri = format!("http://127.0.0.1:{}{CALLBACK}", listener.local_addr()?.port());
                let url = format!(
                    "{}/auth/authorize?client_type=extension&callback_url={r}&redirect_uri={r}",
                    at(CLINE_API),
                    r = encode(&redirect_uri)
                );
                Step::Browser { url, listener: Some(listener), redirect_uri, state: String::new(), verifier: String::new() }
            }
            Kind::Devin => {
                let listener = TcpListener::bind(("127.0.0.1", DEVIN_PORT))
                    .await
                    .with_context(|| format!("port {DEVIN_PORT} is taken: is `devin auth login` running?"))?;
                let redirect_uri = format!("http://127.0.0.1:{DEVIN_PORT}{CALLBACK}");
                // The Devin CLI sends a 96-byte verifier.
                let (state, verifier) = (random(32), random(96));
                let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
                let params = [
                    ("redirect_uri", redirect_uri.as_str()),
                    ("state", &state),
                    ("prompt", "select_account"),
                    ("code_challenge", &challenge),
                    ("code_challenge_method", "S256"),
                ];
                let query: Vec<String> = params.iter().map(|(k, v)| format!("{k}={}", encode(v))).collect();
                let url = format!("{}?{}", at(DEVIN_AUTHORIZE), query.join("&"));
                Step::Browser { url, listener: Some(listener), redirect_uri, state, verifier }
            }
            Kind::Claude => {
                let (state, verifier) = (random(32), random(48));
                let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
                let params = [
                    ("code", "true"),
                    ("client_id", CLAUDE_CLIENT),
                    ("response_type", "code"),
                    ("redirect_uri", CLAUDE_REDIRECT),
                    ("scope", CLAUDE_SCOPES),
                    ("code_challenge", &challenge),
                    ("code_challenge_method", "S256"),
                    ("state", &state),
                    // A new sign-in each time, so a second account does not
                    // take over the first one's session.
                    ("prompt", "login"),
                ];
                let query: Vec<String> = params.iter().map(|(k, v)| format!("{k}={}", encode(v))).collect();
                let url = format!("{}?{}", at(CLAUDE_AUTHORIZE), query.join("&"));
                Step::Browser { url, listener: None, redirect_uri: CLAUDE_REDIRECT.into(), state, verifier }
            }
        };
        Ok(Self { service, http: http.clone(), again: again.map(|t| t.email.clone()), extra, step })
    }

    /// The page to open in the browser.
    pub fn url(&self) -> &str {
        match &self.step {
            Step::Device { url, .. } | Step::Browser { url, .. } => url,
        }
    }

    /// The code to confirm or type on that page, for a device sign-in.
    pub fn user_code(&self) -> Option<&str> {
        match &self.step {
            Step::Device { user_code, .. } => user_code.as_deref(),
            Step::Browser { .. } => None,
        }
    }

    /// Whether the sign-in finishes by itself once the user is through on the page.
    pub fn polls(&self) -> bool {
        matches!(self.step, Step::Device { .. })
    }

    /// Whether the answer is pasted by hand rather than coming back by itself.
    pub fn wants_paste(&self) -> bool {
        matches!(self.step, Step::Browser { listener: None, .. })
    }

    /// Wait for the vendor: poll a device sign-in, or wait for the browser.
    pub async fn callback(&self) -> Result<Callback> {
        match &self.step {
            Step::Device { code, interval, deadline, .. } => Ok(Callback(Answer::Tokens(self.poll(code, *interval, *deadline).await?))),
            Step::Browser { listener: Some(listener), .. } => {
                tokio::time::timeout(LOGIN_TIMEOUT, self.listen(listener)).await.context("the sign-in timed out")?
            }
            // The page shows the code; only a paste finishes it.
            Step::Browser { listener: None, .. } => std::future::pending().await,
        }
    }

    /// What the browser showed or ended up on, pasted by hand.
    pub fn pasted(&self, text: &str) -> Result<Callback> {
        let text = text.trim();
        match &self.step {
            Step::Device { .. } => bail!("nothing to paste here: finish signing in on the page and sqwrt notices by itself"),
            // Claude's page shows `code#state`.
            Step::Browser { listener: None, .. } if !text.contains("code=") => {
                let (code, state) = text.split_once('#').unwrap_or((text, ""));
                self.check(code, (!state.is_empty()).then(|| state.to_owned()))
            }
            Step::Browser { .. } => self.parse(text.split_once('?').map_or(text, |(_, q)| q)),
        }
    }

    fn parse(&self, query: &str) -> Result<Callback> {
        let params: HashMap<String, String> =
            query.split(['&', '#']).filter_map(|kv| kv.split_once('=')).map(|(k, v)| (decode(k), decode(v))).collect();
        if let Some(err) = params.get("error") {
            if err == "access_denied" {
                bail!("access was declined in the browser");
            }
            bail!("{err}: {}", params.get("error_description").map_or("", |d| d.as_str()));
        }
        let code = params.get("code").context("no authorization code in the answer")?;
        self.check(code, params.get("state").cloned())
    }

    fn check(&self, code: &str, state: Option<String>) -> Result<Callback> {
        if let Step::Browser { state: ours, .. } = &self.step
            && !ours.is_empty()
            && state.as_deref() != Some(ours)
        {
            bail!("the answer does not belong to this sign-in (state mismatch)");
        }
        if code.is_empty() {
            bail!("no authorization code in the answer");
        }
        Ok(Callback(Answer::Code { code: code.to_owned(), state }))
    }

    async fn listen(&self, listener: &TcpListener) -> Result<Callback> {
        loop {
            let (mut sock, _) = listener.accept().await?;
            let mut buf = vec![0u8; 16384];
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
    }

    /// Ask the vendor until the user is through, declines, or the code expires.
    async fn poll(&self, code: &str, interval: u64, deadline: Instant) -> Result<Value> {
        let mut wait = if SERVER.get().is_some() { 0 } else { interval.max(1) };
        loop {
            tokio::time::sleep(Duration::from_secs(wait)).await;
            if Instant::now() > deadline {
                bail!("the code expired before the sign-in finished; start again");
            }
            match self.poll_once(code).await? {
                Poll::Done(v) => return Ok(v),
                Poll::Pending => {}
                Poll::SlowDown => wait += if SERVER.get().is_some() { 0 } else { 5 },
            }
        }
    }

    async fn poll_once(&self, code: &str) -> Result<Poll> {
        let http = &self.http;
        let kind = self.service.kind;
        let form = |client: &'static str| [("client_id", client.to_owned()), ("device_code", code.to_owned()), ("grant_type", DEVICE_GRANT.into())];
        let rb = match kind {
            Kind::Kimi => with(http.post(at(KIMI_TOKEN)), kimi_identity(&self.extra)).form(&form(KIMI_CLIENT)),
            Kind::GrokBuild | Kind::XaiApi => with(http.post(at(GROK_TOKEN)), grok_auth_headers()).form(&form(GROK_CLIENT)),
            Kind::Copilot => http.post(at(GITHUB_TOKEN)).form(&form(COPILOT_CLIENT)),
            Kind::Muse => with(http.post(at(MUSE_TOKEN)), muse_auth_headers()).form(&form(MUSE_CLIENT)),
            Kind::Kilo | Kind::MegaBrain => {
                let Ok(resp) = http.get(at(&format!("{}/api/device-auth/codes/{code}", kilo_api(kind)))).send().await else {
                    return Ok(Poll::Pending);
                };
                return match resp.status().as_u16() {
                    202 => Ok(Poll::Pending),
                    403 => bail!("access was declined in the browser"),
                    410 => bail!("the code expired before the sign-in finished; start again"),
                    s if !(200..300).contains(&s) => Ok(Poll::Pending),
                    _ => {
                        let v: Value = resp.json().await.unwrap_or_default();
                        Ok(match v["token"].as_str() {
                            Some(token) if v["status"] == "approved" => {
                                Poll::Done(json!({ "access_token": token, "email": v["userEmail"] }))
                            }
                            _ => Poll::Pending,
                        })
                    }
                };
            }
            Kind::CodeBuddy | Kind::CodeBuddyCn => {
                let url = at(&format!("{}/v2/plugin/auth/token?state={}", codebuddy_host(kind), encode(code)));
                let mut headers = codebuddy_auth_headers(kind);
                headers.extend([
                    ("x-no-authorization", "true".into()),
                    ("x-no-user-id", "true".into()),
                    ("x-no-enterprise-id", "true".into()),
                    ("x-no-department-info", "true".into()),
                ]);
                let Ok(resp) = with(http.get(url), headers).header("accept", "application/json").send().await else {
                    return Ok(Poll::Pending);
                };
                if !resp.status().is_success() {
                    return Ok(Poll::Pending);
                }
                let v: Value = resp.json().await.unwrap_or_default();
                let data = &v["data"];
                return match v["code"].as_i64() {
                    Some(0) if data["accessToken"].is_string() => Ok(Poll::Done(json!({
                        "access_token": data["accessToken"],
                        "refresh_token": data["refreshToken"],
                        "expires_in": data["expiresIn"],
                    }))),
                    Some(CODEBUDDY_PENDING) | None => Ok(Poll::Pending),
                    Some(other) => bail!("CodeBuddy: {} ({other})", v["msg"].as_str().unwrap_or("the sign-in failed")),
                };
            }
            Kind::Cline | Kind::Claude | Kind::Devin => unreachable!("browser sign-ins are not polled"),
        };
        let Ok(resp) = rb.header("accept", "application/json").send().await else { return Ok(Poll::Pending) };
        let status = resp.status();
        let v: Value = resp.json().await.unwrap_or_default();
        if v["access_token"].as_str().is_some_and(|a| !a.is_empty()) {
            return Ok(Poll::Done(v));
        }
        Ok(match v["error"].as_str() {
            Some("authorization_pending") => Poll::Pending,
            Some("slow_down") => Poll::SlowDown,
            Some("access_denied") => bail!("access was declined in the browser"),
            Some("expired_token") => bail!("the code expired before the sign-in finished; start again"),
            Some(e) => bail!("{e}: {}", v["error_description"].as_str().unwrap_or("the sign-in failed")),
            // A server error or a page that is not JSON: try again.
            None if status.is_server_error() || status.is_success() => Poll::Pending,
            None => bail!("the sign-in failed: HTTP {status}"),
        })
    }

    /// Turn the answer into a signed-in account.
    pub async fn finish(self, http: &reqwest::Client, cb: Callback) -> Result<OAuthToken> {
        let service = self.service;
        let mut t = OAuthToken::new(service);
        t.extra = self.extra.clone();
        match (service.kind, cb.0, &self.step) {
            (Kind::Cline, Answer::Code { code, .. }, Step::Browser { redirect_uri, .. }) => cline_tokens(http, &mut t, &code, redirect_uri).await?,
            (Kind::Devin, Answer::Code { code, .. }, Step::Browser { verifier, .. }) => {
                let body = json!({ "code": code, "code_verifier": verifier });
                let v = answer(http.post(at(DEVIN_TOKEN)).json(&body)).await.context("exchanging Devin's code")?;
                let token = v["token"].as_str().filter(|t| !t.trim().is_empty()).context("Devin answered without a token")?;
                let token = token.trim();
                t.access_token =
                    if token.starts_with(DEVIN_TOKEN_PREFIX) { token.to_owned() } else { format!("{DEVIN_TOKEN_PREFIX}{token}") };
                let (email, plan) = crate::devin::whoami(&t.access_token).await?;
                t.email = email;
                if !plan.is_empty() {
                    t.plan = format!("Devin · {plan}");
                }
            }
            (Kind::Claude, Answer::Code { code, state }, Step::Browser { verifier, state: ours, .. }) => {
                let body = json!({
                    "code": code,
                    "state": state.as_deref().unwrap_or(ours),
                    "grant_type": "authorization_code",
                    "client_id": CLAUDE_CLIENT,
                    "redirect_uri": CLAUDE_REDIRECT,
                    "code_verifier": verifier,
                });
                let v = answer(http.post(at(CLAUDE_TOKEN)).json(&body)).await.context("exchanging Claude's code")?;
                t.renewed(&v, 3600);
                t.email = v["account"]["email_address"].as_str().map(str::to_owned).unwrap_or_else(|| "Claude account".into());
                if let Some(org) = v["organization"]["name"].as_str() {
                    t.plan = format!("Claude · {org}");
                }
            }
            (kind, Answer::Tokens(v), Step::Device { .. }) => {
                t.renewed(&v, 0);
                match kind {
                    Kind::Kimi => t.email = named(&claims(&t.access_token)).unwrap_or_else(|| "Kimi account".into()),
                    Kind::GrokBuild | Kind::XaiApi => {
                        if t.expires_at == 0 {
                            t.expires_at = now() + 21600;
                        }
                        grok_identity(&mut t, v["id_token"].as_str());
                    }
                    Kind::Copilot => {
                        copilot_key(http, &mut t).await.map_err(|e| anyhow::anyhow!("{e}"))?;
                        let user: Value = with(http.get(at(GITHUB_USER)), copilot_token_headers())
                            .header("authorization", format!("token {}", t.access_token))
                            .send()
                            .await?
                            .json()
                            .await
                            .unwrap_or_default();
                        t.email = user["email"].as_str().or(user["login"].as_str()).unwrap_or("GitHub account").to_owned();
                        if let Some(login) = user["login"].as_str() {
                            t.extra.insert("login".into(), login.into());
                        }
                    }
                    Kind::Kilo | Kind::MegaBrain => {
                        t.email = v["email"].as_str().map(str::to_owned).unwrap_or_else(|| format!("{} account", service.name));
                    }
                    Kind::Muse => {
                        // The device token is what lasts; the subscription key is minted from it.
                        t.refresh_token = t.access_token.clone();
                        t.expires_at = 0;
                        mint(http, &mut t).await.map_err(|e| anyhow::anyhow!("{e}"))?;
                    }
                    Kind::CodeBuddy | Kind::CodeBuddyCn => {
                        if t.expires_at == 0 {
                            t.expires_at = now() + 86400;
                        }
                        t.email = named(&claims(&t.access_token)).unwrap_or_else(|| "CodeBuddy account".into());
                    }
                    Kind::Cline | Kind::Claude | Kind::Devin => unreachable!("browser sign-ins"),
                }
            }
            _ => bail!("the answer does not belong to this sign-in"),
        }
        if t.access_token.is_empty() {
            bail!("{} answered without a token", service.name);
        }
        if let Some(expected) = &self.again
            && *expected != t.email
        {
            bail!("a different {} account ({}) signed in than the one being renewed ({expected})", service.name, t.email);
        }
        Ok(t)
    }
}

enum Poll {
    Done(Value),
    Pending,
    SlowDown,
}

/// Only a page on the web, never another kind of link, is opened.
fn page(url: Option<&str>) -> Result<String> {
    let url = url.filter(|u| !u.is_empty()).context("no sign-in page in the answer")?;
    if !url.starts_with("https://") && SERVER.get().is_none() {
        bail!("the sign-in page is not an https address: {url}");
    }
    Ok(url.to_owned())
}

async fn device_code(rb: reqwest::RequestBuilder) -> Result<Step> {
    let v = answer(rb.header("accept", "application/json")).await.context("asking for a sign-in code")?;
    let code = v["device_code"].as_str().context("no device code in the answer")?.to_owned();
    let complete = v["verification_uri_complete"].as_str().filter(|u| !u.is_empty());
    Ok(Step::Device {
        url: page(complete.or(v["verification_uri"].as_str()))?,
        user_code: v["user_code"].as_str().map(str::to_owned),
        code,
        interval: v["interval"].as_u64().unwrap_or(5),
        deadline: Instant::now() + Duration::from_secs(v["expires_in"].as_u64().unwrap_or(900)),
    })
}

/// The JSON of a successful answer; an error with the body otherwise.
async fn answer(rb: reqwest::RequestBuilder) -> Result<Value> {
    let resp = rb.send().await?;
    let status = resp.status();
    let text = resp.text().await?;
    if !status.is_success() {
        bail!("HTTP {status}: {}", text.chars().take(300).collect::<String>());
    }
    serde_json::from_str(&text).with_context(|| format!("not JSON: {}", text.chars().take(200).collect::<String>()))
}

/// Who a Grok token is: the person, or the team it speaks for.
fn grok_identity(t: &mut OAuthToken, id_token: Option<&str>) {
    let access = claims(&t.access_token);
    let id = id_token.map(claims).unwrap_or_default();
    t.email = named(&id).or_else(|| named(&access)).unwrap_or_else(|| "Grok account".into());
    if let Some(sub) = id["sub"].as_str().or(access["sub"].as_str()) {
        t.extra.insert("user_id".into(), sub.into());
    }
    for key in ["principal_type", "principal_id"] {
        if let Some(v) = access[key].as_str().filter(|v| !v.is_empty()) {
            t.extra.insert(key.into(), v.into());
        }
    }
    if let (Some("team" | "organization"), Some(id)) = (t.extra.get("principal_type").map(String::as_str), t.extra.get("principal_id")) {
        t.extra.insert("user_id".into(), id.clone());
    }
}

/// Cline puts the tokens in the code itself, as base64 JSON; older answers
/// need a second request for them.
async fn cline_tokens(http: &reqwest::Client, t: &mut OAuthToken, code: &str, redirect_uri: &str) -> Result<()> {
    let raw = code.trim().trim_end_matches('=');
    let inline = STANDARD_NO_PAD
        .decode(raw)
        .or_else(|_| URL_SAFE_NO_PAD.decode(raw))
        .ok()
        .and_then(|b| {
            let text = String::from_utf8_lossy(&b).into_owned();
            serde_json::from_str::<Value>(&text[..=text.rfind('}')?]).ok()
        })
        .filter(|v| v["accessToken"].is_string());
    let v = match inline {
        Some(v) => v,
        None => {
            let body = json!({ "grant_type": "authorization_code", "code": code, "client_type": "extension", "redirect_uri": redirect_uri });
            let v = answer(http.post(at(&format!("{CLINE_API}/auth/token"))).json(&body)).await.context("exchanging Cline's code")?;
            let data = if v["data"].is_object() { v["data"].clone() } else { v };
            json!({
                "accessToken": data["accessToken"],
                "refreshToken": data["refreshToken"],
                "email": data["userInfo"]["email"].as_str().or(data["email"].as_str()),
                "expiresAt": data["expiresAt"],
            })
        }
    };
    cline_take(t, &v);
    t.email = v["email"].as_str().filter(|e| !e.is_empty()).unwrap_or("Cline account").to_owned();
    Ok(())
}

fn cline_take(t: &mut OAuthToken, v: &Value) {
    if let Some(a) = v["accessToken"].as_str() {
        t.access_token = a.to_owned();
    }
    if let Some(r) = v["refreshToken"].as_str().filter(|r| !r.is_empty()) {
        t.refresh_token = r.to_owned();
    }
    t.expires_at = v["expiresAt"].as_str().and_then(unix_time).unwrap_or_else(|| now() + 3600);
}

/// `2026-12-01T10:00:00.000Z` in Unix seconds; only UTC is accepted.
pub(crate) fn unix_time(s: &str) -> Option<u64> {
    let s = s.trim().strip_suffix('Z')?;
    let (date, time) = s.split_once('T')?;
    let mut d = date.split('-').map(|p| p.parse::<i64>().ok());
    let (y, m, day) = (d.next()??, d.next()??, d.next()??);
    let mut hms = time.split(':');
    let (h, min) = (hms.next()?.parse::<i64>().ok()?, hms.next()?.parse::<i64>().ok()?);
    let sec = hms.next()?.split('.').next()?.parse::<i64>().ok()?;
    // Days from the civil date (Howard Hinnant's algorithm).
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + day - 1;
    let days = era * 146097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719468;
    u64::try_from(days * 86400 + h * 3600 + min * 60 + sec).ok()
}

/// Copilot's own short-lived token, from the GitHub one, and the account's API host.
async fn copilot_key(http: &reqwest::Client, t: &mut OAuthToken) -> Result<(), TokenError> {
    let resp = with(http.get(at(COPILOT_TOKEN)), copilot_token_headers())
        .header("authorization", format!("token {}", t.access_token))
        .header("accept", "application/json")
        .send()
        .await
        .map_err(|e| TokenError::Temporary(e.to_string()))?;
    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    match status.as_u16() {
        200..=299 => {}
        401 => return Err(TokenError::SignInAgain("GitHub signed this account out".into())),
        403 | 404 => return Err(TokenError::SignInAgain("this GitHub account has no Copilot plan".into())),
        _ => return Err(TokenError::Temporary(format!("HTTP {status}: {}", text.chars().take(200).collect::<String>()))),
    }
    let v: Value = serde_json::from_str(&text).map_err(|e| TokenError::Temporary(format!("unexpected Copilot answer: {e}")))?;
    t.api_key = v["token"].as_str().ok_or_else(|| TokenError::Temporary("no Copilot token in the answer".into()))?.to_owned();
    t.api_expires_at = v["expires_at"].as_u64().unwrap_or_else(|| now() + 1500);
    if let Some(api) = v["endpoints"]["api"].as_str() {
        t.base_url = api.trim_end_matches('/').to_owned();
    }
    if let Some(sku) = v["sku"].as_str() {
        t.plan = format!("Copilot · {}", sku.replace('_', " "));
    }
    Ok(())
}

/// Muse Code's subscription key, minted from the device token.
async fn mint(http: &reqwest::Client, t: &mut OAuthToken) -> Result<(), TokenError> {
    let dca = t.refresh_token.clone();
    let resp = with(http.post(at(MUSE_MINT)), muse_auth_headers())
        .bearer_auth(&dca)
        .json(&json!({ "dca_token": dca }))
        .send()
        .await
        .map_err(|e| TokenError::Temporary(e.to_string()))?;
    let status = resp.status();
    if matches!(status.as_u16(), 401 | 403) {
        return Err(TokenError::SignInAgain("Meta no longer accepts this sign-in".into()));
    }
    let text = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(TokenError::Temporary(format!("minting a Muse Code key: HTTP {status}")));
    }
    let v: Value = serde_json::from_str(&text).unwrap_or_default();
    t.api_key = v["api_key"]
        .as_str()
        .or(v["apiKey"].as_str())
        .filter(|k| !k.is_empty())
        .ok_or_else(|| TokenError::Temporary("Meta minted no key".into()))?
        .to_owned();
    if let Some(base) = v["base_url"].as_str().or(v["baseUrl"].as_str()).filter(|b| !b.is_empty()) {
        t.base_url = base.trim_end_matches('/').to_owned();
    }
    if let Some(email) = v["user_email"].as_str().or(v["email"].as_str()) {
        t.email = email.to_owned();
    } else if t.email.is_empty() {
        t.email = "Muse Code account".into();
    }
    if let Some(tier) = v["subs_tier_name"].as_str() {
        t.plan = format!("Muse Code · {tier}");
    }
    Ok(())
}

// ── keeping it signed in ────────────────────────────────────────────────

/// A token endpoint's answer, or why it refused.
async fn grant(rb: reqwest::RequestBuilder) -> Result<Value, TokenError> {
    let resp = rb.header("accept", "application/json").send().await.map_err(|e| TokenError::Temporary(e.to_string()))?;
    let status = resp.status();
    let text = resp.text().await.map_err(|e| TokenError::Temporary(e.to_string()))?;
    let v: Value = serde_json::from_str(&text).unwrap_or_default();
    if status.is_success() {
        return Ok(v);
    }
    let code = v["error"].as_str().or(v["code"].as_str()).unwrap_or_default().to_owned();
    let dead = ["invalid_grant", "invalid_refresh_token", "invalid_request", "invalid_client", "unauthorized_client"];
    if (status.is_client_error() && dead.contains(&code.as_str())) || status.as_u16() == 401 {
        Err(TokenError::SignInAgain(if code.is_empty() { format!("HTTP {status}") } else { code }))
    } else {
        Err(TokenError::Temporary(format!("HTTP {status}: {}", text.chars().take(200).collect::<String>())))
    }
}

/// The token renewed; a rotating refresh token is replaced and must not be used again.
pub async fn refresh(http: &reqwest::Client, t: &OAuthToken) -> Result<OAuthToken, TokenError> {
    let kind = t.kind().ok_or_else(|| TokenError::SignInAgain(format!("`{}` is not a known sign-in", t.service)))?;
    let mut next = t.clone();
    let refresh = t.refresh_token.as_str();
    let form = |client: &'static str| [("grant_type", "refresh_token"), ("refresh_token", refresh), ("client_id", client)];
    match kind {
        Kind::Kimi => {
            let v = grant(with(http.post(at(KIMI_TOKEN)), kimi_identity(&t.extra)).form(&form(KIMI_CLIENT))).await?;
            next.renewed(&v, 900);
        }
        Kind::GrokBuild | Kind::XaiApi => {
            let mut body: Vec<(&str, &str)> = form(GROK_CLIENT).to_vec();
            for key in ["principal_type", "principal_id"] {
                if let Some(v) = t.extra.get(key) {
                    body.push((key, v));
                }
            }
            let v = grant(http.post(at(GROK_TOKEN)).form(&body)).await?;
            next.renewed(&v, 21600);
        }
        Kind::Copilot => {
            // A GitHub token that expires is renewed first; most never do.
            if !t.refresh_token.is_empty() && t.expires_at != 0 && t.expires_at <= now() + REFRESH_AHEAD {
                let v = grant(http.post(at(GITHUB_TOKEN)).form(&form(COPILOT_CLIENT))).await?;
                if v["error"].is_string() {
                    return Err(TokenError::SignInAgain(v["error"].as_str().unwrap_or_default().to_owned()));
                }
                next.renewed(&v, 0);
            }
            copilot_key(http, &mut next).await?;
        }
        Kind::Cline => {
            let body = json!({ "refreshToken": refresh, "grantType": "refresh_token", "clientType": "extension" });
            let v = grant(http.post(at(&format!("{CLINE_API}/auth/refresh"))).json(&body)).await?;
            cline_take(&mut next, if v["data"].is_object() { &v["data"] } else { &v });
        }
        Kind::Claude => {
            let body = json!({ "grant_type": "refresh_token", "refresh_token": refresh, "client_id": CLAUDE_CLIENT });
            let v = grant(http.post(at(CLAUDE_TOKEN)).json(&body)).await?;
            next.renewed(&v, 3600);
        }
        Kind::Muse => mint(http, &mut next).await?,
        Kind::CodeBuddy | Kind::CodeBuddyCn => {
            let url = at(&format!("{}/v2/plugin/auth/token/refresh", codebuddy_host(kind)));
            let mut headers = codebuddy_auth_headers(kind);
            headers.extend([("x-refresh-token", refresh.to_owned()), ("x-auth-refresh-source", "plugin".into())]);
            let v = grant(with(http.post(url), headers).header("content-type", "application/json").body("{}")).await?;
            let data = &v["data"];
            if v["code"].as_i64() != Some(0) || !data["accessToken"].is_string() {
                return Err(TokenError::SignInAgain(v["msg"].as_str().unwrap_or("CodeBuddy refused the renewal").to_owned()));
            }
            next.renewed(&json!({ "access_token": data["accessToken"], "refresh_token": data["refreshToken"], "expires_in": data["expiresIn"] }), 86400);
        }
        // Their token lasts until it is revoked; then only a new sign-in helps.
        Kind::Kilo | Kind::MegaBrain | Kind::Devin => return Err(TokenError::SignInAgain("the sign-in is no longer accepted".into())),
    }
    Ok(next)
}

/// End the session at the vendor. None of these services offers it to
/// their CLI clients, so this only says so.
pub async fn revoke(_http: &reqwest::Client, t: &OAuthToken) -> Result<()> {
    bail!("{} offers no sign-out to clients like this one; revoke the app in the account's settings", t.service)
}

// ── what the account can use ────────────────────────────────────────────

/// The models `t` may use. `base` is the provider's stored API.
pub(crate) async fn models(http: &reqwest::Client, base: &str, t: &OAuthToken, key: &str) -> Result<Vec<ModelInfo>, LlmError> {
    let kind = t.kind().ok_or_else(|| LlmError::Transport(format!("`{}` is not a known sign-in", t.service)))?;
    if matches!(kind, Kind::CodeBuddy | Kind::CodeBuddyCn) {
        return Ok(listed(kind));
    }
    if kind == Kind::Devin {
        return crate::devin::models(key).await;
    }
    let base = t.base(base);
    let url = match kind {
        Kind::Cline => at(&format!("{CLINE_API}/ai/cline/models")),
        Kind::Claude => format!("{base}/models?limit=1000"),
        _ => format!("{base}/models"),
    };
    let fetched = async {
        let resp = request_headers(http.get(url), t, key, None).send().await.map_err(|e| LlmError::Transport(e.to_string()))?;
        let status = resp.status();
        let text = resp.text().await.map_err(|e| LlmError::Transport(e.to_string()))?;
        if !status.is_success() {
            return Err(LlmError::Api { status: status.as_u16(), body: text.chars().take(300).collect() });
        }
        let text = match kind {
            Kind::Copilot => {
                let mut v: Value = serde_json::from_str(&text).map_err(|e| LlmError::Decode(e.to_string()))?;
                if let Some(items) = v["data"].as_array_mut() {
                    items.retain(copilot_offers);
                }
                v.to_string()
            }
            _ => text,
        };
        crate::discover::parse_models(&text)
    };
    match (fetched.await, kind) {
        (Ok(models), _) if !models.is_empty() => Ok(models),
        (Err(_), Kind::Cline) | (Ok(_), Kind::Cline) => Ok(listed(kind)),
        (result, _) => result,
    }
}

/// Whether Copilot lets the account talk to a model of its list. A model
/// the account has to turn on first says `policy.state: "disabled"`, one it
/// may use says `"enabled"`; the rest are offered when the picker shows
/// them. The picker flag alone is no guide: some plans hide every model
/// from it, the ones they may use too.
fn copilot_offers(m: &Value) -> bool {
    let chat = m["capabilities"]["type"].as_str().is_none_or(|t| t == "chat");
    chat && match m["policy"]["state"].as_str() {
        Some("enabled") => true,
        Some("disabled") => false,
        _ => m["model_picker_enabled"].as_bool() != Some(false),
    }
}

/// What these services offer when their list cannot be fetched.
fn listed(kind: Kind) -> Vec<ModelInfo> {
    let ids: &[&str] = match kind {
        Kind::CodeBuddy => &[
            "hy4-preview", "hy3", "gpt-6-sol", "gpt-6-luna", "gpt-5.6-sol", "gpt-5.6-terra", "gpt-5.5", "gemini-3.8-flash",
            "glm-5.3", "glm-5.2", "minimax-m3.1-flash", "kimi-k3", "kimi-k3.1-pro", "grok-4.7", "deepseek-v4.1-flash",
        ],
        Kind::CodeBuddyCn => &[
            "deepseek-v4-pro", "deepseek-v4-flash", "deepseek-v4.1-flash", "minimax-m2.7", "glm-5.3", "glm-5.2", "glm-5.1",
            "kimi-k3-2", "kimi-k2.8-preview", "kimi-k2.7", "hy3", "hy4-preview", "hunyuan-chat",
        ],
        Kind::Cline => &["anthropic/claude-sonnet-5", "anthropic/claude-opus-5", "openai/gpt-5.6-sol", "z-ai/glm-5.2", "x-ai/grok-4.5"],
        _ => &[],
    };
    ids.iter().map(|id| ModelInfo { id: (*id).into(), ..Default::default() }).collect()
}

/// What the plan of `t` has used of its limits, for the services whose
/// clients show it; None for the rest.
pub(crate) async fn usage(http: &reqwest::Client, base: &str, t: &OAuthToken, key: &str) -> Result<Option<Usage>, LlmError> {
    let rb = match t.kind() {
        Some(Kind::Claude) => request_headers(http.get(at(CLAUDE_USAGE)), t, key, None),
        // Asked with the GitHub token, not Copilot's own.
        Some(Kind::Copilot) => with(http.get(at(COPILOT_USER)), copilot_token_headers())
            .header("authorization", format!("token {}", t.access_token))
            .header("accept", "application/json"),
        Some(Kind::Kimi) => request_headers(http.get(format!("{}/usages", t.base(base))), t, key, None),
        _ => return Ok(None),
    };
    let v = usage::fetch(rb).await?;
    Ok(Some(match t.kind() {
        Some(Kind::Claude) => claude_usage(&v),
        Some(Kind::Copilot) => copilot_usage(&v),
        _ => kimi_usage(&v),
    }))
}

/// `{"five_hour": {"utilization": 42.0, "resets_at": …}, "seven_day": …,
/// "seven_day_opus": …, "limits": [{"scope": {"model": …}, "percent": …}]}`;
/// any window may be null.
fn claude_usage(v: &Value) -> Usage {
    let window = |w: &Value, name: &str| Some(Limit::new(name, number(&w["utilization"])?, w["resets_at"].as_str().and_then(time)));
    let mut limits: Vec<Limit> = [
        ("five_hour", "5-hour session"),
        ("seven_day", "Weekly · all models"),
        ("seven_day_opus", "Weekly · Opus"),
        ("seven_day_sonnet", "Weekly · Sonnet"),
    ]
    .iter()
    .filter_map(|(key, name)| window(&v[*key], name))
    .collect();
    for l in v["limits"].as_array().into_iter().flatten() {
        let Some(model) = l["scope"]["model"]["display_name"].as_str() else { continue };
        let name = format!("Weekly · {model}");
        if let Some(used) = number(&l["percent"]).filter(|_| !limits.iter().any(|x| x.name == name)) {
            limits.push(Limit::new(name, used, l["resets_at"].as_str().and_then(time)));
        }
    }
    let extra = &v["extra_usage"];
    if extra["is_enabled"].as_bool() == Some(true)
        && let Some(used) = number(&extra["utilization"])
    {
        limits.push(Limit::new("Extra usage", used, None));
    }
    Usage { plan: None, limits }
}

/// `{"copilot_plan": "pro", "quota_reset_date_utc": …, "quota_snapshots":
/// {"premium_interactions": {"entitlement": 300, "remaining": 120,
/// "percent_remaining": 40.0, "unlimited": false}, "chat": …}}`.
fn copilot_usage(v: &Value) -> Usage {
    let reset = v["quota_reset_date_utc"]
        .as_str()
        .and_then(time)
        .or_else(|| v["quota_reset_date"].as_str().and_then(|d| time(&format!("{d}T00:00:00Z"))));
    let limits = [("premium_interactions", "Premium requests"), ("chat", "Chat"), ("completions", "Completions")]
        .iter()
        .filter_map(|(key, name)| {
            let q = &v["quota_snapshots"][*key];
            if q["unlimited"].as_bool() == Some(true) {
                return None;
            }
            let left = number(&q["percent_remaining"])?;
            let limit = Limit::new(*name, 100.0 - left, q["quota_reset_at"].as_str().and_then(time).or(reset));
            Some(match number(&q["entitlement"]).filter(|of| *of > 0.0) {
                Some(of) => {
                    let remaining = number(&q["remaining"]).or_else(|| number(&q["quota_remaining"])).unwrap_or(of * left / 100.0);
                    limit.note(format!("{} of {} left", usage::amount(remaining.max(0.0)), usage::amount(of)))
                }
                None => limit,
            })
        })
        .collect();
    let plan = v["copilot_plan"].as_str().filter(|p| !p.is_empty()).map(|p| format!("Copilot {}", usage::titlecase(p)));
    Usage { plan, limits }
}

/// Kimi Code answers counts, `{"usage": {"limit", "used", "remaining",
/// "resetTime"}, "limits": [{"window": {"duration": 300, "timeUnit":
/// "TIME_UNIT_MINUTE"}, "detail": {…}}]}`, or for newer memberships shares,
/// `{"data": {"quota": {"usages": {"limit5h": {"usedRatio": 0.17, "resetAt": …}}}}}`.
fn kimi_usage(v: &Value) -> Usage {
    let counted = |d: &Value, name: String| {
        let of = number(&d["limit"]).filter(|of| *of > 0.0)?;
        let used = number(&d["used"]).or_else(|| Some(of - number(&d["remaining"])?))?;
        let limit = Limit::new(name, used * 100.0 / of, d["resetTime"].as_str().and_then(time));
        Some(limit.note(format!("{} of {} used", usage::amount(used), usage::amount(of))))
    };
    let mut limits: Vec<Limit> = v["limits"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|l| {
            let n = number(&l["window"]["duration"]).unwrap_or(0.0) as u64;
            let unit = l["window"]["timeUnit"].as_str().unwrap_or_default();
            let hours = if unit.contains("MINUTE") { n / 60 } else if unit.contains("DAY") { n * 24 } else { n };
            let name = match hours {
                0 => "Rate limit".to_owned(),
                h if h % 24 == 0 && h >= 24 => format!("{}-day", h / 24),
                h => format!("{h}-hour"),
            };
            counted(&l["detail"], name)
        })
        .collect();
    limits.extend(counted(&v["usage"], "Weekly".into()));
    let shares = v.pointer("/data/quota/usages").or_else(|| v.get("usages")).and_then(Value::as_object);
    for (key, w) in shares.into_iter().flatten() {
        let name = match key.replace('_', "").to_lowercase().as_str() {
            "limit5h" => "5-hour",
            "limit7d" => "Weekly",
            "limitmonthtotal" => "Monthly",
            "limitmonthcode" => "Monthly · code",
            _ => continue,
        };
        let Some(ratio) = number(&w["usedRatio"]).or_else(|| number(&w["used_ratio"])) else { continue };
        let reset = w["resetAt"].as_str().or_else(|| w["reset_time"].as_str()).and_then(time);
        limits.push(Limit::new(name, ratio * 100.0, reset));
    }
    Usage { plan: None, limits }
}

// ── text ────────────────────────────────────────────────────────────────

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

fn html(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_service_is_whole() {
        let mut ids: Vec<_> = SERVICES.iter().map(|s| s.id).collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), SERVICES.len());
        for s in SERVICES {
            assert!((s.base.starts_with("https://") || s.kind == Kind::Devin) && !s.base.ends_with('/'), "{}", s.id);
            assert!(!s.first_time.is_empty() && s.risk.is_none_or(|r| !r.is_empty()), "{}", s.id);
            assert_eq!(kind_of(s.id), Some(s.kind));
        }
    }

    #[test]
    fn dates_and_tokens() {
        assert_eq!(unix_time("1970-01-02T00:00:01.500Z"), Some(86401));
        assert_eq!(unix_time("2026-12-01T00:00:00Z"), Some(1_796_083_200));
        assert_eq!(unix_time("2026-12-01T00:00:00+02:00"), None);
        let jwt = format!("x.{}.y", URL_SAFE_NO_PAD.encode(br#"{"sub":"u1","email":"me@example.com"}"#));
        assert_eq!(named(&claims(&jwt)).as_deref(), Some("me@example.com"));
        assert_eq!(named(&claims("not a jwt")), None);
        assert_eq!(ascii("héllo\n"), "hllo");
    }

    #[test]
    fn usage_reads_each_vendors_answer() {
        let claude = claude_usage(&json!({
            "five_hour": { "utilization": 33.0, "resets_at": "2026-12-01T05:00:00+00:00" },
            "seven_day": { "utilization": 80.5, "resets_at": "2026-12-07T00:00:00Z" },
            "seven_day_opus": null,
            "limits": [{ "kind": "weekly_scoped", "scope": { "model": { "display_name": "Fable" } }, "percent": 12.5 }],
            "extra_usage": { "is_enabled": false },
        }));
        let read: Vec<_> = claude.limits.iter().map(|l| (l.name.as_str(), l.used, l.resets_at)).collect();
        assert_eq!(read, [
            ("5-hour session", 33.0, Some(1_796_101_200)),
            ("Weekly · all models", 80.5, Some(1_796_601_600)),
            ("Weekly · Fable", 12.5, None),
        ]);

        let copilot = copilot_usage(&json!({
            "copilot_plan": "individual_pro",
            "quota_reset_date": "2026-12-01",
            "quota_snapshots": {
                "chat": { "unlimited": true, "percent_remaining": 100.0 },
                "premium_interactions": { "entitlement": 300, "remaining": 120, "percent_remaining": 40.0, "unlimited": false },
            },
        }));
        assert_eq!(copilot.plan.as_deref(), Some("Copilot Individual Pro"));
        assert_eq!(copilot.limits.len(), 1, "an unlimited quota is no limit");
        let premium = &copilot.limits[0];
        assert_eq!((premium.used, premium.resets_at, premium.note.as_deref()), (60.0, Some(1_796_083_200), Some("120 of 300 left")));

        let counts = kimi_usage(&json!({
            "usage": { "limit": "2048", "used": "214", "remaining": "1834", "resetTime": "2026-12-01T00:00:00.716839300Z" },
            "limits": [{ "window": { "duration": 300, "timeUnit": "TIME_UNIT_MINUTE" }, "detail": { "limit": "200", "remaining": "61" } }],
        }));
        let read: Vec<_> = counts.limits.iter().map(|l| (l.name.as_str(), l.used.round(), l.note.as_deref())).collect();
        assert_eq!(read, [("5-hour", 70.0, Some("139 of 200 used")), ("Weekly", 10.0, Some("214 of 2,048 used"))]);
        let shares = kimi_usage(&json!({ "code": 0, "data": { "quota": { "usages": {
            "limit5h": { "resetAt": "2026-12-01T00:00:00Z", "usedRatio": 0.25 },
            "limit7d": { "resetAt": "2026-12-07T00:00:00Z", "usedRatio": 0 },
        } } } }));
        let read: Vec<_> = shares.limits.iter().map(|l| (l.name.as_str(), l.used)).collect();
        assert_eq!(read, [("5-hour", 25.0), ("Weekly", 0.0)]);
    }

    #[test]
    fn the_bearer_is_what_each_api_takes() {
        let mut t = OAuthToken::new(service("cline").unwrap());
        t.access_token = "abc".into();
        assert_eq!(t.bearer(), "workos:abc");
        t.service = "copilot".into();
        assert!(t.expires_soon(), "without its Copilot token it is renewed first");
        t.api_key = "tid=1".into();
        t.api_expires_at = now() + 60;
        assert_eq!(t.bearer(), "tid=1");
        assert!(t.expires_soon());
        t.api_expires_at = now() + 3600;
        assert!(!t.expires_soon());
        t.service = "kilo".into();
        assert_eq!(t.bearer(), "abc");
        assert!(!t.expires_soon(), "Kilo's tokens do not expire");
    }
}
