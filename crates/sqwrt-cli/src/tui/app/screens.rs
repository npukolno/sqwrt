//! The tabbed screens: opening them, their keys, and what their rows do.

use super::*;
use crate::tui::screen::{Kind as ScreenKind, Screen, Tab, Target};
use crate::tui::tabs;

impl App {
    pub fn context(&self) -> Context {
        Context::new(self.store.dir(), &self.cwd)
    }

    /// Every remembered fact, global first.
    pub fn memories(&self) -> Vec<(Scope, String)> {
        let ctx = self.context();
        [Scope::Global, Scope::Project].into_iter().flat_map(|s| ctx.memories(s).into_iter().map(move |m| (s, m))).collect()
    }

    /// The trail as its tab lists it: files, then failures, then notes.
    pub fn trail(&self) -> trail::Data {
        let mut data = agent::trail(&self.store, &self.cwd).load();
        data.dead_ends.sort_by_key(|d| d.kind == Kind::Note);
        data
    }

    /// Look again for the folder's skills and subagents: files may have
    /// changed since the start.
    pub(super) fn rediscover(&mut self) {
        // Tests list their own, not what this machine has.
        if !cfg!(test) {
            self.skills = crate::skills::discover(self.store.dir(), &self.cwd);
            self.agents = crate::agents::Agents::load(self.store.dir(), &self.cwd);
        }
    }

    /// Open the screen that has `tab`, on the first row `first` picks.
    pub(super) fn open_screen(&mut self, tab: Tab, first: impl Fn(&Target) -> bool) {
        let kind = [ScreenKind::Extensions, ScreenKind::Past, ScreenKind::Tasks, ScreenKind::Usage, ScreenKind::Permissions, ScreenKind::Help]
            .into_iter().find(|k| k.tabs().contains(&tab)).expect("every tab is on a screen");
        let mut screen = Screen::new(kind, tab);
        match kind {
            ScreenKind::Extensions => {
                self.hooks.reload();
                self.rediscover();
            }
            ScreenKind::Past => {
                let current = self.session.as_ref().map(|s| s.id);
                screen.sessions = agent::sessions(&self.store, &self.cwd).list().into_iter().filter(|s| Some(s.id) != current).collect();
            }
            ScreenKind::Usage => {
                self.ask_usage(false);
                self.count_activity();
            }
            ScreenKind::Tasks | ScreenKind::Permissions | ScreenKind::Help => {}
        }
        if let Some(i) = tabs::page(self, &screen, 0).rows().position(|r| first(&r.target)) {
            screen.list_mut().selected = i;
        }
        self.overlay = Some(Overlay::Screen(screen));
    }

    /// How many rows the open tab shows, and what the selected one is.
    fn screen_rows(&self) -> (usize, Option<Target>) {
        let Some(Overlay::Screen(s)) = &self.overlay else { return (0, None) };
        let page = tabs::page(self, s, s.width.get());
        (page.count(), page.target(s.list().selected).cloned())
    }

    pub(super) fn on_screen_key(&mut self, key: KeyEvent) {
        if matches!(&self.overlay, Some(Overlay::Screen(s)) if s.editing.is_some()) {
            return self.on_edit_key(key);
        }
        let (count, target) = self.screen_rows();
        let Some(Overlay::Screen(s)) = &mut self.overlay else { return };
        let action = keymap::action(&s.places(target.as_ref()), key);
        // Something is shown that waits for a yes or a no.
        if s.current() == Tab::Discover && s.discover.looking.is_some() {
            return match action {
                Some(Action::Open) => self.install(),
                Some(Action::Back) => s.discover.looking = None,
                _ => {}
            };
        }
        let asks = s.current() == Tab::Discover;
        let list = s.list_mut();
        match action {
            Some(Action::Up) => list.step(-1, count),
            Some(Action::Down) => list.step(1, count),
            Some(Action::PageUp) => list.step(-10, count),
            Some(Action::PageDown) => list.step(10, count),
            Some(Action::First) => list.select(0, count),
            Some(Action::Last) => list.select(count, count),
            Some(Action::NextTab) => s.turn(1),
            Some(Action::PrevTab) => s.turn(-1),
            Some(Action::Tab(i)) => s.go(i),
            Some(Action::Filter) => list.filtering = true,
            Some(Action::ClearFilter) => {
                list.query.clear();
                list.refilter();
            }
            // Enter keeps the filter and goes back to the rows; in Discover
            // it is what the catalogs are asked.
            Some(Action::Open) if list.filtering => {
                list.filtering = false;
                if asks {
                    self.ask_catalogs();
                }
            }
            // Esc takes back one thing at a time: the question, the filter, the screen.
            Some(Action::Back) if list.confirm => list.confirm = false,
            Some(Action::Back) if list.filtering || !list.query.is_empty() => {
                list.filtering = false;
                list.query.clear();
                list.refilter();
            }
            Some(Action::Back) => self.overlay = None,
            // Adding needs no row: the list may be empty.
            Some(Action::Add) => self.start_adding(target.as_ref()),
            Some(action) => {
                if let Some(target) = target {
                    self.act(action, target);
                }
            }
            None if list.filtering && dialog::edit_query(&mut list.query, key) => list.refilter(),
            None => {}
        }
        self.settle_screen();
    }

    /// Keep the selection on a row after the list changed under it.
    fn settle_screen(&mut self) {
        // What was done may have changed what the page was built from.
        self.stamp += 1;
        let (count, _) = self.screen_rows();
        if let Some(Overlay::Screen(s)) = &mut self.overlay {
            let list = s.list_mut();
            list.selected = list.selected.min(count.saturating_sub(1));
        }
    }

    /// The wheel over a screen moves its selection.
    pub(super) fn screen_wheel(&mut self, by: isize) {
        let (count, _) = self.screen_rows();
        if let Some(Overlay::Screen(s)) = &mut self.overlay {
            s.list_mut().step(by, count);
        }
    }

    /// Hovering a row selects it, like a menu.
    pub(super) fn screen_hover(&mut self, row: usize) {
        let (count, _) = self.screen_rows();
        if let Some(Overlay::Screen(s)) = &mut self.overlay {
            s.list_mut().select(row, count);
        }
    }

    /// A click does what enter does; on rows that can only be forgotten it
    /// selects first and asks on the second click.
    pub(super) fn screen_click(&mut self, row: usize) {
        let Some(Overlay::Screen(s)) = &self.overlay else { return };
        let was = s.list().selected;
        self.screen_hover(row);
        let Some(target) = self.screen_rows().1 else { return };
        let action = match target {
            Target::Server(_) => Action::Reconnect,
            Target::Skill(_) | Target::Session(_) | Target::Mark(_) | Target::Command(_) | Target::Found(_) | Target::Task(_) | Target::Limit(..) => {
                Action::Open
            }
            Target::Fact(..) | Target::File(_) | Target::DeadEnd(..) | Target::Rule(..) | Target::Entry(..) if was == row => Action::Forget,
            Target::Toggle(_) => Action::Switch,
            Target::AddTo(_) => return self.start_adding(Some(&target)),
            _ => return,
        };
        self.act(action, target);
        self.settle_screen();
    }

    /// The offer under a list to let the project's part in.
    pub(super) fn screen_trust(&mut self) {
        match &self.overlay {
            Some(Overlay::Screen(s)) if s.current() == Tab::Servers => self.trust_mcp(),
            Some(Overlay::Screen(s)) if s.current() == Tab::Hooks => self.trust_hooks(),
            Some(Overlay::Screen(s)) if s.current() == Tab::Agents => self.trust_agents(),
            _ => {}
        }
    }

    fn act(&mut self, action: Action, target: Target) {
        match (action, target) {
            (Action::Reconnect, Target::Server(i)) => self.reconnect_mcp(i),
            (Action::Trust, Target::Server(_)) => self.trust_mcp(),
            (Action::Switch, Target::Server(i)) => self.switch_mcp(i),
            (Action::Trust, Target::Hook(_)) => self.trust_hooks(),
            (Action::Trust, Target::Agent(_)) => self.trust_agents(),
            (Action::Open, Target::Skill(i)) => self.pick_skill(i),
            (Action::Open, Target::Command(i)) => self.run_listed(i),
            (Action::Open, Target::Found(i)) => self.look_at(i),
            (Action::Open, Target::Session(id)) => {
                self.overlay = None;
                self.resume(id);
            }
            (Action::Open, Target::Mark(id)) => self.rewind(id, true, true),
            (Action::ConversationOnly, Target::Mark(id)) => self.rewind(id, true, false),
            (Action::FilesOnly, Target::Mark(id)) => self.rewind(id, false, true),
            (Action::Diff, Target::Mark(id)) => self.diff_since(Some(id)),
            (Action::Open, Target::Task(i)) => self.show_entry(i),
            (Action::Kill, Target::Shell(id)) => self.kill_shell(id),
            (Action::Open, Target::Limit(account, _)) => self.open_usage_page(account),
            (Action::Refresh, Target::Limit(..)) => self.ask_usage(true),
            (Action::Forget, target @ (Target::Rule(..) | Target::Entry(..))) => self.delete_setting(target),
            (Action::MoveList, target @ Target::Rule(..)) => self.move_setting(target, true),
            (Action::MoveScope, target @ Target::Rule(..)) => self.move_setting(target, false),
            (Action::Switch, Target::Toggle(toggle)) => self.toggle_setting(toggle),
            (Action::Forget, target) => self.forget(target),
            _ => {}
        }
    }

    // ── memory and the trail ────────────────────────────────────────────

    /// Asks once, then forgets the fact, or takes the file or dead end
    /// off the trail.
    fn forget(&mut self, target: Target) {
        let Some(Overlay::Screen(s)) = &mut self.overlay else { return };
        let list = s.list_mut();
        if !list.confirm {
            list.confirm = true;
            return;
        }
        list.confirm = false;
        let trail = agent::trail(&self.store, &self.cwd);
        let (shown, result) = match target {
            Target::Fact(scope, fact) => {
                let result = self.context().forget(scope, &fact);
                (fact, result)
            }
            Target::File(path) => {
                let result = trail.update(|d, _| d.forget_file(&path));
                (path, result)
            }
            Target::DeadEnd(kind, what) => {
                let result = trail.update(|d, _| d.forget_dead_end(kind, &what));
                (what, result)
            }
            _ => return,
        };
        match result {
            Ok(()) => self.toast(t!("forgot: {}", shown), Level::Info),
            Err(e) => self.toast(tr(&format!("{e:#}")), Level::Error),
        }
    }

    // ── skills ──────────────────────────────────────────────────────────

    /// Put `/name ` in the prompt so the user can add what it is for.
    pub(super) fn pick_skill(&mut self, i: usize) {
        if let Some(s) = self.skills.get(i) {
            self.input.set(format!("/{} ", s.name));
            self.overlay = None;
        }
    }

    /// `/name args`: send the skill's instructions with the request, so the
    /// model needs no extra round trip to load them.
    pub(super) fn run_skill(&mut self, skill: &Skill, line: &str, args: &str) {
        let body = match skill.prompt() {
            Ok(b) => b,
            Err(e) => return self.toast(tr(&e), Level::Error),
        };
        let request = if args.is_empty() { "Follow the skill now." } else { args };
        let text = format!("<skill name=\"{}\">\n{body}\n</skill>\n\n{request}", skill.name);
        self.send_input(line.to_owned(), text);
    }

    // ── hooks ───────────────────────────────────────────────────────────

    fn trust_hooks(&mut self) {
        if !self.hooks.untrusted() {
            return;
        }
        match self.hooks.trust_project() {
            Ok(()) => self.toast(t!("project hooks are on"), Level::Info),
            Err(e) => self.toast(t!("could not save trust: {}", tr(&format!("{e:#}"))), Level::Error),
        }
    }

    // ── subagents ───────────────────────────────────────────────────────

    /// Offer the project's subagents, and remember its agent files as
    /// trusted. The task tool lists its agents when a session starts, so a
    /// session that runs keeps the ones it had.
    fn trust_agents(&mut self) {
        if !self.agents.untrusted() {
            return;
        }
        match self.agents.trust_project() {
            Ok(()) if self.session.is_some() => self.toast(t!("project subagents are on from the next session: /new"), Level::Info),
            Ok(()) => self.toast(t!("project subagents are on"), Level::Info),
            Err(e) => self.toast(t!("could not save trust: {}", tr(&format!("{e:#}"))), Level::Error),
        }
    }

    // ── rewind ──────────────────────────────────────────────────────────

    /// Go back to a point, as far as it allows of what was asked.
    fn rewind(&mut self, checkpoint: u32, conversation: bool, files: bool) {
        if self.busy() {
            return self.toast(t!("wait for the turn to end, or stop it with esc, then go back"), Level::Info);
        }
        let Some(mark) = self.marks.iter().find(|m| m.id == checkpoint) else { return };
        let (conversation, files) = (conversation && mark.entry.is_some(), files && mark.files);
        if !conversation && !files {
            let missing = if mark.entry.is_some() { t!("the files were not saved at that point") } else { t!("that point holds files only") };
            return self.toast(missing, Level::Info);
        }
        self.overlay = None;
        self.send(Op::Rewind { id: checkpoint, conversation, files });
    }

    /// Go to an entry of the transcript: scroll it to the top and open it.
    fn show_entry(&mut self, i: usize) {
        self.overlay = None;
        if let Some(Entry { kind: EntryKind::Tool { open, call_id, .. }, rev }) = self.entries.get_mut(i) {
            *open = true;
            *rev += 1;
            let task = call_id.clone();
            self.touch_owned(&task);
        }
        // Where it is is known once it is laid out again, opened.
        self.drawn.goto = Some(i);
    }

    /// End a background command and what it started.
    fn kill_shell(&mut self, id: String) {
        let Some(shells) = self.shells.clone() else { return };
        self.toast(t!("killing {}", id), Level::Info);
        tokio::spawn(async move {
            shells.kill(&id).await;
        });
    }

    /// Show what changed in the files since a point was saved: the one
    /// named, or the first of the session.
    pub(super) fn diff_since(&mut self, mark: Option<u32>) {
        if self.busy() {
            return self.toast(t!("wait for the turn to end: the files are still changing"), Level::Info);
        }
        let mark = match mark {
            Some(id) => self.marks.iter().find(|m| m.id == id),
            None => self.marks.iter().find(|m| m.saved.is_some()),
        };
        let Some((saved, since)) = mark.and_then(|m| Some((m.saved.clone()?, m.text.lines().next().unwrap_or_default().to_owned()))) else {
            return self.toast(t!("the files were not saved at that point · they are inside a git repository only"), Level::Info);
        };
        let Some(shadow) = crate::checkpoints::Shadow::for_dir(self.store.dir(), &self.cwd) else { return };
        let bg = self.bg_tx.clone();
        tokio::spawn(async move {
            let result = shadow.changed_since(&saved).await;
            let _ = bg.send(Bg::Changed { since, result });
        });
    }

    /// The patch is here: something to read, or nothing to say.
    pub(super) fn changed(&mut self, since: String, result: Result<String, String>) {
        match result {
            Err(e) => self.toast(tr(&e), Level::Error),
            Ok(patch) if patch.trim().is_empty() => self.toast(t!("no file has changed since"), Level::Info),
            Ok(patch) => {
                self.overlay = Some(Overlay::Pager(Pager::new(t!("changed since: {}", since), &patch)));
            }
        }
    }

    // ── mcp ─────────────────────────────────────────────────────────────

    /// Start the project's servers, and remember its `.mcp.json` as trusted.
    fn trust_mcp(&mut self) {
        let mcp = self.mcp.clone();
        let Some(file) = mcp.project_file().filter(|_| mcp.untrusted()) else { return };
        let trust = crate::trust::Trust::new(self.store.dir(), crate::trust::project_root(&self.cwd));
        match trust.grant(crate::trust::Kind::Mcp, file) {
            Ok(()) => {
                mcp.trust_project();
                self.toast(t!("project MCP servers are on"), Level::Info);
            }
            Err(e) => self.toast(t!("could not save trust: {}", tr(&format!("{e:#}"))), Level::Error),
        }
    }

    /// Turn a server off, or on again, now and for the next runs.
    fn switch_mcp(&mut self, i: usize) {
        let Some(s) = self.mcp.servers().into_iter().nth(i) else { return };
        let on = s.status == Status::Off;
        if let Err(e) = crate::market::servers::switch(&self.store, &s.name, on) {
            return self.toast(tr(&format!("{e:#}")), Level::Error);
        }
        self.mcp_failed.retain(|n| *n != s.name);
        self.mcp.set_enabled(&s.name, on);
        let said = if on { t!("is on") } else { t!("is off · its tools are gone from new sessions, and fail in this one") };
        self.toast(format!("{} {said}", s.name), Level::Info);
    }

    fn reconnect_mcp(&mut self, i: usize) {
        if let Some(s) = self.mcp.servers().get(i) {
            self.mcp_failed.retain(|n| *n != s.name);
            self.mcp.reconnect(&s.name);
        }
    }

    /// A toast the first time a server fails; /mcp has the details.
    pub(super) fn report_mcp_failures(&mut self) {
        let failed: Vec<String> =
            self.mcp.servers().into_iter().filter(|s| matches!(s.status, Status::Failed(_))).map(|s| s.name).collect();
        let new: Vec<&String> = failed.iter().filter(|n| !self.mcp_failed.contains(n)).collect();
        if !new.is_empty() {
            let names = new.iter().map(|n| n.as_str()).collect::<Vec<_>>().join(", ");
            self.toast(t!("MCP server {} failed · /mcp", names), Level::Error);
        }
        self.mcp_failed = failed;
    }
}
