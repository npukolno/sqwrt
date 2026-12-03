//! `/usage` and `/stats`: what the signed-in plans have used of their
//! limits, as their vendors say, and what was done in every folder's
//! sessions.

use sqwrt_providers::{Pool, Usage};

use super::*;
use crate::sessions::Activity;
use crate::tui::screen::Kind as ScreenKind;

/// How long the vendors' answers stand before opening the screen asks again.
const USAGE_TTL: Duration = Duration::from_secs(60);

/// One signed-in account, and what its vendor said of its limits.
pub struct Plan {
    pub provider: String,
    pub label: String,
    /// What pays, as the sign-in named it.
    pub plan: String,
    pub answer: Answer,
}

pub enum Answer {
    Asking,
    Told(Usage),
    /// Its vendor tells apps nothing.
    Silent,
    Failed(String),
}

#[derive(Default)]
pub struct Plans {
    pub accounts: Vec<Plan>,
    /// When they were last asked.
    pub asked: Option<Instant>,
}

impl App {
    /// Ask every signed-in account what is used of its plan, unless that
    /// was a moment ago and not asked `again`.
    pub(super) fn ask_usage(&mut self, again: bool) {
        if !again && self.plans.asked.is_some_and(|t| t.elapsed() < USAGE_TTL) {
            return;
        }
        let (Ok(config), Ok(creds)) = (self.store.load_config(), self.store.load_credentials()) else { return };
        self.plans.accounts = config
            .providers
            .iter()
            .flat_map(|p| p.accounts.iter().map(move |label| (p, label)))
            .filter_map(|(p, label)| {
                let plan = creds.get(&p.id, label)?.plan()?;
                Some(Plan { provider: p.id.clone(), label: label.clone(), plan, answer: Answer::Asking })
            })
            .collect();
        self.plans.asked = Some(Instant::now());
        // Tests never reach the vendors.
        if cfg!(test) {
            return;
        }
        for p in config.providers.iter().filter(|p| self.plans.accounts.iter().any(|a| a.provider == p.id)) {
            let Ok(pool) = Pool::new(client(), p, &creds) else { continue };
            let (pool, tx, provider) = (pool.saving_to(self.store.clone()), self.bg_tx.clone(), p.id.clone());
            tokio::spawn(async move {
                let answers = pool.usage().await.into_iter().map(|(label, r)| {
                    (label, r.map_err(|e| {
                        let e = e.to_string();
                        crate::tui::errors::of_json(&e).unwrap_or(e)
                    }))
                });
                let _ = tx.send(Bg::Usage { provider, answers: answers.collect() });
            });
        }
    }

    pub(super) fn told_usage(&mut self, provider: String, answers: Vec<(String, Result<Option<Usage>, String>)>) {
        for (label, result) in answers {
            if let Some(p) = self.plans.accounts.iter_mut().find(|p| p.provider == provider && p.label == label) {
                p.answer = match result {
                    Ok(Some(u)) => Answer::Told(u),
                    Ok(None) => Answer::Silent,
                    Err(e) => Answer::Failed(e),
                };
            }
        }
    }

    /// Count what was done in every folder, off the thread that draws.
    pub(super) fn count_activity(&self) {
        let (tx, home, cwd) = (self.bg_tx.clone(), self.store.dir().to_owned(), self.cwd.clone());
        let config = self.store.load_config().unwrap_or_default();
        tokio::task::spawn_blocking(move || {
            let activity = Activity::read(&home, &cwd).priced(|model, tokens| Some(config.price(model)?.usd(tokens)));
            let _ = tx.send(Bg::Counted(activity));
        });
    }

    pub(super) fn counted(&mut self, activity: Activity) {
        if let Some(Overlay::Screen(s)) = &mut self.overlay
            && s.kind == ScreenKind::Usage
        {
            s.activity = Some(activity);
        }
    }

    /// The pool account that answered last.
    pub fn account(&self) -> Option<&str> {
        self.account.as_deref()
    }

    /// The vendor's own page of what the account's plan has used, in the browser.
    pub(super) fn open_usage_page(&mut self, account: usize) {
        let Some(p) = self.plans.accounts.get(account) else { return };
        let url = crate::signin::usage_url(&p.provider);
        if !url.is_empty() && !crate::signin::open_browser(url) {
            self.toast(format!("open {url}"), Level::Info);
        }
    }
}
