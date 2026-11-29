//! Signing subscription accounts in and out, for both the command line and
//! the TUI. Each signed-in account is one account of its provider, labelled
//! by its email; the first account is the active one, and the rest are there
//! to rotate into when a limit is hit.

use std::path::Path;

use anyhow::{Context, Result, bail};
use sqwrt_providers::chatgpt::{self, Login as ChatGptLogin};
use sqwrt_providers::google::{self, Login as GoogleLogin};
use sqwrt_providers::{Pool, Protocol, ProviderConfig, Secret, Store, Strategy};
use tokio::io::AsyncBufReadExt;

use crate::providers::client;

pub const CHATGPT: &str = "chatgpt";
pub const ANTIGRAVITY: &str = "antigravity";

/// Providers whose accounts are signed in rather than keyed.
pub const SIGN_INS: &[&str] = &[CHATGPT, ANTIGRAVITY];

pub fn signs_in(id: &str) -> bool {
    SIGN_INS.contains(&id)
}

/// What the browser brought back.
pub enum Callback {
    ChatGpt(chatgpt::Callback),
    Google(google::Callback),
}

/// A sign-in waiting for the browser, of whichever kind the provider uses.
pub enum Pending {
    ChatGpt(ChatGptLogin),
    Google(GoogleLogin),
}

impl Pending {
    /// Prepare a sign-in: a new account, or `again` to renew one.
    pub async fn start(provider: &str, dir: &Path, again: Option<&Secret>) -> Result<Self> {
        match (provider, again) {
            (CHATGPT, prev) => {
                let prev = match prev {
                    Some(Secret::ChatGpt(t)) => Some(t),
                    _ => None,
                };
                Ok(Pending::ChatGpt(ChatGptLogin::start(dir, prev).await?))
            }
            (ANTIGRAVITY, prev) => {
                let prev = match prev {
                    Some(Secret::Google(t)) => Some(t),
                    _ => None,
                };
                Ok(Pending::Google(GoogleLogin::start(prev).await?))
            }
            (other, _) => bail!("no sign-in for `{other}` — add it with `sqwrt provider add`"),
        }
    }

    /// Open this in the browser. It carries account hints, so it is not for logs.
    pub fn url(&self) -> &str {
        match self {
            Pending::ChatGpt(l) => l.url(),
            Pending::Google(l) => l.url(),
        }
    }

    /// Wait for the browser to come back to the loopback address.
    pub async fn callback(&self) -> Result<Callback> {
        Ok(match self {
            Pending::ChatGpt(l) => Callback::ChatGpt(l.callback().await?),
            Pending::Google(l) => Callback::Google(l.callback().await?),
        })
    }

    /// The URL the browser ended up on, pasted by hand.
    pub fn pasted(&self, url: &str) -> Result<Callback> {
        Ok(match self {
            Pending::ChatGpt(l) => Callback::ChatGpt(l.pasted(url)?),
            Pending::Google(l) => Callback::Google(l.pasted(url)?),
        })
    }

    /// Exchange the answer for tokens.
    pub async fn finish(self, http: &reqwest::Client, cb: Callback) -> Result<Secret> {
        match (self, cb) {
            (Pending::ChatGpt(l), Callback::ChatGpt(cb)) => Ok(Secret::ChatGpt(l.finish(http, cb).await?)),
            (Pending::Google(l), Callback::Google(cb)) => Ok(Secret::Google(l.finish(http, cb).await?)),
            _ => bail!("the answer does not belong to this sign-in"),
        }
    }
}

/// What a finished sign-in did.
#[derive(Debug, Clone)]
pub struct SignedIn {
    pub provider: String,
    pub label: String,
    /// The first account of this provider on this machine.
    pub first: bool,
    pub models: usize,
}

/// Shown once, after the first account signs in.
pub fn first_time(provider: &str) -> &'static str {
    match provider {
        CHATGPT => {
            "You're using your ChatGPT plan: requests in sqwrt with the chatgpt provider count against it. \
             Manage usage and sqwrt's limit at https://chatgpt.com/settings/usage"
        }
        _ => {
            "You're using your Google account through the Gemini CLI's OAuth client and the Cloud Code Assist \
             backend, the way the Gemini CLI and Antigravity do. Google's limits and terms apply; limits are at \
             https://aistudio.google.com/usage"
        }
    }
}

/// Open `url` in the system browser; false when that did not work.
pub fn open_browser(url: &str) -> bool {
    let program = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
    std::process::Command::new(program)
        .arg(url)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .is_ok()
}

/// The saved secret of `label`, to sign the same account in again.
pub fn saved(store: &Store, provider: &str, label: &str) -> Option<Secret> {
    store.load_credentials().ok()?.get(provider, label).cloned()
}

/// The protocol and base URL a sign-in provider starts with.
fn defaults(provider: &str) -> (Protocol, &'static str) {
    match provider {
        CHATGPT => (Protocol::Responses, chatgpt::RESOURCE),
        _ => (Protocol::Google, google::BASE),
    }
}

fn email(secret: &Secret) -> String {
    match secret {
        Secret::ChatGpt(t) => t.email.clone(),
        Secret::Google(t) => t.email.clone(),
        Secret::ApiKey { .. } => "account".into(),
    }
}

/// Whether the signed-in account may use its plan in other tools.
fn allowed(secret: &Secret) -> bool {
    match secret {
        Secret::ChatGpt(t) => t.plan_enabled(),
        _ => true,
    }
}

/// Keep a finished sign-in: add or update the account and fetch the models.
pub async fn save(store: &Store, provider: &str, secret: Secret) -> Result<SignedIn> {
    if !allowed(&secret) {
        bail!(
            "{} signed in, but using the ChatGPT plan in sqwrt was not allowed. Sign in again and allow it, or add an \
             OpenAI API key instead",
            email(&secret)
        );
    }
    let mut config = store.load_config()?;
    let creds = store.load_credentials()?;
    let first = config.provider(provider).is_none();
    if first {
        let (protocol, base_url) = defaults(provider);
        config.providers.insert(
            0,
            ProviderConfig {
                id: provider.into(),
                protocol,
                base_url: base_url.into(),
                strategy: Strategy::FillFirst,
                accounts: Vec::new(),
                models: Vec::new(),
            },
        );
    }
    let p = config.provider_mut(provider).expect("just added");
    // The same account signing in again keeps its label; two registrations
    // with one email get separate labels.
    let same = |l: &String| match (creds.get(provider, l), &secret) {
        (Some(Secret::ChatGpt(a)), Secret::ChatGpt(b)) => a.subject == b.subject && a.client_id == b.client_id,
        (Some(Secret::Google(a)), Secret::Google(b)) => a.email == b.email,
        _ => false,
    };
    let label = match p.accounts.iter().find(|l| same(l)) {
        Some(l) => l.clone(),
        None => {
            let mut label = email(&secret);
            let mut n = 2;
            while p.accounts.contains(&label) {
                label = format!("{}#{n}", email(&secret));
                n += 1;
            }
            p.accounts.push(label.clone());
            label
        }
    };
    store.update_credentials(|c| c.set(provider, &label, secret))?;
    store.save_config(&config)?;

    // Models depend on the account; a failure here leaves the account signed in.
    let mut models = 0;
    let config_p = config.provider(provider).expect("saved").clone();
    if let Ok(pool) = Pool::new(client(), &config_p, &store.load_credentials()?)
        && let Ok(mut list) = pool.saving_to(store.clone()).models().await
    {
        // A plan pays by the month, so no prices.
        crate::providers::enrich(store, false, &config_p.base_url, &mut list).await;
        models = list.len();
        let mut config = store.load_config()?;
        config.set_models(provider, list);
        store.save_config(&config)?;
    }
    Ok(SignedIn { provider: provider.into(), label, first, models })
}

/// Sign out: end the session at the vendor, then forget the account. Returns
/// whether the vendor confirmed it.
pub async fn sign_out(store: &Store, provider: &str, label: &str) -> Result<bool> {
    let revoked = match saved(store, provider, label) {
        Some(Secret::ChatGpt(t)) => chatgpt::revoke(&client(), &t).await.is_ok(),
        Some(Secret::Google(t)) => google::revoke(&client(), &t).await.is_ok(),
        _ => false,
    };
    crate::providers::account_remove(store, provider, label)?;
    if store.load_config()?.provider(provider).is_some_and(|p| p.accounts.is_empty()) {
        crate::providers::remove_provider(store, provider)?;
    }
    Ok(revoked)
}

/// `sqwrt provider login <provider> [--again LABEL]`.
pub async fn login_command(store: &Store, provider: &str, again: Option<String>) -> Result<()> {
    let previous = match &again {
        Some(label) => Some(saved(store, provider, label).with_context(|| format!("no `{provider}` account `{label}`"))?),
        None => None,
    };
    let login = Pending::start(provider, store.dir(), previous.as_ref()).await?;
    let opened = open_browser(login.url());
    let name = match provider {
        CHATGPT => "ChatGPT",
        _ => "Google",
    };
    eprintln!(
        "{} Continue with {name} in the browser:\n\n  {}\n\nOn another machine? Sign in there, then paste the address the browser ended up on here.",
        if opened { "Opened the browser." } else { "Open this link to" },
        login.url()
    );
    let mut stdin = tokio::io::BufReader::new(tokio::io::stdin()).lines();
    let mut stdin_open = true;
    let callback = loop {
        tokio::select! {
            cb = login.callback() => break cb?,
            line = stdin.next_line(), if stdin_open => match line {
                Ok(Some(l)) if !l.trim().is_empty() => match login.pasted(&l) {
                    Ok(cb) => break cb,
                    Err(e) => eprintln!("that address did not work: {e:#}; the browser can still finish the sign-in"),
                },
                Ok(Some(_)) => {}
                // No terminal input: just wait for the browser.
                _ => stdin_open = false,
            },
        }
    };
    let secret = login.finish(&client(), callback).await?;
    let done = save(store, provider, secret).await?;
    eprintln!("✓ signed in as {} · {} models", done.label, done.models);
    if done.first {
        eprintln!("\n{}", first_time(provider));
        eprintln!("Pick a model with `sqwrt models {provider}` and `sqwrt use {provider}/<model>`.");
    }
    Ok(())
}
