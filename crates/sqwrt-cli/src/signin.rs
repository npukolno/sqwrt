//! Signing ChatGPT accounts in and out, for both the command line and the
//! TUI. Each signed-in account is one account of the `chatgpt` provider,
//! labelled by its email; the first account is the active one.

use anyhow::{Context, Result, bail};
use sqwrt_providers::chatgpt::{self, Login, PlanToken};
use sqwrt_providers::{Pool, Protocol, ProviderConfig, Secret, Store, Strategy};
use tokio::io::AsyncBufReadExt;

use crate::providers::client;

pub const PROVIDER: &str = "chatgpt";

/// Shown once, after the first account signs in.
pub const FIRST_TIME: &str = "You're using your ChatGPT plan: requests in sqwrt with the chatgpt provider count \
against it. Manage usage and sqwrt's limit at https://chatgpt.com/settings/usage";

/// What a finished sign-in did.
#[derive(Debug, Clone)]
pub struct SignedIn {
    pub label: String,
    /// The first ChatGPT account on this machine.
    pub first: bool,
    pub models: usize,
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

/// The saved token of `label`, to sign the same account in again.
pub fn saved(store: &Store, label: &str) -> Option<PlanToken> {
    match store.load_credentials().ok()?.get(PROVIDER, label)? {
        Secret::ChatGpt(t) => Some(t.clone()),
        Secret::ApiKey { .. } => None,
    }
}

/// Keep a finished sign-in: add or update the account and fetch the models.
pub async fn save(store: &Store, token: PlanToken) -> Result<SignedIn> {
    if !token.plan_enabled() {
        bail!(
            "{} signed in, but using the ChatGPT plan in sqwrt was not allowed. Sign in again and allow it, or add an \
             OpenAI API key instead",
            token.email
        );
    }
    let mut config = store.load_config()?;
    let creds = store.load_credentials()?;
    let first = config.provider(PROVIDER).is_none();
    if first {
        config.providers.insert(
            0,
            ProviderConfig {
                id: PROVIDER.into(),
                protocol: Protocol::Responses,
                base_url: chatgpt::RESOURCE.into(),
                strategy: Strategy::FillFirst,
                accounts: Vec::new(),
                models: Vec::new(),
            },
        );
    }
    let p = config.provider_mut(PROVIDER).expect("just added");
    // The same account signing in again keeps its label; two registrations
    // with one email get separate labels.
    let same = |l: &String| matches!(creds.get(PROVIDER, l), Some(Secret::ChatGpt(t)) if t.subject == token.subject && t.client_id == token.client_id);
    let label = match p.accounts.iter().find(|l| same(l)) {
        Some(l) => l.clone(),
        None => {
            let mut label = token.email.clone();
            let mut n = 2;
            while p.accounts.contains(&label) {
                label = format!("{}#{n}", token.email);
                n += 1;
            }
            p.accounts.push(label.clone());
            label
        }
    };
    store.update_credentials(|c| c.set(PROVIDER, &label, Secret::ChatGpt(token)))?;
    store.save_config(&config)?;

    // Models depend on the account; a failure here leaves the account signed in.
    let mut models = 0;
    let config_p = config.provider(PROVIDER).expect("saved").clone();
    if let Ok(pool) = Pool::new(client(), &config_p, &store.load_credentials()?)
        && let Ok(list) = pool.saving_to(store.clone()).models().await
    {
        models = list.len();
        let mut config = store.load_config()?;
        if let Some(p) = config.provider_mut(PROVIDER) {
            p.models = list;
        }
        store.save_config(&config)?;
    }
    Ok(SignedIn { label, first, models })
}

/// Sign out: end the session at OpenAI, then forget the account. Returns
/// whether OpenAI confirmed it.
pub async fn sign_out(store: &Store, label: &str) -> Result<bool> {
    let revoked = match saved(store, label) {
        Some(t) => chatgpt::revoke(&client(), &t).await.is_ok(),
        None => false,
    };
    crate::providers::account_remove(store, PROVIDER, label)?;
    if store.load_config()?.provider(PROVIDER).is_some_and(|p| p.accounts.is_empty()) {
        crate::providers::remove_provider(store, PROVIDER)?;
    }
    Ok(revoked)
}

/// `sqwrt provider login chatgpt [--again LABEL]`.
pub async fn login_command(store: &Store, again: Option<String>) -> Result<()> {
    let previous = match &again {
        Some(label) => Some(saved(store, label).with_context(|| format!("no ChatGPT account `{label}`"))?),
        None => None,
    };
    let login = Login::start(store.dir(), previous.as_ref()).await?;
    let opened = open_browser(login.url());
    eprintln!(
        "{} Continue with ChatGPT in the browser:\n\n  {}\n\nOn another machine? Sign in there, then paste the address the browser ended up on here.",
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
    let token = login.finish(&client(), callback).await?;
    let done = save(store, token).await?;
    eprintln!("✓ signed in as {} · {} models", done.label, done.models);
    if done.first {
        eprintln!("\n{FIRST_TIME}");
        eprintln!("Pick a model with `sqwrt models chatgpt` and `sqwrt use chatgpt/<model>`.");
    }
    Ok(())
}
