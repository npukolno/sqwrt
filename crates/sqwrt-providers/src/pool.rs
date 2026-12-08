//! A provider backed by a pool of accounts with failover.
//!
//! Failover only happens before the first byte of a response: once a stream
//! has started, switching accounts would duplicate output. A one-account
//! provider is just a pool of one.
//!
//! Every kind of account rotates: API keys past rate limits, and signed-in
//! accounts past their plan's limits, which is what makes
//! several accounts worth adding. Outages and dead sign-ins move on too.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use async_stream::try_stream;
use futures::StreamExt;
use futures::stream::BoxStream;
use reqwest::StatusCode;
use reqwest::header::RETRY_AFTER;
use sqwrt_llm::{ContentBlock, LlmError, Provider, ReasoningFormat, Request, StreamEvent};

use crate::signin::TokenError;
use crate::{chatgpt, devin, google, kiro, oauth};
use crate::{
    Credentials, ModelInfo, Usage, Protocol, ProviderConfig, Secret, Store, Strategy, anthropic, authorize, list_models, openai,
    responses,
};

const RATE_LIMIT_COOLDOWN: Duration = Duration::from_secs(60);
const SERVER_ERROR_COOLDOWN: Duration = Duration::from_secs(10);
const TRANSPORT_COOLDOWN: Duration = Duration::from_secs(5);

#[derive(Clone)]
pub struct Pool {
    inner: Arc<Inner>,
}

struct Inner {
    id: String,
    protocol: Protocol,
    base_url: String,
    strategy: Strategy,
    client: reqwest::Client,
    accounts: Vec<Account>,
    cursor: AtomicUsize,
    /// Where renewed sign-ins are saved.
    store: Option<Store>,
}

struct Account {
    label: String,
    secret: Mutex<Secret>,
    /// One renewal at a time; a rotating refresh token must not be used twice.
    renewing: tokio::sync::Mutex<()>,
    health: Mutex<Health>,
}

#[derive(Default)]
enum Health {
    #[default]
    Ok,
    CoolingUntil(Instant, Cooling),
    /// Bad key, no credit, signed out: no point retrying this session.
    Disabled(String),
}

/// Why an account rests, which decides whether it is tried before its
/// time is up and what the pool says when every account rests.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Cooling {
    /// Rate-limited: waited out, since asking again only extends it.
    Limited,
    /// Not reached, or the server failed: the other accounts go first, but
    /// when none is ready it is tried again rather than said to be limited.
    Failed,
}

/// What to do after a failed attempt.
enum Next {
    /// Try the next account.
    Rotate(LlmError),
    /// Give up: the next account would fare the same, or must not be used.
    Stop(LlmError),
}

impl Pool {
    pub fn new(client: reqwest::Client, config: &ProviderConfig, creds: &Credentials) -> Result<Self> {
        let accounts: Vec<Account> = config
            .accounts
            .iter()
            .filter_map(|label| {
                let secret = creds.get(&config.id, label)?.clone();
                Some(Account {
                    label: label.clone(),
                    secret: Mutex::new(secret),
                    renewing: tokio::sync::Mutex::new(()),
                    health: Mutex::default(),
                })
            })
            .collect();
        if accounts.is_empty() {
            bail!("provider `{}` has no accounts with credentials — add one in /providers", config.id);
        }
        Ok(Self {
            inner: Arc::new(Inner {
                id: config.id.clone(),
                protocol: config.protocol,
                base_url: config.base_url.clone(),
                strategy: config.strategy,
                client,
                accounts,
                cursor: AtomicUsize::new(0),
                store: None,
            }),
        })
    }

    /// Save renewed sign-ins to `store`.
    pub fn saving_to(mut self, store: Store) -> Self {
        Arc::get_mut(&mut self.inner).expect("configured before use").store = Some(store);
        self
    }

    /// The model list, through the first account that answers.
    pub async fn models(&self) -> Result<Vec<ModelInfo>, LlmError> {
        let inner = &self.inner;
        let mut last = None;
        for account in &inner.accounts {
            let key = match inner.credential(account).await {
                Ok(k) => k,
                Err(e) => {
                    last = Some(e);
                    continue;
                }
            };
            let secret = account.secret.lock().unwrap().clone();
            let listed = match secret {
                // A Kiro account's list is its own: which models its plan
                // allows, from the region its profile lives in.
                Secret::Kiro(mut token) => {
                    token.access_token = key;
                    kiro::models(&inner.client, &token).await
                }
                // These say themselves where their list is and how to ask.
                Secret::OAuth(token) => oauth::models(&inner.client, &inner.base_url, &token, &key).await,
                Secret::Google(t) => list_models(&inner.client, inner.protocol, &inner.base_url, &key, &t.project).await,
                _ => list_models(&inner.client, inner.protocol, &inner.base_url, &key, "").await,
            };
            match listed {
                Ok(m) => return Ok(m),
                Err(e) => last = Some(e),
            }
        }
        Err(last.unwrap_or_else(|| LlmError::Transport(format!("`{}` has no accounts", inner.id))))
    }
}

impl Pool {
    /// What each account's plan has used of its limits, by label, every
    /// account asked at once. None for an account whose vendor tells apps
    /// nothing: API keys, ChatGPT plans and most subscriptions.
    pub async fn usage(&self) -> Vec<(String, Result<Option<Usage>, LlmError>)> {
        let inner = &self.inner;
        let asked = inner.accounts.iter().map(|account| async move { (account.label.clone(), inner.usage(account).await) });
        futures::future::join_all(asked).await
    }
}

impl Inner {
    async fn usage(&self, account: &Account) -> Result<Option<Usage>, LlmError> {
        if matches!(*account.secret.lock().unwrap(), Secret::ApiKey { .. } | Secret::ChatGpt(_)) {
            return Ok(None);
        }
        let key = self.credential(account).await?;
        // Read after the renewal, which may have replaced it.
        let secret = account.secret.lock().unwrap().clone();
        match secret {
            Secret::OAuth(t) => oauth::usage(&self.client, &self.base_url, &t, &key).await,
            Secret::Google(t) => google::usage(&self.client, &self.base_url, &key, &t.project).await.map(Some),
            Secret::Kiro(mut t) => {
                t.access_token = key;
                kiro::usage(&self.client, &t).await.map(Some)
            }
            Secret::ApiKey { .. } | Secret::ChatGpt(_) => Ok(None),
        }
    }

    fn order(&self) -> impl Iterator<Item = usize> + use<> {
        let n = self.accounts.len();
        let start = match self.strategy {
            Strategy::FillFirst => 0,
            Strategy::RoundRobin => self.cursor.fetch_add(1, Ordering::Relaxed) % n,
        };
        (0..n).map(move |i| (start + i) % n)
    }

    /// The bearer or key for `account`, renewing a sign-in that is about to expire.
    async fn credential(&self, account: &Account) -> Result<String, LlmError> {
        let secret = account.secret.lock().unwrap().clone();
        if secret.needs_renewal() { self.renew(account, false).await } else { Ok(secret.bearer()) }
    }

    /// Renew a sign-in; `force` when the server already refused the token.
    async fn renew(&self, account: &Account, force: bool) -> Result<String, LlmError> {
        let _one_at_a_time = account.renewing.lock().await;
        let current = account.secret.lock().unwrap().clone();
        // Someone renewed it while we waited.
        if !force && !current.needs_renewal() {
            return Ok(current.bearer());
        }
        let next = match current {
            Secret::ApiKey { key } => return Ok(key),
            // A live token only needs its project looked up, not a renewal.
            Secret::Google(t) if !force && !t.expires_soon() => Secret::Google(t),
            current => self.refreshed(account, current).await?,
        };
        // The project is per account and found on the first sign-in; a
        // missing one means the account was never onboarded. The plan's name
        // comes from the same lookup, and accounts signed in before it was
        // shown have none yet.
        let next = match next {
            Secret::Google(mut t) if t.project.is_empty() || t.tier.is_empty() => {
                let plan = google::project_at(&self.client, &self.base_url, &t)
                    .await
                    .map_err(|e| LlmError::Transport(format!("finding a project for {}: {e:#}", t.email)))?;
                t.project = plan.project;
                t.tier = plan.tier;
                self.save(&account.label, Secret::Google(t.clone()));
                Secret::Google(t)
            }
            next => next,
        };
        let bearer = next.bearer();
        *account.secret.lock().unwrap() = next;
        Ok(bearer)
    }

    /// `current` renewed by its vendor, and saved; or as another sqwrt
    /// process renewed it.
    async fn refreshed(&self, account: &Account, current: Secret) -> Result<Secret, LlmError> {
        log::debug!("`{}`: renewing the sign-in of {}", self.id, account.label);
        let renewed = self.renewed(account, current).await;
        match &renewed {
            Ok(_) => log::debug!("`{}`: {} renewed", self.id, account.label),
            Err(e) => log::warn!("`{}`: renewing {} failed: {e}", self.id, account.label),
        }
        renewed
    }

    async fn renewed(&self, account: &Account, mut current: Secret) -> Result<Secret, LlmError> {
        // Another sqwrt process may have renewed it already; a rotating
        // refresh token of ours is then spent.
        if let Some(saved) = self.saved(account, &current).filter(|s| !s.needs_renewal()) {
            return Ok(saved);
        }
        let mut reread = false;
        loop {
            let renewed = match &current {
                Secret::ChatGpt(t) => chatgpt::refresh(&self.client, t).await.map(Secret::ChatGpt),
                Secret::Google(t) => google::refresh(&self.client, t).await.map(Secret::Google),
                Secret::Kiro(t) => kiro::refresh(&self.client, t).await.map(Secret::Kiro),
                Secret::OAuth(t) => oauth::refresh(&self.client, t).await.map(Secret::OAuth),
                Secret::ApiKey { .. } => return Ok(current),
            };
            let why = match renewed {
                Ok(next) => {
                    self.save(&account.label, next.clone());
                    return Ok(next);
                }
                Err(TokenError::Temporary(why)) => {
                    return Err(LlmError::Transport(format!("renewing {}: {why}", current.email())));
                }
                Err(TokenError::SignInAgain(why)) => why,
            };
            // Two processes that renew at the same moment spend the same
            // refresh token: the one that lost is refused, but the winner
            // saved what it got, and that is as good as its own.
            if !reread && let Some(saved) = self.saved(account, &current) {
                reread = true;
                if !saved.needs_renewal() {
                    return Ok(saved);
                }
                current = saved;
                continue;
            }
            let why = format!("{} {}", current.email(), TokenError::SignInAgain(why));
            *account.health.lock().unwrap() = Health::Disabled(why.clone());
            return Err(LlmError::Api { status: 401, body: why });
        }
    }

    /// What is saved for `account`, when another sqwrt process renewed it
    /// after `current` was read: its refresh token, or the key minted from
    /// it, is another.
    fn saved(&self, account: &Account, current: &Secret) -> Option<Secret> {
        let creds = self.store.as_ref()?.load_credentials().ok()?;
        let saved = creds.get(&self.id, &account.label)?;
        let same_kind = std::mem::discriminant(saved) == std::mem::discriminant(current);
        (same_kind && saved.spent() != current.spent()).then(|| saved.clone())
    }

    fn save(&self, label: &str, secret: Secret) {
        if let Some(store) = &self.store {
            // Losing this write means signing in again later, not now.
            let _ = store.update_credentials(|c| c.set(&self.id, label, secret.clone()));
        }
    }

    fn request(&self, account: &Account, key: &str, req: &Request) -> reqwest::RequestBuilder {
        let req = &issued_to(req, &format!("{}/{}", self.id, account.label));
        let secret = account.secret.lock().unwrap().clone();
        let plan = matches!(secret, Secret::ChatGpt(_));
        // A Kiro account answers in the region its own profile lives in,
        // not at one base URL for the whole provider.
        let base = match &secret {
            Secret::Kiro(t) => t.runtime(),
            Secret::OAuth(t) if !t.base_url.is_empty() => t.base_url.clone(),
            _ => self.base_url.clone(),
        };
        let (path, body) = match self.protocol {
            Protocol::Google => {
                let project = match &secret {
                    Secret::Google(t) => t.project.clone(),
                    _ => String::new(),
                };
                ("v1internal:streamGenerateContent?alt=sse".to_owned(), google::body(req, &project))
            }
            Protocol::Gemini => (google::api_path(&req.model), google::api_body(req)),
            Protocol::Acp => unreachable!("a Devin account answers through the Devin CLI"),
            Protocol::Kiro => {
                let profile = match &secret {
                    Secret::Kiro(t) => t.profile_arn.clone(),
                    _ => String::new(),
                };
                ("generateAssistantResponse".to_owned(), kiro::body(req, &profile))
            }
            _ if plan => ("responses".to_owned(), responses::body(req, true)),
            Protocol::OpenAi => ("chat/completions".to_owned(), openai::body(req)),
            Protocol::Anthropic => ("messages".to_owned(), anthropic::body(req)),
            Protocol::Responses => ("responses".to_owned(), responses::body(req, false)),
        };
        let (path, body) = match &secret {
            Secret::OAuth(t) => {
                let mut body = body;
                (oauth::prepare(t, &path, &mut body).to_owned(), body)
            }
            _ => (path, body),
        };
        let rb = self.client.post(format!("{base}/{path}")).json(&body);
        let rb = match &secret {
            Secret::OAuth(t) => return oauth::request_headers(rb, t, key, Some(req)),
            Secret::Kiro(t) => kiro::chat_headers(rb, t),
            _ if self.protocol == Protocol::Google => google::fingerprint(rb),
            _ => rb,
        };
        authorize(rb, if plan { Protocol::Responses } else { self.protocol }, key)
    }

    /// Send through the first usable account, rotating past what can be rotated past.
    async fn send(&self, req: &Request) -> Result<(reqwest::Response, String), LlmError> {
        let mut last_err = None;
        let mut soonest: Option<Instant> = None;
        let mut disabled = Vec::new();
        let (mut ready, mut failed) = (Vec::new(), Vec::new());

        for i in self.order() {
            let account = &self.accounts[i];
            let mut health = account.health.lock().unwrap();
            match &*health {
                Health::Disabled(why) => disabled.push(format!("{} ({why})", account.label)),
                Health::CoolingUntil(t, Cooling::Limited) if *t > Instant::now() => {
                    soonest = Some(soonest.map_or(*t, |s| s.min(*t)));
                }
                Health::CoolingUntil(t, Cooling::Failed) if *t > Instant::now() => failed.push(i),
                Health::CoolingUntil(..) => {
                    *health = Health::Ok;
                    ready.push(i);
                }
                Health::Ok => ready.push(i),
            }
        }
        // An account that just failed is no rate-limited one: with nothing
        // else to try it is asked again, and says what is wrong itself.
        if ready.is_empty() {
            if !failed.is_empty() {
                log::debug!("`{}`: no account is ready; asking those that failed just now again", self.id);
            }
            ready = failed;
        }
        for (n, i) in ready.into_iter().enumerate() {
            let account = &self.accounts[i];
            if n > 0 {
                log::debug!("`{}`: failing over to account {}", self.id, account.label);
            }
            match self.attempt(account, req).await {
                Ok(resp) => {
                    *account.health.lock().unwrap() = Health::Ok;
                    return Ok((resp, account.label.clone()));
                }
                Err(Next::Stop(e)) => return Err(e),
                Err(Next::Rotate(e)) => last_err = Some(e),
            }
        }

        Err(last_err.unwrap_or_else(|| {
            let wait = soonest.map(|t| t.saturating_duration_since(Instant::now()).as_secs());
            LlmError::Transport(match wait {
                Some(secs) => format!("all accounts in `{}` are rate-limited; next one frees up in {secs}s", self.id),
                None => format!("all accounts in `{}` are disabled: {}", self.id, disabled.join(", ")),
            })
        }))
    }

    async fn attempt(&self, account: &Account, req: &Request) -> Result<reqwest::Response, Next> {
        // A signed-in account gets one forced renewal before its token counts as dead.
        let signed_in =
            matches!(*account.secret.lock().unwrap(), Secret::ChatGpt(_) | Secret::Google(_) | Secret::Kiro(_) | Secret::OAuth(_));
        let mut key = self.credential(account).await.map_err(Next::Rotate)?;
        let mut renewed = false;
        let about = format!(" · model {} · {} · account {}/{}", req.model, self.protocol, self.id, account.label);
        loop {
            let resp = match crate::send(self.request(account, &key, req), &about).await {
                Ok(resp) => resp,
                Err(e) => {
                    log::debug!("`{}`: account {} not reached; it rests {}s", self.id, account.label, TRANSPORT_COOLDOWN.as_secs());
                    account.cool_for(TRANSPORT_COOLDOWN, Cooling::Failed);
                    return Err(Next::Rotate(LlmError::Transport(format!("[{}] {e}", account.label))));
                }
            };
            let status = resp.status();
            if status.is_success() {
                return Ok(resp);
            }
            let retry_after = resp
                .headers()
                .get(RETRY_AFTER)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.parse::<u64>().ok())
                .map(Duration::from_secs);
            let body = crate::text(resp).await.unwrap_or_default();
            log::debug!("`{}`: account {} refused with {status}: {}", self.id, account.label, body.chars().take(1000).collect::<String>());

            // A refused sign-in gets one renewal before it counts as dead.
            if signed_in && status == StatusCode::UNAUTHORIZED && !renewed {
                log::debug!("`{}`: renewing the sign-in of {} once before giving up on it", self.id, account.label);
                renewed = true;
                key = self.renew(account, true).await.map_err(Next::Rotate)?;
                continue;
            }
            let text = match crate::explain(&body, signed_in) {
                Some(explained) => format!("[{}] {explained}", account.label),
                None => format!("[{}] {body}", account.label),
            };
            let err = LlmError::Api { status: status.as_u16(), body: text.clone() };
            return Err(match status {
                // A plan's limit is what the next account is for.
                StatusCode::TOO_MANY_REQUESTS => {
                    log::debug!("`{}`: account {} is rate-limited; it rests {}s", self.id, account.label, retry_after.unwrap_or(RATE_LIMIT_COOLDOWN).as_secs());
                    account.cool_for(retry_after.unwrap_or(RATE_LIMIT_COOLDOWN), Cooling::Limited);
                    Next::Rotate(err)
                }
                StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN | StatusCode::PAYMENT_REQUIRED => {
                    log::debug!("`{}`: account {} is off for this session ({status})", self.id, account.label);
                    *account.health.lock().unwrap() = Health::Disabled(if signed_in { text } else { format!("HTTP {status}") });
                    Next::Rotate(err)
                }
                s if s.is_server_error() || s.as_u16() == 529 => {
                    log::debug!("`{}`: account {} failed with {s}; it rests {}s", self.id, account.label, retry_after.unwrap_or(SERVER_ERROR_COOLDOWN).as_secs());
                    account.cool_for(retry_after.unwrap_or(SERVER_ERROR_COOLDOWN), Cooling::Failed);
                    Next::Rotate(err)
                }
                // 4xx other than the above means the request itself is bad;
                // another account will reject it the same way.
                _ => Next::Stop(err),
            });
        }
    }
}

impl Inner {
    /// A Devin account answers through the Devin CLI, not over HTTP: the
    /// first account that is not signed out takes the request.
    fn acp(self: Arc<Self>, request: Request) -> BoxStream<'static, Result<StreamEvent, LlmError>> {
        Box::pin(try_stream! {
            let mut chosen = None;
            let mut last = None;
            for i in self.order() {
                let account = &self.accounts[i];
                if let Health::Disabled(why) = &*account.health.lock().unwrap() {
                    last = Some(LlmError::Api { status: 401, body: format!("[{}] {why}", account.label) });
                    continue;
                }
                match self.credential(account).await {
                    Ok(key) => {
                        chosen = Some((i, key));
                        break;
                    }
                    Err(e) => last = Some(e),
                }
            }
            let Some((i, key)) = chosen else {
                Err(last.unwrap_or_else(|| LlmError::Transport(format!("`{}` has no accounts", self.id))))?;
                unreachable!("an error was returned");
            };
            let account = &self.accounts[i];
            yield StreamEvent::Account(account.label.clone());
            log::debug!("`{}`: asking the Devin CLI as {} · model {}", self.id, account.label, request.model);
            let mut events = devin::stream(key, request);
            while let Some(ev) = events.next().await {
                if let Err(e) = &ev {
                    log::warn!("`{}`: the Devin CLI's answer broke off: {e}", self.id);
                }
                match ev {
                    Ok(ev) => yield ev,
                    Err(LlmError::Api { status: 401, body }) => {
                        *account.health.lock().unwrap() = Health::Disabled(body.clone());
                        Err(LlmError::Api { status: 401, body: format!("[{}] {body}", account.label) })?;
                    }
                    Err(e) => Err(e)?,
                }
            }
        })
    }
}

impl Secret {
    /// Whether it has to be renewed before it is used: it is about to
    /// expire, or it is a Google account whose project is not known yet.
    fn needs_renewal(&self) -> bool {
        match self {
            Secret::ApiKey { .. } => false,
            Secret::ChatGpt(t) => t.expires_soon(),
            Secret::Google(t) => t.expires_soon() || t.project.is_empty() || t.tier.is_empty(),
            Secret::Kiro(t) => t.expires_soon(),
            Secret::OAuth(t) => t.expires_soon(),
        }
    }

    /// What requests carry.
    fn bearer(&self) -> String {
        match self {
            Secret::ApiKey { key } => key.clone(),
            Secret::ChatGpt(t) => t.access_token.clone(),
            Secret::Google(t) => t.access_token.clone(),
            Secret::Kiro(t) => t.access_token.clone(),
            Secret::OAuth(t) => t.bearer(),
        }
    }

    /// What a renewal uses up: the refresh token, which rotates, and the
    /// key some services mint from it.
    fn spent(&self) -> (&str, &str) {
        match self {
            Secret::ApiKey { key } => (key, ""),
            Secret::ChatGpt(t) => (&t.refresh_token, ""),
            Secret::Google(t) => (&t.refresh_token, ""),
            Secret::Kiro(t) => (&t.refresh_token, ""),
            Secret::OAuth(t) => (&t.refresh_token, &t.api_key),
        }
    }

    fn email(&self) -> &str {
        match self {
            Secret::ApiKey { .. } => "",
            Secret::ChatGpt(t) => &t.email,
            Secret::Google(t) => &t.email,
            Secret::Kiro(t) => &t.email,
            Secret::OAuth(t) => &t.email,
        }
    }
}

impl Account {
    fn cool_for(&self, d: Duration, why: Cooling) {
        *self.health.lock().unwrap() = Health::CoolingUntil(Instant::now() + d, why);
    }
}

/// What the response's headers say is left of the rate limit, in OpenAI's
/// naming (`x-ratelimit-remaining-requests`), which the servers that copy
/// its API copy too, or Anthropic's (`anthropic-ratelimit-requests-remaining`).
fn limits(headers: &reqwest::header::HeaderMap) -> Option<sqwrt_llm::Limits> {
    let number = |name: &str| headers.get(name)?.to_str().ok()?.trim().parse::<u64>().ok();
    let quota = |what: &str| {
        let openai = number(&format!("x-ratelimit-remaining-{what}")).zip(number(&format!("x-ratelimit-limit-{what}")));
        let anthropic = || {
            number(&format!("anthropic-ratelimit-{what}-remaining")).zip(number(&format!("anthropic-ratelimit-{what}-limit")))
        };
        openai.or_else(anthropic).map(|(left, of)| sqwrt_llm::Quota { left, of })
    };
    let limits = sqwrt_llm::Limits { requests: quota("requests"), tokens: quota("tokens") };
    (limits != sqwrt_llm::Limits::default()).then_some(limits)
}

impl Provider for Pool {
    fn name(&self) -> &str {
        &self.inner.id
    }

    fn searches(&self, model: &str) -> bool {
        match self.inner.protocol {
            Protocol::Anthropic | Protocol::Responses => true,
            // Google Search is Gemini's; Antigravity serves other models too.
            Protocol::Google | Protocol::Gemini => model.starts_with("gemini-"),
            Protocol::OpenAi | Protocol::Kiro | Protocol::Acp => false,
        }
    }

    fn stream(&self, request: Request) -> BoxStream<'static, Result<StreamEvent, LlmError>> {
        let inner = self.inner.clone();
        if inner.protocol == Protocol::Acp {
            return inner.acp(request);
        }
        Box::pin(try_stream! {
            let (resp, account) = inner.send(&request).await?;
            let issuer = format!("{}/{account}", inner.id);
            yield StreamEvent::Account(account);
            if let Some(limits) = limits(resp.headers()) {
                yield StreamEvent::Limits(limits);
            }
            let mut events = match inner.protocol {
                Protocol::OpenAi => openai::parse(resp, request.model.clone()),
                Protocol::Anthropic => anthropic::parse(resp, request.model.clone()),
                Protocol::Responses => responses::parse(resp, request.model.clone()),
                Protocol::Google | Protocol::Gemini => google::parse(resp),
                Protocol::Kiro => kiro::parse(resp, request.model.clone()),
                Protocol::Acp => unreachable!("answered above"),
            };
            while let Some(ev) = events.next().await {
                let ev = ev.inspect_err(|e| log::warn!("`{}`: the answer from {issuer} broke off: {e}", inner.id))?;
                match ev {
                    StreamEvent::Reasoning(mut r) => {
                        r.issuer = Some(issuer.clone());
                        yield StreamEvent::Reasoning(r);
                    }
                    ev => yield ev,
                }
            }
        })
    }
}

/// `req` without the encrypted or signed reasoning another account or
/// provider issued: it would not verify here, and the API refuses the whole
/// request over it. Plain reasoning text stays; anyone can read it.
fn issued_to<'a>(req: &'a Request, issuer: &str) -> std::borrow::Cow<'a, Request> {
    let foreign = |b: &ContentBlock| {
        matches!(b, ContentBlock::Reasoning(r)
            if r.format != ReasoningFormat::ChatCompletions && r.issuer.as_deref().is_some_and(|i| i != issuer))
    };
    if !req.messages.iter().any(|m| m.content.iter().any(foreign)) {
        return std::borrow::Cow::Borrowed(req);
    }
    let mut req = req.clone();
    for m in Arc::make_mut(&mut req.messages) {
        m.content.retain(|b| !foreign(b));
    }
    std::borrow::Cow::Owned(req)
}

#[cfg(test)]
mod tests {
    use reqwest::header::{HeaderMap, HeaderValue};
    use sqwrt_llm::{Limits, Quota};

    use super::limits;

    fn headers(pairs: &[(&'static str, &'static str)]) -> HeaderMap {
        pairs.iter().map(|(k, v)| (reqwest::header::HeaderName::from_static(k), HeaderValue::from_static(v))).collect()
    }

    #[test]
    fn rate_limits_are_read_in_both_namings() {
        let openai = headers(&[
            ("x-ratelimit-limit-requests", "500"),
            ("x-ratelimit-remaining-requests", "499"),
            ("x-ratelimit-limit-tokens", "200000"),
            ("x-ratelimit-remaining-tokens", "50000"),
        ]);
        let read = limits(&openai).unwrap();
        assert_eq!(read.requests, Some(Quota { left: 499, of: 500 }));
        assert_eq!(read.percent_left(), Some(25), "tokens run out first");

        let anthropic = headers(&[("anthropic-ratelimit-requests-limit", "50"), ("anthropic-ratelimit-requests-remaining", "10")]);
        assert_eq!(limits(&anthropic), Some(Limits { requests: Some(Quota { left: 10, of: 50 }), tokens: None }));
        assert_eq!(limits(&headers(&[("content-type", "text/event-stream")])), None, "most servers say nothing");
    }
}
