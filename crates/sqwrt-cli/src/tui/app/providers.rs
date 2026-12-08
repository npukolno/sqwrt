//! The providers dialog: adding, signing in and out, keys and model lists.

use super::*;

impl App {
    pub fn on_bg(&mut self, bg: Bg) {
        self.stamp += 1;
        self.take_bg(bg);
        self.stamp += 1;
    }

    fn take_bg(&mut self, bg: Bg) {
        // These change the store whether or not the dialog is still open.
        let bg = match bg {
            Bg::SignedIn { result } => return self.signed_in(result),
            Bg::SignedOut { provider, label, result } => return self.signed_out(provider, label, result),
            Bg::Listed { provider, models } => return self.listed(provider, models),
            Bg::Found { query, skills, servers } => return self.found(query, skills, servers),
            Bg::Offered { result } => return self.offered(result),
            Bg::Ran { call_id, output, ok } => return self.ran(call_id, output, ok),
            Bg::Changed { since, result } => return self.changed(since, result),
            Bg::Usage { provider, answers } => return self.told_usage(provider, answers),
            Bg::Counted(activity) => return self.counted(activity),
            Bg::Files(files) => return self.listed_files(files),
            bg => bg,
        };
        // Results for a dialog that was closed meanwhile are dropped.
        let Some(Overlay::Providers(d)) = &mut self.overlay else { return };
        d.busy = None;
        match bg {
            Bg::Probed { result, key, name } => {
                let found = match result {
                    Ok(found) => found,
                    Err(e) => return d.error = Some(e),
                };
                let id = if name.is_empty() { id_from_url(&found.base_url) } else { name };
                let (protocol, count) = (found.protocol, found.models.len());
                if let Err(e) = save_new_provider(&self.store, &id, found, key) {
                    return d.error = Some(format!("{e:#}"));
                }
                self.has_providers = true;
                self.resolver.forget(&id);
                self.toast(format!("connected {id} · {protocol} · {count} models"), Level::Info);
                if self.model.is_none() {
                    self.open_models();
                    if let Some(Overlay::Models(p)) = &mut self.overlay {
                        p.query = format!("{id}/");
                    }
                } else {
                    self.reload_providers();
                    if let Some(Overlay::Providers(d)) = &mut self.overlay {
                        d.go(View::Detail(id));
                    }
                }
            }
            Bg::KeyChecked { provider, label, key, result } => {
                if let Err(e) = result {
                    return d.error = Some(e);
                }
                match save_account(&self.store, &provider, &label, key) {
                    Ok(n) => {
                        self.resolver.forget(&provider);
                        self.toast(format!("key `{label}` added · {provider} pool has {n}"), Level::Info);
                        self.reload_providers();
                        if let Some(Overlay::Providers(d)) = &mut self.overlay {
                            d.go(View::Detail(provider.clone()));
                            let row = d.rows(&provider).iter().position(|r| *r == Row::Key(label.clone()));
                            d.select(row.unwrap_or(0));
                        }
                    }
                    Err(e) => d.error = Some(format!("{e:#}")),
                }
            }
            Bg::SignInUrl { url, code, polls, paste_only } => {
                if let View::SignIn(s) = &mut d.view {
                    s.opened = crate::signin::open_browser(&url);
                    s.url = Some(url);
                    s.code = code;
                    s.polls = polls;
                    if paste_only {
                        s.paste.fields[0].placeholder = "the code the page shows".into();
                    }
                }
            }
            Bg::SignInBadPaste { error } => d.error = Some(error),
            Bg::SignedIn { .. }
            | Bg::SignedOut { .. }
            | Bg::Listed { .. }
            | Bg::Found { .. }
            | Bg::Offered { .. }
            | Bg::Ran { .. }
            | Bg::Changed { .. }
            | Bg::Usage { .. }
            | Bg::Counted(_)
            | Bg::Files(_) => {
                unreachable!("handled above")
            }
            Bg::Refreshed { provider, result } => {
                let models = match result {
                    Ok(m) => m,
                    Err(e) => return d.error = Some(e),
                };
                let count = models.len();
                let saved = self.store.load_config().and_then(|mut config| {
                    config.set_models(&provider, models);
                    self.store.save_config(&config)
                });
                match saved {
                    Ok(()) => {
                        self.resolver.forget(&provider);
                        self.toast(format!("{provider}: {count} models"), Level::Info);
                        self.reload_providers();
                    }
                    Err(e) => d.error = Some(format!("{e:#}")),
                }
            }
        }
    }

    // ── subscription sign-in ────────────────────────────────────────────

    /// Continue with the provider's account: a new one, or `again` to renew one.
    /// A provider whose sign-in can cost the account shows its notice first.
    pub(super) fn start_sign_in(&mut self, provider: String, again: Option<String>) {
        if !self.risk_accepted(&provider) {
            if let Some(d) = self.providers() {
                d.go(View::Risk(Risk { provider, again, selected: 0 }));
            }
            return;
        }
        self.begin_sign_in(provider, again);
    }

    /// Has the user already read this provider's sign-in notice?
    pub(in crate::tui) fn risk_accepted(&self, provider: &str) -> bool {
        crate::signin::risk_accepted(&self.store, provider)
    }

    /// Remember that the notice was read, so it is shown once.
    pub(in crate::tui) fn accept_risk(&mut self, provider: &str) {
        if let Err(e) = crate::signin::accept_risk(&self.store, provider) {
            self.toast(format!("could not remember the notice: {e:#}"), Level::Error);
        }
    }

    /// Enter on the notice: go on to the sign-in, or back out of it.
    pub(super) fn activate_risk(&mut self) {
        let Some(d) = self.providers() else { return };
        let View::Risk(r) = &d.view else { return };
        if r.selected != 0 {
            d.back();
            return;
        }
        let (provider, again) = (r.provider.clone(), r.again.clone());
        self.accept_risk(&provider);
        self.begin_sign_in(provider, again);
    }

    pub(super) fn begin_sign_in(&mut self, provider: String, again: Option<String>) {
        self.cancel_sign_in();
        let previous = again.as_deref().and_then(|l| crate::signin::saved(&self.store, &provider, l));
        let (store, tx) = (self.store.clone(), self.bg_tx.clone());
        let (paste_tx, mut pasted) = tokio::sync::mpsc::unbounded_channel::<String>();
        let who = provider.clone();
        let task = tokio::spawn(async move {
            let run = async {
                let login = crate::signin::Pending::start(&who, store.dir(), previous.as_ref()).await?;
                let _ = tx.send(Bg::SignInUrl {
                    url: login.url().to_owned(),
                    code: login.user_code().map(str::to_owned),
                    polls: login.polls(),
                    paste_only: login.wants_paste(),
                });
                let callback = loop {
                    tokio::select! {
                        cb = login.callback() => break cb?,
                        Some(url) = pasted.recv() => match login.pasted(&url) {
                            Ok(cb) => break cb,
                            // A bad paste is not the end: the browser may still come back.
                            Err(e) => { let _ = tx.send(Bg::SignInBadPaste { error: format!("{e:#}") }); }
                        },
                    }
                };
                let secret = login.finish(&client(), callback).await?;
                crate::signin::save(&store, &who, secret).await
            };
            let result = run.await.map_err(|e: anyhow::Error| format!("{e:#}"));
            let _ = tx.send(Bg::SignedIn { result });
        });
        self.sign_in = Some((task, paste_tx));
        if let Some(d) = self.providers() {
            d.go(View::SignIn(SignIn::new(&provider, again)));
        }
    }

    pub(super) fn cancel_sign_in(&mut self) {
        if let Some((task, _)) = self.sign_in.take() {
            task.abort();
        }
    }

    pub(super) fn signed_in(&mut self, result: Result<crate::signin::SignedIn, String>) {
        self.sign_in = None;
        let done = match result {
            Ok(done) => done,
            Err(e) => {
                match self.providers() {
                    Some(d) if matches!(d.view, View::SignIn(_)) => d.error = Some(e),
                    _ => self.toast(e, Level::Error),
                }
                return;
            }
        };
        let provider = done.provider.as_str();
        self.has_providers = true;
        self.resolver.forget(provider);
        self.toast(format!("signed in as {} · {} models", done.label, done.models), Level::Info);
        if done.first {
            self.notice(crate::signin::first_time(provider), Level::Info);
        }
        if self.model.is_none() {
            self.open_models();
            if let Some(Overlay::Models(p)) = &mut self.overlay {
                p.query = format!("{provider}/");
            }
            return;
        }
        self.reload_providers();
        if let Some(d) = self.providers() {
            d.go(View::Detail(provider.into()));
            let row = d.rows(provider).iter().position(|r| *r == Row::Key(done.label.clone()));
            d.select(row.unwrap_or(0));
        }
    }

    /// Sign out one account, or all of them when `label` is None.
    pub(super) fn sign_out(&mut self, provider: String, label: Option<String>) {
        let labels: Vec<String> = match &label {
            Some(l) => vec![l.clone()],
            None => self
                .store
                .load_config()
                .ok()
                .and_then(|c| c.provider(&provider).map(|p| p.accounts.clone()))
                .unwrap_or_default(),
        };
        let (store, tx) = (self.store.clone(), self.bg_tx.clone());
        if let Some(d) = self.providers() {
            d.busy = Some("signing out".into());
        }
        let provider_for_task = provider.clone();
        tokio::spawn(async move {
            let mut all = Ok(true);
            for l in &labels {
                match crate::signin::sign_out(&store, &provider_for_task, l).await {
                    Ok(confirmed) => all = all.map(|a| a && confirmed),
                    Err(e) => all = Err(format!("{e:#}")),
                }
            }
            let _ = tx.send(Bg::SignedOut { provider, label, result: all });
        });
    }

    pub(super) fn signed_out(&mut self, provider: String, label: Option<String>, result: Result<bool, String>) {
        let provider = provider.as_str();
        self.resolver.forget(provider);
        let who = label.clone().unwrap_or_else(|| format!("every {provider} account"));
        match result {
            Ok(true) => self.toast(format!("signed out {who}"), Level::Info),
            Ok(false) => self.toast(
                format!("signed out {who} here; the vendor did not confirm, disconnect sqwrt in the account's settings to be sure"),
                Level::Error,
            ),
            Err(e) => self.toast(e, Level::Error),
        }
        let gone = self.store.load_config().map(|c| c.provider(provider).is_none()).unwrap_or(false);
        if gone && self.model.as_deref().is_some_and(|m| m.split('/').next() == Some(provider)) {
            self.session = None;
            self.model = None;
        }
        self.reload_providers();
        if let Some(d) = self.providers() {
            d.busy = None;
            if gone && matches!(d.view, View::Detail(_)) {
                d.go(View::List);
            }
            self.has_providers = self.providers().is_some_and(|d| !d.list.is_empty());
        }
    }

    /// Enter on a signed-in account: it becomes the one requests use.
    pub(super) fn use_account(&mut self, provider: String, label: String) {
        match crate::providers::account_use(&self.store, &provider, &label) {
            Ok(()) => {
                self.resolver.forget(&provider);
                self.account = None;
                self.refresh_plan();
                self.toast(format!("{provider} now uses {label}"), Level::Info);
                self.reload_providers();
                if let Some(d) = self.providers() {
                    d.select(0);
                }
            }
            Err(e) => self.toast(format!("{e:#}"), Level::Error),
        }
    }

    /// The subscription that pays for the current model, if one does.
    pub fn plan(&self) -> Option<&str> {
        self.plan.as_deref()
    }

    /// Work out the plan and account shown in the status line: the account
    /// that answered last, else the one the pool tries first.
    pub(super) fn refresh_plan(&mut self) {
        self.plan = (|| {
            let provider = self.model.as_deref()?.split('/').next()?;
            if !crate::signin::signs_in(provider) {
                return None;
            }
            let config = self.store.load_config().ok()?;
            let first = config.provider(provider)?.accounts.first()?.clone();
            let label = self.account.clone().filter(|a| config.provider(provider).is_some_and(|p| p.accounts.contains(a)));
            let label = label.unwrap_or(first);
            let plan = self.store.load_credentials().ok()?.get(provider, &label)?.plan()?;
            Some(format!("{plan} ({label})"))
        })();
    }

    // ── providers ───────────────────────────────────────────────────────

    pub(super) fn open_providers(&mut self) {
        match Providers::open(&self.store) {
            Ok(mut d) => {
                if d.list.is_empty() {
                    d.add_provider();
                }
                self.overlay = Some(Overlay::Providers(d));
            }
            Err(e) => self.toast(format!("{e:#}"), Level::Error),
        }
    }

    pub(super) fn providers(&mut self) -> Option<&mut Providers> {
        match &mut self.overlay {
            Some(Overlay::Providers(d)) => Some(d),
            _ => None,
        }
    }

    /// Fetch anew, in the background, the model lists that are older than
    /// a day: new models show up without a visit to /providers. A provider
    /// that cannot be reached keeps the list it has.
    pub fn refresh_stale_models(&self) {
        let (Ok(config), Ok(creds)) = (self.store.load_config(), self.store.load_credentials()) else { return };
        let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        for p in config.stale(now, MODELS_TTL.as_secs()).into_iter().cloned() {
            let (store, creds, tx) = (self.store.clone(), creds.clone(), self.bg_tx.clone());
            tokio::spawn(async move {
                if let Ok(models) = fetch_models(&store, &p, &creds).await {
                    let _ = tx.send(Bg::Listed { provider: p.id, models });
                }
            });
        }
    }

    /// Keep a list fetched in the background.
    pub(super) fn listed(&mut self, provider: String, models: Vec<ModelInfo>) {
        let saved = self.store.load_config().and_then(|mut config| {
            config.set_models(&provider, models);
            self.store.save_config(&config)
        });
        if saved.is_ok() {
            self.resolver.forget(&provider);
            self.reload_providers();
        }
    }

    pub(super) fn reload_providers(&mut self) {
        let store = self.store.clone();
        if let Some(d) = self.providers()
            && let Err(e) = d.reload(&store)
        {
            d.error = Some(format!("{e:#}"));
        }
    }

    pub(super) fn on_providers_key(&mut self, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let Some(d) = self.providers() else { return };
        d.info = None;
        if key.code == KeyCode::Esc {
            if matches!(d.view, View::SignIn(_)) {
                self.cancel_sign_in();
            }
            let Some(d) = self.providers() else { return };
            if !d.back() {
                self.overlay = None;
            }
            return;
        }
        if d.busy.is_some() {
            return;
        }
        if matches!(d.view, View::Risk(_)) {
            match key.code {
                KeyCode::Left | KeyCode::Right | KeyCode::Tab | KeyCode::BackTab => {
                    if let View::Risk(r) = &mut d.view {
                        r.selected = 1 - r.selected;
                    }
                }
                KeyCode::Enter => self.activate_risk(),
                _ => {}
            }
            return;
        }
        if let View::SignIn(s) = &mut d.view {
            match key.code {
                // A device sign-in finishes by itself: nothing to type.
                KeyCode::Char('y') if ctrl && s.polls => {
                    if let Some(url) = s.url.clone() {
                        copy(&url);
                        self.toast("link copied", Level::Info);
                    }
                }
                _ if s.polls => {}
                KeyCode::Enter => {
                    let url = s.paste.value(0);
                    if !url.is_empty()
                        && let Some((_, tx)) = &self.sign_in
                    {
                        let _ = tx.send(url);
                    }
                }
                KeyCode::Char('y') if ctrl => {
                    if let Some(url) = s.url.clone() {
                        copy(&url);
                        self.toast("link copied", Level::Info);
                    }
                }
                _ => {
                    s.paste.handle(key);
                }
            }
            return;
        }
        // Past the forms a letter is a command, whichever layout types it.
        let letter = |code| match code {
            KeyCode::Char(c) => KeyCode::Char(keymap::latin(c)),
            code => code,
        };
        if let View::Detail(id) = &d.view
            && Providers::signs_in(id)
        {
            let provider = id.clone();
            let row = d.rows(&provider).get(d.selected).cloned();
            match (letter(key.code), row) {
                (KeyCode::Enter, Some(Row::Key(label))) => return self.use_account(provider, label),
                (KeyCode::Char('s'), Some(Row::Key(label))) => return self.start_sign_in(provider, Some(label)),
                (KeyCode::Char('a'), _) => return self.start_sign_in(provider, None),
                _ => {}
            }
        }
        if matches!(d.view, View::Catalog(_)) {
            match key.code {
                KeyCode::Up => d.select(d.selected.saturating_sub(1)),
                KeyCode::Down => d.select(d.selected + 1),
                KeyCode::Enter => self.activate_row(),
                _ => {
                    if let View::Catalog(q) = &mut d.view
                        && dialog::edit_query(q, key)
                    {
                        d.select(0);
                    }
                }
            }
            return;
        }
        if let View::AddProvider(form, _) | View::AddKey(_, form) = &mut d.view {
            if key.code == KeyCode::Enter {
                self.submit_form();
            } else {
                form.handle(key);
            }
            return;
        }
        let detail = matches!(d.view, View::Detail(_));
        match letter(key.code) {
            KeyCode::Up => d.select(d.selected.saturating_sub(1)),
            KeyCode::Char('p') if ctrl => d.select(d.selected.saturating_sub(1)),
            KeyCode::Down => d.select(d.selected + 1),
            KeyCode::Char('n') if ctrl => d.select(d.selected + 1),
            KeyCode::Enter => self.activate_row(),
            KeyCode::Left | KeyCode::Right if detail && d.selected == 0 => self.toggle_strategy(),
            KeyCode::Char('a') if detail => {
                if let View::Detail(id) = &d.view {
                    let id = id.clone();
                    d.add_key(id);
                }
            }
            KeyCode::Char('a') => d.add_provider(),
            KeyCode::Char('r') if detail => self.refresh_models(),
            KeyCode::Char('d') | KeyCode::Delete => self.remove_selected(),
            _ => {}
        }
    }

    /// Enter (or a click) on the selected row.
    pub(super) fn activate_row(&mut self) {
        let Some(d) = self.providers() else { return };
        match &d.view {
            View::List => match d.list.get(d.selected) {
                Some(p) => {
                    let id = p.id.clone();
                    d.go(View::Detail(id));
                }
                None => d.add_provider(),
            },
            View::Detail(id) => {
                let id = id.clone();
                match d.rows(&id).get(d.selected).cloned() {
                    Some(Row::Strategy) => self.toggle_strategy(),
                    Some(Row::AddKey) if Providers::signs_in(&id) => self.start_sign_in(id, None),
                    Some(Row::Key(label)) if Providers::signs_in(&id) => self.use_account(id, label),
                    Some(Row::AddKey) => d.add_key(id),
                    Some(Row::Refresh) => self.refresh_models(),
                    Some(Row::Remove) => self.remove_selected(),
                    Some(Row::Key(_)) | None => {}
                }
            }
            View::Catalog(q) => {
                let preset = dialog::catalog(q).get(d.selected).map(|p| **p);
                if let Some(p) = preset.filter(|p| p.sign_in) {
                    return self.start_sign_in(p.id.to_owned(), None);
                }
                d.choose(preset);
            }
            View::AddProvider(..) | View::AddKey(..) => self.submit_form(),
            View::SignIn(_) => {}
            View::Risk(_) => self.activate_risk(),
        }
    }

    pub(super) fn toggle_strategy(&mut self) {
        let store = self.store.clone();
        let Some(d) = self.providers() else { return };
        let View::Detail(id) = &d.view else { return };
        let Some(p) = d.provider(id) else { return };
        let (id, next) = (p.id.clone(), dialog::other_strategy(p.strategy));
        match set_strategy(&store, &id, next) {
            Ok(()) => {
                self.resolver.forget(&id);
                self.reload_providers();
            }
            Err(e) => d.error = Some(format!("{e:#}")),
        }
    }

    /// `d` on a provider or a key, and the remove button: asks once, then removes.
    pub(super) fn remove_selected(&mut self) {
        let store = self.store.clone();
        let Some(d) = self.providers() else { return };
        let target = match &d.view {
            View::List => d.list.get(d.selected).map(|p| (p.id.clone(), None)),
            View::Detail(id) => match d.rows(id).get(d.selected) {
                Some(Row::Key(label)) => Some((id.clone(), Some(label.clone()))),
                Some(Row::Remove) => Some((id.clone(), None)),
                _ => None,
            },
            _ => None,
        };
        let Some((id, account)) = target else { return };
        if d.confirm != Some(d.selected) {
            d.confirm = Some(d.selected);
            return;
        }
        d.confirm = None;
        // Signed-in accounts are signed out at the vendor too.
        if Providers::signs_in(&id) {
            return self.sign_out(id, account);
        }
        let result = match &account {
            Some(label) => crate::providers::account_remove(&store, &id, label),
            None => remove_provider(&store, &id),
        };
        if let Err(e) = result {
            d.error = Some(format!("{e:#}"));
            return;
        }
        if account.is_none() && matches!(d.view, View::Detail(_)) {
            d.back();
        }
        self.resolver.forget(&id);
        self.reload_providers();
        match account {
            Some(label) => self.toast(format!("removed key `{label}` from {id}"), Level::Info),
            None => {
                self.toast(format!("removed {id}"), Level::Info);
                self.has_providers = self.providers().is_some_and(|d| !d.list.is_empty());
                if self.model.as_deref().is_some_and(|m| m.split('/').next() == Some(id.as_str())) {
                    self.session = None;
                    self.model = None;
                }
            }
        }
    }

    pub(super) fn refresh_models(&mut self) {
        let creds = match self.store.load_credentials() {
            Ok(c) => c,
            Err(e) => return self.toast(format!("{e:#}"), Level::Error),
        };
        let tx = self.bg_tx.clone();
        let store = self.store.clone();
        let Some(d) = self.providers() else { return };
        let View::Detail(id) = &d.view else { return };
        let Some(p) = d.provider(id).cloned() else { return };
        d.busy = Some("fetching models".into());
        d.error = None;
        tokio::spawn(async move {
            let result = fetch_models(&store, &p, &creds).await.map_err(|e| format!("{e:#}"));
            let _ = tx.send(Bg::Refreshed { provider: p.id, result });
        });
    }

    pub(super) fn submit_form(&mut self) {
        let tx = self.bg_tx.clone();
        let Some(d) = self.providers() else { return };
        match &mut d.view {
            View::AddProvider(form, preset) => {
                let preset = *preset;
                // What the form asks depends on the provider; see `Providers::choose`.
                let (url, key, name, protocol) = match preset {
                    None => (form.value(0), form.value(1), form.value(2), None),
                    Some(p) if p.local() => (form.value(0), String::new(), form.value(1), Some(p.protocol)),
                    Some(p) => (p.url.to_owned(), form.value(0), form.value(1), Some(p.protocol)),
                };
                let name = match (name.is_empty(), preset) {
                    (true, Some(p)) => p.id.to_owned(),
                    _ => name,
                };
                let missing = match preset {
                    Some(p) if !p.local() && key.is_empty() => Some("paste your API key"),
                    _ if url.is_empty() => Some("endpoint URL is required"),
                    _ => None,
                };
                if let Some(e) = missing {
                    form.focus = 0;
                    d.error = Some(e.into());
                    return;
                }
                d.busy = Some("probing the endpoint, fetching models".into());
                d.error = None;
                let store = self.store.clone();
                tokio::spawn(async move {
                    let mut result =
                        sqwrt_providers::discover(&client(), &url, &key, protocol).await.map_err(|e| format!("{e:#}"));
                    if let Ok(found) = &mut result {
                        crate::providers::enrich(&store, true, &found.base_url, &mut found.models).await;
                    }
                    let _ = tx.send(Bg::Probed { result, key, name });
                });
            }
            View::AddKey(id, form) => {
                let key = form.value(0);
                let label = Some(form.value(1)).filter(|l| !l.is_empty()).unwrap_or_else(|| form.fields[1].placeholder.clone());
                let Some(p) = d.list.iter().find(|p| &p.id == id) else { return };
                let error = if key.is_empty() {
                    Some("paste a key".to_owned())
                } else if p.accounts.contains(&label) {
                    Some(format!("`{id}` already has a key `{label}`"))
                } else {
                    None
                };
                if let Some(e) = error {
                    d.error = Some(e);
                    return;
                }
                let (protocol, base_url, provider) = (p.protocol, p.base_url.clone(), id.clone());
                d.busy = Some("checking the key".into());
                d.error = None;
                tokio::spawn(async move {
                    let result = sqwrt_providers::list_models(&client(), protocol, &base_url, &key, "")
                        .await
                        .map(|_| ())
                        .map_err(|e| format!("key rejected: {e}"));
                    let _ = tx.send(Bg::KeyChecked { provider, label, key, result });
                });
            }
            _ => {}
        }
    }
}
