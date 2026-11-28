//! A provider backed by a pool of accounts with failover.
//!
//! Failover only happens before the first byte of a response: once a stream
//! has started, switching accounts would duplicate output. A one-account
//! provider is just a pool of one.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use async_stream::try_stream;
use futures::StreamExt;
use futures::stream::BoxStream;
use sqwrt_llm::{LlmError, Provider, Request, StreamEvent};
use reqwest::StatusCode;
use reqwest::header::RETRY_AFTER;

use crate::{Credentials, Protocol, ProviderConfig, Secret, Strategy, anthropic, authorize, openai};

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
}

struct Account {
    label: String,
    secret: Secret,
    health: Mutex<Health>,
}

#[derive(Default)]
enum Health {
    #[default]
    Ok,
    CoolingUntil(Instant),
    /// Bad key, no credit: no point retrying this session.
    Disabled(String),
}

impl Pool {
    pub fn new(client: reqwest::Client, config: &ProviderConfig, creds: &Credentials) -> Result<Self> {
        let accounts: Vec<Account> = config
            .accounts
            .iter()
            .filter_map(|label| {
                let secret = creds.get(&config.id, label)?.clone();
                Some(Account { label: label.clone(), secret, health: Mutex::default() })
            })
            .collect();
        if accounts.is_empty() {
            bail!(
                "provider `{}` has no accounts with credentials — run `sqwrt provider account add {}`",
                config.id,
                config.id
            );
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
            }),
        })
    }
}

impl Inner {
    fn order(&self) -> impl Iterator<Item = usize> + use<> {
        let n = self.accounts.len();
        let start = match self.strategy {
            Strategy::FillFirst => 0,
            Strategy::RoundRobin => self.cursor.fetch_add(1, Ordering::Relaxed) % n,
        };
        (0..n).map(move |i| (start + i) % n)
    }

    fn request(&self, account: &Account, req: &Request) -> reqwest::RequestBuilder {
        let Secret::ApiKey { key } = &account.secret;
        let (path, body) = match self.protocol {
            Protocol::OpenAi => ("chat/completions", openai::body(req)),
            Protocol::Anthropic => ("messages", anthropic::body(req)),
        };
        let rb = self.client.post(format!("{}/{path}", self.base_url)).json(&body);
        authorize(rb, self.protocol, key)
    }

    /// Send through the first usable account, rotating past rate limits and dead keys.
    async fn send(&self, req: &Request) -> Result<reqwest::Response, LlmError> {
        let mut last_err = None;
        let mut soonest: Option<Instant> = None;
        let mut disabled = Vec::new();

        for i in self.order() {
            let account = &self.accounts[i];
            {
                let mut health = account.health.lock().unwrap();
                match &*health {
                    Health::Disabled(why) => {
                        disabled.push(format!("{} ({why})", account.label));
                        continue;
                    }
                    Health::CoolingUntil(t) if *t > Instant::now() => {
                        soonest = Some(soonest.map_or(*t, |s| s.min(*t)));
                        continue;
                    }
                    Health::CoolingUntil(_) => *health = Health::Ok,
                    Health::Ok => {}
                }
            }

            let resp = match self.request(account, req).send().await {
                Ok(resp) => resp,
                Err(e) => {
                    account.cool_for(TRANSPORT_COOLDOWN);
                    last_err = Some(LlmError::Transport(format!("[{}] {e}", account.label)));
                    continue;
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
            let body = resp.text().await.unwrap_or_default();
            let err = LlmError::Api { status: status.as_u16(), body: format!("[{}] {body}", account.label) };

            match status {
                StatusCode::TOO_MANY_REQUESTS => account.cool_for(retry_after.unwrap_or(RATE_LIMIT_COOLDOWN)),
                StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN | StatusCode::PAYMENT_REQUIRED => {
                    *account.health.lock().unwrap() = Health::Disabled(format!("HTTP {status}"));
                }
                s if s.is_server_error() || s.as_u16() == 529 => {
                    account.cool_for(retry_after.unwrap_or(SERVER_ERROR_COOLDOWN))
                }
                // 4xx other than the above means the request itself is bad;
                // another account will reject it the same way.
                _ => return Err(err),
            }
            last_err = Some(err);
        }

        Err(last_err.unwrap_or_else(|| {
            let wait = soonest.map(|t| t.saturating_duration_since(Instant::now()).as_secs());
            LlmError::Transport(match wait {
                Some(secs) => format!("all accounts in `{}` are rate-limited; next one frees up in {secs}s", self.id),
                None => format!("all accounts in `{}` are disabled: {}", self.id, disabled.join(", ")),
            })
        }))
    }
}

impl Account {
    fn cool_for(&self, d: Duration) {
        *self.health.lock().unwrap() = Health::CoolingUntil(Instant::now() + d);
    }
}

impl Provider for Pool {
    fn name(&self) -> &str {
        &self.inner.id
    }

    fn stream(&self, request: Request) -> BoxStream<'static, Result<StreamEvent, LlmError>> {
        let inner = self.inner.clone();
        Box::pin(try_stream! {
            let resp = inner.send(&request).await?;
            let mut events = match inner.protocol {
                Protocol::OpenAi => openai::parse(resp),
                Protocol::Anthropic => anthropic::parse(resp),
            };
            while let Some(ev) = events.next().await {
                yield ev?;
            }
        })
    }
}
