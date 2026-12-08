//! `/permissions` and `/sandbox`: changing the saved rules and the
//! sandbox's settings, and putting what changed to work at once, in the
//! sessions that run too.

use std::path::PathBuf;

use super::*;
use crate::sandbox::Off;
use crate::tui::permissions::{broken, is_on, list_word, reach_word};
use crate::tui::screen::{Edit, Editing, Reach, Toggle};
use crate::tui::tabs;
use sqwrt_core::List;

impl App {
    /// Whether settings.json can be changed; says why not when it cannot.
    fn settings_writable(&mut self) -> bool {
        match crate::settings::read(self.store.dir()) {
            Ok(_) => true,
            Err(e) => {
                self.toast(broken(&tr(&e.to_string())), Level::Error);
                false
            }
        }
    }

    /// Where the rules of `reach` are kept: the project's root, or none
    /// for every project's.
    fn kept_at(&self, reach: Reach) -> Option<PathBuf> {
        (reach == Reach::Project).then(|| self.rules.root().to_owned())
    }

    /// The open screen's line being written.
    fn editing(&mut self) -> Option<&mut Editing> {
        match &mut self.overlay {
            Some(Overlay::Screen(s)) => s.editing.as_deref_mut(),
            _ => None,
        }
    }

    /// Start writing a rule, or an entry of the list `target` is in. A rule
    /// goes where the selected one is, else to the project's allow list.
    pub(super) fn start_adding(&mut self, target: Option<&Target>) {
        if !self.settings_writable() {
            return;
        }
        let edit = match target {
            Some(Target::Entry(paths, _) | Target::AddTo(paths)) => Edit::Entry(*paths),
            Some(Target::Rule(reach, list, _)) if *reach != Reach::Session => Edit::Rule { list: *list, reach: *reach },
            _ => Edit::Rule { list: List::Allow, reach: Reach::Project },
        };
        if let Some(Overlay::Screen(s)) = &mut self.overlay {
            s.editing = Some(Box::new(Editing { edit, text: String::new(), error: None }));
        }
    }

    /// Keys while a line is written on the screen.
    pub(super) fn on_edit_key(&mut self, key: KeyEvent) {
        let Some(Overlay::Screen(s)) = &self.overlay else { return };
        let action = keymap::action(&s.places(None), key);
        let Some(e) = self.editing() else { return };
        match (action, &mut e.edit) {
            (Some(Action::Back), _) => {
                if let Some(Overlay::Screen(s)) = &mut self.overlay {
                    s.editing = None;
                }
            }
            (Some(Action::Open), _) => self.commit_edit(),
            (Some(Action::ClearFilter), _) => e.text.clear(),
            (Some(Action::MoveList), Edit::Rule { list, .. }) => *list = next_list(*list),
            (Some(Action::MoveScope), Edit::Rule { reach, .. }) => *reach = other_reach(*reach),
            _ => {
                if dialog::edit_query(&mut e.text, key) {
                    e.error = None;
                }
            }
        }
        self.stamp += 1;
    }

    /// What is pasted while a line is written goes into it.
    pub(super) fn paste_into_edit(&mut self, text: &str) -> bool {
        match self.editing() {
            Some(e) => {
                e.text.push_str(text.trim());
                e.error = None;
                true
            }
            None => false,
        }
    }

    /// Keep what was written, or say under it why it cannot be kept.
    fn commit_edit(&mut self) {
        let Some(e) = self.editing().cloned() else { return };
        let text = e.text.trim().to_owned();
        let (result, then) = match e.edit {
            Edit::Rule { list, reach } => {
                if let Err(why) = sqwrt_core::Rule::parse(&text) {
                    return self.edit_failed(tr(&why).into_owned());
                }
                let result = crate::settings::add_rules(self.store.dir(), self.kept_at(reach).as_deref(), list, std::slice::from_ref(&text));
                (result, Target::Rule(reach, list, text.clone()))
            }
            Edit::Entry(paths) => {
                if text.is_empty() {
                    return self.edit_failed(t!("write it first").to_owned());
                }
                (crate::settings::add_to(self.store.dir(), paths.keys(), &text), Target::Entry(paths, text.clone()))
            }
        };
        if let Err(e) = result {
            return self.edit_failed(tr(&format!("{e:#}")).into_owned());
        }
        if let Some(Overlay::Screen(s)) = &mut self.overlay {
            s.editing = None;
        }
        match &then {
            Target::Rule(reach, list, rule) => {
                let said = t!("added: {} · {} · {}", rule, list_word(*list), reach_word(*reach));
                self.rules_changed(said);
            }
            _ => self.sandbox_changed(None),
        }
        self.select_row(&then);
    }

    fn edit_failed(&mut self, why: String) {
        if let Some(e) = self.editing() {
            e.error = Some(why);
        }
    }

    /// Read the rules again everywhere, and say what changed.
    fn rules_changed(&mut self, said: String) {
        match self.rules.reload() {
            Ok(()) => self.toast(said, Level::Info),
            Err(e) => self.toast(tr(&e), Level::Error),
        }
    }

    /// Asks once, then deletes the rule or the entry.
    pub(super) fn delete_setting(&mut self, target: Target) {
        if matches!(target, Target::Rule(Reach::Session, ..)) {
            return self.toast(t!("this session's rules end with it; they cannot be deleted before"), Level::Info);
        }
        let Some(Overlay::Screen(s)) = &mut self.overlay else { return };
        let list = s.list_mut();
        if !list.confirm {
            list.confirm = true;
            return;
        }
        list.confirm = false;
        if !self.settings_writable() {
            return;
        }
        let home = self.store.dir().to_owned();
        match target {
            Target::Rule(reach, list, rule) => match crate::settings::remove_rule(&home, self.kept_at(reach).as_deref(), list, &rule) {
                Ok(_) => self.rules_changed(t!("deleted: {}", rule)),
                Err(e) => self.toast(tr(&format!("{e:#}")), Level::Error),
            },
            Target::Entry(paths, entry) => match crate::settings::remove_from(&home, paths.keys(), &entry) {
                Ok(_) => self.sandbox_changed(None),
                Err(e) => self.toast(tr(&format!("{e:#}")), Level::Error),
            },
            _ => {}
        }
    }

    /// Move a rule to the next list, or to the other place.
    pub(super) fn move_setting(&mut self, target: Target, to_list: bool) {
        let Target::Rule(reach, list, rule) = target else { return };
        if reach == Reach::Session {
            return self.toast(t!("this session's rules end with it; “always” on a question keeps rules"), Level::Info);
        }
        if !self.settings_writable() {
            return;
        }
        let (to, place) = if to_list { (next_list(list), reach) } else { (list, other_reach(reach)) };
        let (from_at, to_at) = (self.kept_at(reach), self.kept_at(place));
        match crate::settings::move_rule(self.store.dir(), &rule, (from_at.as_deref(), list), (to_at.as_deref(), to)) {
            Ok(()) => {
                self.rules_changed(t!("moved: {} → {} · {}", rule, list_word(to), reach_word(place)));
                self.select_row(&Target::Rule(place, to, rule));
            }
            Err(e) => self.toast(tr(&format!("{e:#}")), Level::Error),
        }
    }

    /// Turn a switch of the sandbox's off, or on again.
    pub(super) fn toggle_setting(&mut self, toggle: Toggle) {
        if !self.settings_writable() {
            return;
        }
        let Ok(settings) = crate::settings::read(self.store.dir()) else { return };
        let on = !is_on(&settings, toggle);
        let keys: &[&str] = match toggle {
            Toggle::Sandbox => &["sandbox", "enabled"],
            Toggle::Network => &["sandbox", "network"],
            Toggle::Mcp => &["sandbox", "mcp", "enabled"],
            Toggle::Lsp => &["lsp", "enabled"],
        };
        match crate::settings::set(self.store.dir(), keys, on) {
            Ok(()) => self.sandbox_changed(Some((toggle, on))),
            Err(e) => self.toast(tr(&format!("{e:#}")), Level::Error),
        }
    }

    /// The sandbox's settings changed: build it again, hand it to the
    /// sessions that run, start the MCP and language servers again in
    /// what it now is, and say what came of it.
    fn sandbox_changed(&mut self, switched: Option<(Toggle, bool)>) {
        let home = self.store.dir().to_owned();
        // Tests keep what they set up: the probe would start the test binary.
        let sandbox = if cfg!(test) { self.sandbox.clone() } else { agent::sandbox(&self.store, &self.cwd) };
        self.confined.set(sandbox.clone().ok());
        let confine = sandbox.as_deref().ok().and_then(|s| crate::sandbox::servers(&home, s));
        self.sandbox = sandbox;
        let restarted = self.mcp.reconfine(confine.clone());
        let lsp_on = crate::sandbox::lsp(&home);
        let mut said = match &self.sandbox {
            Err(Off::System) => t!("saved · there is no sandbox on this system: it takes effect on Linux").to_owned(),
            Err(Off::Unsupported(why)) => t!("saved · the sandbox cannot start here: {}", tr(why)),
            Err(Off::Disabled) => t!("saved · the sandbox is off: commands run as they are").to_owned(),
            _ => t!("saved · commands run by it from now on").to_owned(),
        };
        match &self.lsp {
            Some(lsp) => {
                lsp.reconfine(confine.map(|c| c.sandbox));
                lsp.set_enabled(lsp_on);
            }
            // Started without them: the sessions that run have none to ask.
            None if lsp_on => {
                self.lsp = agent::lsp(&self.store, self.sandbox.as_deref().ok());
                if matches!(switched, Some((Toggle::Lsp, true))) {
                    said = t!("saved · language servers check the files of the next session").to_owned();
                }
            }
            None => {}
        }
        if restarted > 0 {
            said = format!("{said} · {}", plural(restarted as u64, "{} MCP server starts again", "{} MCP servers start again"));
        }
        self.toast(said, Level::Info);
    }
}

fn next_list(list: List) -> List {
    match list {
        List::Allow => List::Ask,
        List::Ask => List::Deny,
        List::Deny => List::Allow,
    }
}

fn other_reach(reach: Reach) -> Reach {
    match reach {
        Reach::Project => Reach::All,
        Reach::All | Reach::Session => Reach::Project,
    }
}

impl App {
    /// Select the row that stands for `want`, when the open tab has one.
    pub(super) fn select_row(&mut self, want: &Target) {
        self.stamp += 1;
        let Some(Overlay::Screen(s)) = &self.overlay else { return };
        let found = tabs::page(self, s, s.width.get()).rows().position(|r| r.target == *want);
        if let (Some(i), Some(Overlay::Screen(s))) = (found, &mut self.overlay) {
            s.list_mut().selected = i;
        }
    }
}
