//! The quick popups: the model list and the effort slider.

use super::*;

impl App {
    // ── models ──────────────────────────────────────────────────────────

    pub(super) fn open_models(&mut self) {
        let config = match self.store.load_config() {
            Ok(c) => c,
            Err(e) => return self.toast(tr(&format!("{e:#}")), Level::Error),
        };
        // Chains first: they are few, and the user made them.
        let chains = config.combos.iter().map(|(name, models)| (format!("{}/{name}", sqwrt_providers::COMBO), Some(models.join(" → "))));
        let items: Vec<_> = chains
            .chain(config.providers.iter().flat_map(|p| p.models.iter().map(move |m| (format!("{}/{}", p.id, m.id), m.name.clone()))))
            .collect();
        if items.is_empty() {
            let text = if config.providers.is_empty() { t!("add a provider first — /providers") } else { t!("no models yet — refresh them in /providers") };
            return self.toast(text, Level::Error);
        }
        let selected = self.model.as_ref().and_then(|m| items.iter().position(|(id, _)| id == m)).unwrap_or(0);
        self.overlay = Some(Overlay::Models(Picker::new(items, selected)));
    }

    pub(super) fn pick_model(&mut self) {
        let Some(Overlay::Models(p)) = &self.overlay else { return };
        let choice = p.filtered().get(p.selected).map(|(id, _)| id.clone());
        if let Some(model) = choice {
            self.overlay = None;
            self.select_model(model);
        }
    }

    pub(super) fn on_models_key(&mut self, key: KeyEvent) {
        let action = keymap::action(&[Place::Picker], key);
        let Some(Overlay::Models(p)) = &mut self.overlay else { return };
        let count = p.filtered().len();
        match action {
            Some(Action::Back) => self.overlay = None,
            Some(Action::Open) => self.pick_model(),
            Some(Action::Up) => p.selected = p.selected.saturating_sub(1),
            Some(Action::Down) => p.selected += 1,
            Some(Action::PageUp) => p.selected = p.selected.saturating_sub(10),
            Some(Action::PageDown) => p.selected += 10,
            _ => {
                if dialog::edit_query(&mut p.query, key) {
                    p.selected = 0;
                }
            }
        }
        if let Some(Overlay::Models(p)) = &mut self.overlay {
            let count = if action.is_none() { p.filtered().len() } else { count };
            p.selected = p.selected.min(count.saturating_sub(1));
        }
    }

    // ── effort ──────────────────────────────────────────────────────────

    pub(super) fn open_effort(&mut self) {
        let Some(model) = self.model.clone() else {
            self.nudge(t!("pick a model first — /model"));
            return self.open_models();
        };
        let (levels, default) = match self.store.load_config() {
            Ok(c) => (c.efforts(&model), c.default_effort(&model)),
            Err(e) => return self.toast(tr(&format!("{e:#}")), Level::Error),
        };
        self.overlay = Some(Overlay::Effort(EffortPicker::new(model, levels, default, self.effort)));
    }

    /// `/effort high`, `/effort auto`.
    pub(super) fn effort_command(&mut self, arg: &str) {
        let Some(model) = self.model.clone() else {
            return self.nudge(t!("pick a model first — /model"));
        };
        let levels = self.store.load_config().map(|c| c.efforts(&model)).unwrap_or_default();
        if matches!(arg, "auto" | "default") {
            return self.set_effort(None);
        }
        match arg.parse::<Effort>() {
            Ok(e) if levels.contains(&e) => self.set_effort(Some(e)),
            Ok(e) if levels.is_empty() => self.toast(t!("{} takes no effort setting ({})", model, e), Level::Error),
            Ok(e) => {
                let names: Vec<_> = levels.iter().map(|l| l.name()).collect();
                self.toast(t!("{} has no {} · auto, {}", model, e, names.join(", ")), Level::Error)
            }
            Err(e) => self.toast(tr(&e), Level::Error),
        }
    }

    /// Use `effort` from the next request on and keep it for this model.
    pub(super) fn set_effort(&mut self, effort: Option<Effort>) {
        let Some(model) = self.model.clone() else { return };
        let saved = self.store.load_config().and_then(|mut config| {
            match effort {
                Some(e) => config.effort.insert(model.clone(), e),
                None => config.effort.remove(&model),
            };
            self.store.save_config(&config)
        });
        self.effort = effort;
        self.send(Op::SetEffort { effort });
        match saved {
            Err(e) => self.toast(t!("could not save the effort: {}", tr(&format!("{e:#}"))), Level::Error),
            Ok(()) => {
                let what = effort.map_or(t!("auto, the model's default"), |e| e.name());
                self.toast(t!("effort → {} · kept for {}", what, model), Level::Info);
            }
        }
    }

    pub(super) fn pick_effort(&mut self) {
        if let Some(Overlay::Effort(p)) = self.overlay.take() {
            self.set_effort(p.effort());
        }
    }

    pub(super) fn on_effort_key(&mut self, key: KeyEvent) {
        let Some(Overlay::Effort(p)) = &mut self.overlay else { return };
        match keymap::action(&[Place::Effort], key) {
            Some(Action::Back) => self.overlay = None,
            Some(Action::Open) => self.pick_effort(),
            Some(Action::Left) => p.step(-1),
            Some(Action::Right) => p.step(1),
            Some(Action::First) => p.choice = 0,
            Some(Action::Last) => p.choice = p.stops() - 1,
            _ => {}
        }
    }

    pub(super) fn on_overlay_key(&mut self, key: KeyEvent) {
        match &self.overlay {
            Some(Overlay::Models(_)) => self.on_models_key(key),
            Some(Overlay::Effort(_)) => self.on_effort_key(key),
            Some(Overlay::Providers(_)) => self.on_providers_key(key),
            Some(Overlay::Screen(_)) => self.on_screen_key(key),
            // Any key puts a picture away.
            Some(Overlay::Picture(_)) => self.overlay = None,
            Some(Overlay::Palette(_)) => self.on_palette_key(key),
            Some(Overlay::Pager(_)) => self.on_pager_key(key),
            None => {}
        }
    }

    fn on_pager_key(&mut self, key: KeyEvent) {
        let Some(Overlay::Pager(p)) = &mut self.overlay else { return };
        let page = p.rows.get().max(1);
        match keymap::action(&[Place::Pager], key) {
            Some(Action::Up) => p.scroll(-1),
            Some(Action::Down) => p.scroll(1),
            Some(Action::PageUp) => p.scroll(-(page as isize)),
            Some(Action::PageDown) => p.scroll(page as isize),
            Some(Action::First) => p.top = 0,
            Some(Action::Last) => p.scroll(isize::MAX),
            Some(Action::Back) => self.overlay = None,
            _ => {}
        }
    }

    // ── palette ─────────────────────────────────────────────────────────

    /// Everything that can be gone to by name, in one list.
    pub(super) fn open_palette(&mut self) {
        let command = |cmd: &str, does: &str| PaletteItem { kind: t!("command"), label: cmd.to_owned(), note: does.to_owned(), pick: Pick::Command(cmd.to_owned()) };
        let mut items: Vec<PaletteItem> = COMMANDS.iter().map(|(cmd, does)| command(cmd, crate::i18n::tr_static(does))).collect();
        items.extend(self.skills.iter().map(|s| PaletteItem {
            kind: t!("skill"),
            label: format!("/{}", s.name),
            note: s.description.clone(),
            pick: Pick::Skill(s.name.clone()),
        }));
        if let Ok(config) = self.store.load_config() {
            items.extend(config.providers.iter().flat_map(|p| {
                p.models.iter().map(move |m| {
                    let id = format!("{}/{}", p.id, m.id);
                    PaletteItem { kind: t!("model"), label: id.clone(), note: m.name.clone().unwrap_or_default(), pick: Pick::Model(id) }
                })
            }));
        }
        let current = self.session.as_ref().map(|s| s.id);
        items.extend(agent::sessions(&self.store, &self.cwd).list().into_iter().filter(|s| Some(s.id) != current).map(|s| PaletteItem {
            kind: t!("session"),
            note: crate::text::ago(s.modified),
            label: s.title,
            pick: Pick::Session(s.id),
        }));
        self.overlay = Some(Overlay::Palette(Palette::new(items)));
    }

    pub(super) fn on_palette_key(&mut self, key: KeyEvent) {
        let action = keymap::action(&[Place::Picker], key);
        let Some(Overlay::Palette(p)) = &mut self.overlay else { return };
        match action {
            Some(Action::Back) => return self.overlay = None,
            Some(Action::Open) => return self.pick_from_palette(),
            Some(Action::Up) => p.selected = p.selected.saturating_sub(1),
            Some(Action::Down) => p.selected += 1,
            Some(Action::PageUp) => p.selected = p.selected.saturating_sub(10),
            Some(Action::PageDown) => p.selected += 10,
            _ => {
                if dialog::edit_query(&mut p.query, key) {
                    p.selected = 0;
                }
            }
        }
        p.selected = p.selected.min(p.matches().len().saturating_sub(1));
    }

    pub(super) fn pick_from_palette(&mut self) {
        let Some(Overlay::Palette(p)) = &self.overlay else { return };
        let Some(pick) = p.matches().get(p.selected).map(|i| i.pick.clone()) else { return };
        self.overlay = None;
        match pick {
            Pick::Command(cmd) => self.command(&cmd),
            // A skill waits in the prompt for what it is to be used on.
            Pick::Skill(name) => self.input.set(format!("/{name} ")),
            Pick::Model(model) => self.select_model(model),
            Pick::Session(id) => self.resume(id),
        }
    }

    /// Run a command picked from a list of them.
    pub(super) fn run_listed(&mut self, i: usize) {
        self.overlay = None;
        if let Some((cmd, _)) = COMMANDS.get(i) {
            self.command(cmd);
        }
    }
}
