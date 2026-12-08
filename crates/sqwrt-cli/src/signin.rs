//! Signing subscription accounts in and out, for both the command line and
//! the TUI. Each signed-in account is one account of its provider, labelled
//! by its email; the first account is the active one, and the rest are there
//! to rotate into when a limit is hit.

use std::io::IsTerminal;
use std::path::Path;

use anyhow::{Context, Result, bail};
use sqwrt_providers::chatgpt::{self, Login as ChatGptLogin};
use sqwrt_providers::google::{self, Login as GoogleLogin};
use sqwrt_providers::kiro::{self, Login as KiroLogin};
use sqwrt_providers::oauth::{self, Login as OAuthLogin};
use sqwrt_providers::{Pool, Protocol, ProviderConfig, Secret, Store, Strategy};
use tokio::io::AsyncBufReadExt;

use crate::i18n::{t, tr_static};
use crate::providers::client;

pub const CHATGPT: &str = "chatgpt";
pub const ANTIGRAVITY: &str = "antigravity";
pub const KIRO: &str = "kiro";

/// Providers with a sign-in of their own; the rest are in [`oauth::SERVICES`].
const OWN: &[&str] = &[CHATGPT, ANTIGRAVITY, KIRO];

/// Providers whose accounts are signed in rather than keyed.
pub fn sign_ins() -> Vec<&'static str> {
    OWN.iter().copied().chain(oauth::SERVICES.iter().map(|s| s.id)).collect()
}

pub fn signs_in(id: &str) -> bool {
    OWN.contains(&id) || oauth::service(id).is_some()
}

/// How a sign-in provider is named: "Continue with {name}".
pub fn name(provider: &str) -> &'static str {
    match provider {
        CHATGPT => "ChatGPT",
        KIRO => "Kiro",
        ANTIGRAVITY => "Google",
        other => oauth::service(other).map_or(t!("the provider"), |s| s.name),
    }
}

/// Where a sign-in provider's plan limits are shown.
pub fn usage_url(provider: &str) -> &'static str {
    match provider {
        CHATGPT => chatgpt::USAGE_URL,
        KIRO => kiro::USAGE_URL,
        ANTIGRAVITY => google::USAGE_URL,
        other => oauth::service(other).map_or("", |s| s.usage_url),
    }
}

/// What the browser brought back.
pub enum Callback {
    ChatGpt(chatgpt::Callback),
    Google(google::Callback),
    Kiro(kiro::Callback),
    OAuth(oauth::Callback),
}

/// A sign-in waiting for the browser, of whichever kind the provider uses.
pub enum Pending {
    ChatGpt(ChatGptLogin),
    Google(GoogleLogin),
    Kiro(KiroLogin),
    OAuth(OAuthLogin),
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
            (KIRO, prev) => {
                let prev = match prev {
                    Some(Secret::Kiro(t)) => Some(t),
                    _ => None,
                };
                // Kiro's sign-in talks to AWS and to the organisation's own
                // provider between the browser's two visits, so it needs a
                // client of its own from the start.
                Ok(Pending::Kiro(KiroLogin::start(&client(), prev).await?))
            }
            (id, prev) if oauth::service(id).is_some() => {
                let prev = match prev {
                    Some(Secret::OAuth(t)) => Some(t),
                    _ => None,
                };
                // Most of these poll the vendor while the user signs in.
                Ok(Pending::OAuth(OAuthLogin::start(&client(), id, prev).await?))
            }
            (other, _) => bail!(t!("no sign-in for `{}` — add it with `sqwrt provider add`", other)),
        }
    }

    /// Open this in the browser. It carries account hints, so it is not for logs.
    pub fn url(&self) -> &str {
        match self {
            Pending::ChatGpt(l) => l.url(),
            Pending::Google(l) => l.url(),
            Pending::Kiro(l) => l.url(),
            Pending::OAuth(l) => l.url(),
        }
    }

    /// The code to confirm or type on that page, for a device sign-in.
    pub fn user_code(&self) -> Option<&str> {
        match self {
            Pending::OAuth(l) => l.user_code(),
            _ => None,
        }
    }

    /// Whether the sign-in finishes by itself, with nothing to paste.
    pub fn polls(&self) -> bool {
        match self {
            Pending::OAuth(l) => l.polls(),
            _ => false,
        }
    }

    /// Whether only a paste finishes it: the page shows a code instead of coming back.
    pub fn wants_paste(&self) -> bool {
        matches!(self, Pending::OAuth(l) if l.wants_paste())
    }

    /// Wait for the browser to come back to the loopback address.
    pub async fn callback(&self) -> Result<Callback> {
        Ok(match self {
            Pending::ChatGpt(l) => Callback::ChatGpt(l.callback().await?),
            Pending::Google(l) => Callback::Google(l.callback().await?),
            Pending::Kiro(l) => Callback::Kiro(l.callback().await?),
            Pending::OAuth(l) => Callback::OAuth(l.callback().await?),
        })
    }

    /// The URL the browser ended up on, pasted by hand.
    pub fn pasted(&self, url: &str) -> Result<Callback> {
        Ok(match self {
            Pending::ChatGpt(l) => Callback::ChatGpt(l.pasted(url)?),
            Pending::Google(l) => Callback::Google(l.pasted(url)?),
            Pending::Kiro(l) => Callback::Kiro(l.pasted(url)?),
            Pending::OAuth(l) => Callback::OAuth(l.pasted(url)?),
        })
    }

    /// Exchange the answer for tokens.
    pub async fn finish(self, http: &reqwest::Client, cb: Callback) -> Result<Secret> {
        match (self, cb) {
            (Pending::ChatGpt(l), Callback::ChatGpt(cb)) => Ok(Secret::ChatGpt(l.finish(http, cb).await?)),
            (Pending::Google(l), Callback::Google(cb)) => Ok(Secret::Google(l.finish(http, cb).await?)),
            (Pending::Kiro(l), Callback::Kiro(cb)) => Ok(Secret::Kiro(l.finish(http, cb).await?)),
            (Pending::OAuth(l), Callback::OAuth(cb)) => Ok(Secret::OAuth(l.finish(http, cb).await?)),
            _ => bail!(t!("the answer does not belong to this sign-in")),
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

/// What a sign-in tells as it goes, for the user to act on.
#[derive(Debug, Clone, PartialEq)]
pub enum Progress {
    /// The page to open; the code it asks for, whether sqwrt finishes by
    /// itself (`polls`), or whether only a pasted code can (`paste_only`).
    Url { url: String, code: Option<String>, polls: bool, paste_only: bool },
    /// What was pasted did not work; the browser may still finish.
    BadPaste(String),
}

/// Sign in to `provider` (again, for the account of `previous`) and save the
/// account. The page to open and every bad paste go to `progress`; what the
/// user pastes comes from `pasted`. Whichever of the browser and a paste
/// comes back first finishes it.
pub async fn drive(
    store: &Store,
    provider: &str,
    previous: Option<&Secret>,
    progress: impl Fn(Progress),
    mut pasted: tokio::sync::mpsc::UnboundedReceiver<String>,
) -> Result<SignedIn> {
    let login = Pending::start(provider, store.dir(), previous).await?;
    progress(Progress::Url {
        url: login.url().to_owned(),
        code: login.user_code().map(str::to_owned),
        polls: login.polls(),
        paste_only: login.wants_paste(),
    });
    let callback = loop {
        tokio::select! {
            cb = login.callback() => break cb?,
            // A closed `pasted` leaves the browser to finish.
            Some(url) = pasted.recv() => match login.pasted(&url) {
                Ok(cb) => break cb,
                // A bad paste is not the end: the browser may still come back.
                Err(e) => progress(Progress::BadPaste(format!("{e:#}"))),
            },
        }
    };
    let secret = login.finish(&client(), callback).await?;
    save(store, provider, secret).await
}

/// Shown once, after the first account signs in, in the user's language.
pub fn first_time(provider: &str) -> &'static str {
    tr_static(first_time_en(provider))
}

fn first_time_en(provider: &str) -> &'static str {
    match provider {
        CHATGPT => {
            "You're using your ChatGPT plan: requests in sqwrt with the chatgpt provider count against it. \
             Manage usage and sqwrt's limit at https://chatgpt.com/settings/usage"
        }
        KIRO => {
            "You're using your Kiro subscription through the same runtime the Kiro IDE and kiro-cli talk to. \
             Its credits pay for every request, and AWS's limits and terms apply; what is left is at \
             https://app.kiro.dev/account"
        }
        ANTIGRAVITY => {
            "You're using your Google account through the Gemini CLI's OAuth client and the Cloud Code Assist \
             backend, the way the Gemini CLI and Antigravity do. Google's limits and terms apply; limits are at \
             https://aistudio.google.com/usage"
        }
        other => oauth::service(other).map_or("", |s| s.first_time),
    }
}

/// What a provider's sign-in can cost, when it is worth saying first, in
/// the user's language.
pub fn risk_notice(provider: &str) -> Option<&'static str> {
    risk_notice_en(provider).map(tr_static)
}

fn risk_notice_en(provider: &str) -> Option<&'static str> {
    match provider {
        "antigravity" => Some(
            "Google's terms allow automated access to its models only through clients Google \
             approved, and sqwrt is not one of them: it presents itself as the Antigravity client \
             so the backend answers at all.\n\
             Accounts caught using a third-party harness have been limited, and some banned \
             outright. There is no appeal through sqwrt, and a ban takes the whole Google account \
             with it.\n\
             Use a throwaway account if you go ahead.",
        ),
        "kiro" => Some(
            "Kiro's backend is not a published API: sqwrt signs in through Kiro's own portal and then \
             talks to the runtime the Kiro IDE and kiro-cli talk to.\n\
             Your subscription's credits pay for every request, and AWS's terms for it apply. AWS can \
             change the endpoint or refuse clients that are not its own, and then this provider stops \
             working; an account can also be suspended.\n\
             sqwrt signs in on its own and never touches the tokens kiro-cli or the IDE keep, so your \
             own Kiro stays signed in.",
        ),
        other => oauth::service(other).and_then(|s| s.risk),
    }
}

/// Whether the user has read and accepted `provider`'s sign-in notice, or it has none.
pub fn risk_accepted(store: &Store, provider: &str) -> bool {
    risk_notice(provider).is_none() || store.load_config().is_ok_and(|c| c.acknowledged.iter().any(|p| p == provider))
}

/// Remember that the notice was accepted, so it is shown once.
pub fn accept_risk(store: &Store, provider: &str) -> Result<()> {
    let mut config = store.load_config()?;
    if !config.acknowledged.iter().any(|p| p == provider) {
        config.acknowledged.push(provider.to_owned());
        store.save_config(&config)?;
    }
    Ok(())
}

/// Show the notice and ask, the first time. With no terminal there is nobody
/// to ask, and `--yes` has to have said so.
fn clear_risk(store: &Store, provider: &str, yes: bool) -> Result<()> {
    let Some(notice) = risk_notice(provider).filter(|_| !risk_accepted(store, provider)) else { return Ok(()) };
    eprintln!("{}\n", t!("!!! ACCOUNT BAN RISK !!!"));
    for para in notice.lines() {
        eprintln!("{para}\n");
    }
    let go = yes || {
        if !std::io::stdin().is_terminal() {
            bail!(t!("nobody to ask: pass --yes to accept the risk and sign in"));
        }
        dialoguer::Confirm::new().with_prompt(t!("Sign in anyway, at your own risk?")).default(false).interact()?
    };
    if !go {
        bail!(t!("not signed in"));
    }
    accept_risk(store, provider)
}

/// Open `url` in the system browser; false when that did not work.
pub fn open_browser(url: &str) -> bool {
    if cfg!(test) {
        return false;
    }
    let mut cmd = match () {
        _ if cfg!(target_os = "macos") => std::process::Command::new("open"),
        // `start` would read the `&` of a query as the end of the command.
        _ if cfg!(windows) => {
            let mut c = std::process::Command::new("rundll32");
            c.arg("url.dll,FileProtocolHandler");
            c
        }
        _ => std::process::Command::new("xdg-open"),
    };
    cmd.arg(url)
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
        KIRO => (Protocol::Kiro, kiro::BASE),
        ANTIGRAVITY => (Protocol::Google, google::BASE),
        other => oauth::service(other).map_or((Protocol::OpenAi, ""), |s| (s.protocol, s.base)),
    }
}

fn email(secret: &Secret) -> String {
    match secret {
        Secret::ChatGpt(t) => t.email.clone(),
        Secret::Google(t) => t.email.clone(),
        Secret::Kiro(t) => t.email.clone(),
        Secret::OAuth(t) => t.email.clone(),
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
        bail!(t!(
            "{} signed in, but using the ChatGPT plan in sqwrt was not allowed. Sign in again and allow it, or add an \
             OpenAI API key instead",
            email(&secret)
        ));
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
        // Two Kiro sign-ins of one email can bill against different
        // profiles, and then they are separate accounts.
        (Some(Secret::Kiro(a)), Secret::Kiro(b)) => a.email == b.email && a.profile_arn == b.profile_arn,
        (Some(Secret::OAuth(a)), Secret::OAuth(b)) => a.service == b.service && a.email == b.email,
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
        Some(Secret::Kiro(t)) => kiro::revoke(&client(), &t).await.is_ok(),
        Some(Secret::OAuth(t)) => oauth::revoke(&client(), &t).await.is_ok(),
        _ => false,
    };
    crate::providers::account_remove(store, provider, label)?;
    if store.load_config()?.provider(provider).is_some_and(|p| p.accounts.is_empty()) {
        crate::providers::remove_provider(store, provider)?;
    }
    Ok(revoked)
}

/// `sqwrt provider login <provider> [--again LABEL] [--yes]`.
pub async fn login_command(store: &Store, provider: &str, again: Option<String>, yes: bool) -> Result<()> {
    clear_risk(store, provider, yes)?;
    let previous = match &again {
        Some(label) => Some(saved(store, provider, label).with_context(|| t!("no `{}` account `{}`", provider, label))?),
        None => None,
    };
    let name = name(provider);
    let told = |progress| match progress {
        Progress::Url { url, code, polls, paste_only } => {
            let lead = if open_browser(&url) {
                t!("Opened the browser. Continue with {} in the browser:", name)
            } else {
                t!("Open this link to Continue with {} in the browser:", name)
            };
            let then = match code {
                Some(code) => t!("The page asks for this code: {}\nOn another machine? Open the link there; sqwrt finishes by itself.", code),
                None if polls => t!("On another machine? Open the link there; sqwrt finishes by itself.").to_owned(),
                None if paste_only => t!("The page then shows a code: paste it here.").to_owned(),
                None => t!("On another machine? Sign in there, then paste the address the browser ended up on here.").to_owned(),
            };
            eprintln!("{lead}\n\n  {url}\n\n{then}");
        }
        Progress::BadPaste(e) => {
            eprintln!("{}", t!("that address did not work: {}; the browser can still finish the sign-in", crate::i18n::tr(&e)))
        }
    };
    // What is typed, a line a paste; with no terminal input the browser
    // finishes alone.
    let (paste, pasted) = tokio::sync::mpsc::unbounded_channel();
    let typed = async move {
        let mut stdin = tokio::io::BufReader::new(tokio::io::stdin()).lines();
        while let Ok(Some(line)) = stdin.next_line().await {
            if !line.trim().is_empty() {
                let _ = paste.send(line);
            }
        }
        std::future::pending::<std::convert::Infallible>().await
    };
    let done = tokio::select! {
        done = drive(store, provider, previous.as_ref(), told, pasted) => done?,
        never = typed => match never {},
    };
    eprintln!("✓ {}", t!("signed in as {} · {} models", done.label, done.models));
    if done.first {
        eprintln!("\n{}", first_time(provider));
        eprintln!("{}", t!("Pick a model with `sqwrt models {0}` and `sqwrt use {0}/<model>`.", provider));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_notice_is_accepted_once_and_only_where_there_is_one() {
        let store = Store::at(std::env::temp_dir().join(format!("sqwrt-signin-risk-{}", std::process::id())));
        assert!(risk_accepted(&store, CHATGPT), "no notice, nothing to accept");
        assert!(!risk_accepted(&store, "claude") && risk_notice("claude").unwrap().contains("own risk"));
        clear_risk(&store, "claude", true).unwrap();
        clear_risk(&store, "claude", false).unwrap();
        assert!(risk_accepted(&store, "claude"));
        assert_eq!(store.load_config().unwrap().acknowledged, ["claude"]);
        let _ = std::fs::remove_dir_all(store.dir());
    }

    #[tokio::test]
    async fn a_sign_in_tells_its_page_and_a_bad_paste_and_waits_on() {
        let store = Store::at(std::env::temp_dir().join(format!("sqwrt-signin-drive-{}", std::process::id())));
        let (paste, pasted) = tokio::sync::mpsc::unbounded_channel();
        let (tell, mut told) = tokio::sync::mpsc::unbounded_channel();
        paste.send("http://127.0.0.1/?code=c&state=someone-else".to_owned()).unwrap();
        let drive = drive(&store, ANTIGRAVITY, None, move |p| tell.send(p).unwrap(), pasted);
        let waited = tokio::time::timeout(std::time::Duration::from_millis(500), drive).await;
        assert!(waited.is_err(), "a bad paste leaves the sign-in waiting for the browser");
        let Some(Progress::Url { url, code: None, polls: false, paste_only: false }) = told.recv().await else { panic!("no page") };
        assert!(url.contains("127.0.0.1"), "the page comes back here: {url}");
        assert!(matches!(told.recv().await, Some(Progress::BadPaste(e)) if e.contains("state mismatch")));
        assert!(!store.dir().exists(), "nothing is saved");
    }
}
