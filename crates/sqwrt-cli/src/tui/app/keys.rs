//! Keys and pastes outside the popups, and the commands they run.

use super::*;
use sqwrt_protocol::ApprovalDecision;

impl App {
    pub fn on_terminal(&mut self, ev: TermEvent) {
        // Before, for what was changed outside any handler, and after, for
        // what this one built from the app before it changed it.
        self.stamp += 1;
        self.take_terminal(ev);
        self.stamp += 1;
    }

    fn take_terminal(&mut self, ev: TermEvent) {
        match ev {
            TermEvent::Key(key) if key.kind != KeyEventKind::Release => self.on_key(keymap::held(key)),
            TermEvent::Paste(text) => match &mut self.overlay {
                Some(Overlay::Providers(Providers {
                    view: View::AddProvider(f, _) | View::AddKey(_, f) | View::SignIn(SignIn { paste: f, .. }),
                    ..
                })) => f.paste(&text),
                Some(Overlay::Providers(Providers { view: View::Catalog(q), selected, .. })) => {
                    q.push_str(text.trim());
                    *selected = 0;
                }
                Some(Overlay::Providers(_)) => {}
                Some(Overlay::Models(p)) => {
                    p.query.push_str(text.trim());
                    p.selected = 0;
                }
                Some(Overlay::Palette(p)) => {
                    p.query.push_str(text.trim());
                    p.selected = 0;
                }
                Some(Overlay::Picture(_) | Overlay::Pager(_)) => {}
                None if self.find.is_some() => {
                    if let Some(find) = &mut self.find {
                        find.query.push_str(text.trim());
                        (find.at, find.jump) = (0, true);
                    }
                }
                Some(Overlay::Screen(s)) => {
                    let list = s.list_mut();
                    if list.filtering {
                        list.query.push_str(text.trim());
                        list.refilter();
                    }
                }
                // A file dropped on the terminal arrives as its path; an image
                // copied with nothing else on the clipboard as an empty paste.
                _ if text.trim().is_empty() => self.attach_clipboard(),
                _ => {
                    if !self.attach_paths(&text) {
                        self.input.insert_str(&text)
                    }
                }
            },
            TermEvent::Mouse(m) => self.on_mouse(m),
            TermEvent::FocusGained => self.focused = Some(true),
            TermEvent::FocusLost => self.focused = Some(false),
            _ => {}
        }
    }

    pub(super) fn on_key(&mut self, key: KeyEvent) {
        self.pointer.selection = None;
        let action = keymap::action(&[Place::Prompt], key);

        // The permission mode and the side panel change from anywhere
        // outside a popup, even while a tool waits for approval.
        if self.overlay.is_none() {
            match action {
                Some(Action::CycleMode) => return self.cycle_mode(),
                Some(Action::SidePanel) => return self.toggle_side(),
                _ => {}
            }
        }
        if action == Some(Action::Cancel) {
            if self.overlay.is_some() {
                self.overlay = None;
            } else if self.find.is_some() {
                self.find = None;
            } else if self.busy() {
                self.send(Op::Interrupt);
            } else if !self.input.is_empty() {
                self.input.clear();
            } else {
                self.quit = true;
            }
            return;
        }

        if self.overlay.is_some() {
            self.on_overlay_key(key);
            return;
        }

        if self.awaiting_approval().is_some() {
            let n = APPROVAL_CHOICES.len();
            let decision = match keymap::action(&[Place::Approval], key) {
                Some(Action::Left) => return self.approval_choice = (self.approval_choice + n - 1) % n,
                Some(Action::Right) => return self.approval_choice = (self.approval_choice + 1) % n,
                Some(Action::Open) => APPROVAL_CHOICES[self.approval_choice.min(n - 1)],
                Some(Action::Allow) => Choice::Allow,
                Some(Action::AlwaysAllow) => Choice::Always,
                Some(Action::Deny) => Choice::Deny,
                _ => return,
            };
            return self.decide(decision);
        }

        if self.find.is_some() {
            return self.on_find_key(key);
        }

        // While typing a command, the arrows walk the suggestions and enter runs one.
        let suggestions = self.suggestions().len();
        if suggestions > 0 {
            let choice = self.command_choice.min(suggestions - 1);
            match keymap::action(&[Place::Commands], key) {
                Some(Action::Up) => return self.command_choice = (choice + suggestions - 1) % suggestions,
                Some(Action::Down) => return self.command_choice = (choice + 1) % suggestions,
                Some(Action::Open) => return self.run_suggestion(choice),
                Some(Action::Complete) => {
                    match self.suggestions().into_iter().nth(choice) {
                        Some((path, _)) if self.input.mention().is_some() => self.input.complete_mention(&path),
                        Some((cmd, _)) => self.input.set(format!("{cmd} ")),
                        None => {}
                    }
                    return;
                }
                _ => {}
            }
        }
        match action {
            Some(Action::Stop) if self.busy() => self.send(Op::Interrupt),
            Some(Action::Newline) => self.input.newline(),
            Some(Action::Send) => self.submit(),
            Some(Action::Models) => self.open_models(),
            Some(Action::Palette) => self.open_palette(),
            Some(Action::Editor) => self.wants_editor = true,
            Some(Action::Find) => self.find = Some(Find::default()),
            Some(Action::PrevPrompt) => self.jump_prompt(false),
            Some(Action::NextPrompt) => self.jump_prompt(true),
            Some(Action::PasteImage) => self.attach_clipboard(),
            Some(Action::Effort) => self.open_effort(),
            Some(Action::ExpandTools) => self.expand_tools = !self.expand_tools,
            Some(Action::Quit) if self.input.is_empty() => self.quit = true,
            Some(Action::ScrollUp) => self.scroll += 10,
            Some(Action::ScrollDown) => self.scroll = self.scroll.saturating_sub(10),
            // A tab with nothing to complete is not typed into the prompt.
            Some(Action::Complete) => {}
            _ => {
                if self.input.handle(key) {
                    // ↑ and ↓ only look through the history.
                    if !matches!(key.code, KeyCode::Up | KeyCode::Down) {
                        self.drop_unnamed();
                    }
                    self.command_choice = 0;
                    if self.input.mention().is_some() {
                        self.list_files();
                    }
                }
            }
        }
    }

    /// Keys while the transcript is searched: they go to the search box.
    fn on_find_key(&mut self, key: KeyEvent) {
        let Some(find) = &mut self.find else { return };
        match keymap::action(&[Place::Find], key) {
            Some(Action::Back) => self.find = None,
            // Around the ends: after the last comes the first.
            Some(Action::Down) => (find.at, find.jump) = (if find.at + 1 >= find.count { 0 } else { find.at + 1 }, true),
            Some(Action::Up) => (find.at, find.jump) = (if find.at == 0 { find.count.saturating_sub(1) } else { find.at - 1 }, true),
            Some(Action::ClearFilter) => {
                find.query.clear();
                find.at = 0;
            }
            _ => {
                if dialog::edit_query(&mut find.query, key) {
                    (find.at, find.jump) = (0, true);
                }
            }
        }
    }

    /// Scroll to the prompt before the first line in view, or to the one
    /// after it; past the last one, back to the newest output.
    fn jump_prompt(&mut self, forward: bool) {
        let Outline { total, height, prompts, .. } = &self.drawn.outline;
        let top = total.saturating_sub(height + self.scroll);
        let line = if forward { prompts.iter().find(|l| **l > top) } else { prompts.iter().rev().find(|l| **l < top) };
        self.scroll = match line {
            Some(line) => total.saturating_sub(height + line),
            None if forward => 0,
            None => total.saturating_sub(*height),
        };
    }

    pub(super) fn run_suggestion(&mut self, i: usize) {
        match self.suggestions().into_iter().nth(i) {
            // A file is named and the prompt goes on.
            Some((path, _)) if self.input.mention().is_some() => self.input.complete_mention(&path),
            Some((cmd, _)) => {
                self.input.submit();
                self.command(&cmd);
            }
            None => {}
        }
    }

    /// The modes shift+tab walks through; bypass only after --yolo.
    pub fn modes(&self) -> Vec<Mode> {
        let mut modes = vec![Mode::Default, Mode::Auto, Mode::Plan];
        if self.yolo {
            modes.push(Mode::Bypass);
        }
        modes
    }

    pub(super) fn cycle_mode(&mut self) {
        let modes = self.modes();
        let i = modes.iter().position(|m| *m == self.mode).map_or(0, |i| (i + 1) % modes.len());
        self.set_mode(modes[i]);
    }

    pub(super) fn set_mode(&mut self, mode: Mode) {
        self.mode = mode;
        self.send(Op::SetMode { mode });
        // Whole, so that the mode's name is said as the language says it.
        let said = match mode {
            Mode::Default => t!("default · asks before writing or running commands"),
            Mode::Auto => t!("auto · runs what looks safe, asks before risky commands"),
            Mode::Plan => t!("plan · read-only: the agent investigates and proposes a plan"),
            Mode::Bypass => t!("bypass permissions · everything runs without asking"),
        };
        self.toast(said, Level::Info);
    }

    pub(super) fn decide(&mut self, choice: Choice) {
        let Some(i) = self.awaiting_approval() else { return };
        let entry = &mut self.entries[i];
        if let EntryKind::Tool { call_id, state, .. } = &mut entry.kind {
            *state = match choice {
                Choice::Deny => ToolState::Done { ok: false },
                _ => ToolState::Running,
            };
            entry.rev += 1;
            let call_id = call_id.clone();
            let suggested = self.approval_rules.remove(&call_id).unwrap_or_default();
            let decision = match choice {
                Choice::Allow => ApprovalDecision::Approve,
                Choice::Always => ApprovalDecision::Always { rules: suggested.clone(), save: true },
                Choice::Deny => ApprovalDecision::Deny,
            };
            self.send(Op::Approval { call_id, decision });
            if choice == Choice::Always {
                self.save_rules(&suggested);
            }
        }
    }

    /// Keep the rules "always" added in the project's settings, so later
    /// sessions, and those running now, allow the same calls.
    fn save_rules(&mut self, rules: &[String]) {
        match self.rules.allow(rules) {
            Ok(()) if rules.is_empty() => {}
            Ok(()) => self.toast(crate::i18n::t!("always allowed: {}", rules.join(", ")), Level::Info),
            Err(e) => self.toast(crate::i18n::t!("could not save the rules: {}", format!("{e:#}")), Level::Error),
        }
    }

    pub(super) fn submit(&mut self) {
        let text = self.input.text().trim().to_owned();
        if text.is_empty() {
            return;
        }
        if let Some(command) = text.strip_prefix('!').map(str::trim).filter(|c| !c.is_empty()) {
            self.input.submit();
            return self.run_aside(command);
        }
        if text.starts_with('/') {
            self.input.submit();
            self.command(&text);
            return;
        }
        // `# fact` remembers for this folder, `## fact` everywhere.
        if let Some(rest) = text.strip_prefix('#') {
            let (scope, fact) = match rest.strip_prefix('#') {
                Some(f) => (Scope::Global, f),
                None => (Scope::Project, rest),
            };
            match self.context().remember(scope, fact) {
                Ok(()) => {
                    self.input.submit();
                    let said = match scope {
                        Scope::Project => t!("remembered (project) · next session sees it · /memory"),
                        Scope::Global => t!("remembered (global) · next session sees it · /memory"),
                    };
                    self.toast(said, Level::Info);
                }
                Err(e) => self.toast(tr(&format!("{e:#}")), Level::Error),
            }
            return;
        }
        if self.session.is_none() {
            // Keep what was typed; it can be sent once a model is there.
            if self.has_providers {
                self.nudge(t!("pick a model first — /model"));
                self.open_models();
            } else {
                self.nudge(t!("add a provider first — /providers"));
            }
            return;
        }
        let text = self.input.submit();
        self.send_input(text.clone(), text);
    }

    pub(super) fn compact(&mut self, focus: &str) {
        if self.session.is_none() {
            return self.nudge(t!("nothing to compact yet"));
        }
        let focus = (!focus.is_empty()).then(|| focus.to_owned());
        self.send(Op::Compact { focus });
        self.turns_pending += 1;
        self.turn_started.get_or_insert_with(Instant::now);
    }

    /// Show `display` in the transcript and send `text` to the model.
    pub(super) fn send_input(&mut self, display: String, text: String) {
        if self.session.is_none() {
            return self.nudge(if self.has_providers { t!("pick a model first — /model") } else { t!("add a provider first — /providers") });
        }
        // The pictures go as the prompt names them, numbered as it does.
        let attached = std::mem::take(&mut self.attachments);
        let (_, display) = super::attach::named_images(&display, &attached);
        let (images, text) = super::attach::named_images(&text, &attached);
        // What the user ran meanwhile goes first, so the prompt can speak of it.
        let text = std::mem::take(&mut self.asides).into_iter().chain([text]).collect::<Vec<_>>().join("\n\n");
        self.push(EntryKind::User(display));
        self.send(Op::UserInput { text, images });
        self.turns_pending += 1;
        self.turn_started.get_or_insert_with(Instant::now);
        self.scroll = 0;
    }

    pub(super) fn command(&mut self, line: &str) {
        let (cmd, arg) = line.split_once(' ').map_or((line, ""), |(c, a)| (c, a.trim()));
        // What it was called before, for fingers that remember.
        let cmd = if cmd == "/clear" { "/new" } else { cmd };
        // Built-ins and skills, by full name or a unique prefix: `/mo` → `/model`.
        let names: Vec<String> =
            COMMANDS.iter().map(|(c, _)| c.to_string()).chain(self.skills.iter().map(|s| format!("/{}", s.name))).collect();
        let prefixed: Vec<&String> = names.iter().filter(|n| n.starts_with(cmd)).collect();
        let resolved = match prefixed.as_slice() {
            _ if names.iter().any(|n| n == cmd) => cmd.to_owned(),
            [one] => (*one).clone(),
            _ => return self.toast(t!("unknown command {} — /help", cmd), Level::Error),
        };
        if let Some(skill) = self.skills.iter().find(|s| resolved.strip_prefix('/') == Some(s.name.as_str())).cloned() {
            let shown = if arg.is_empty() { resolved.clone() } else { format!("{resolved} {arg}") };
            return self.run_skill(&skill, &shown, arg);
        }
        let Some(cmd) = COMMANDS.iter().map(|(c, _)| *c).find(|c| *c == resolved) else { return };
        match cmd {
            "/model" if !arg.is_empty() => self.select_model(arg.to_owned()),
            "/model" => self.open_models(),
            "/effort" if !arg.is_empty() => self.effort_command(arg),
            "/effort" => self.open_effort(),
            "/providers" => self.open_providers(),
            "/new" => self.new_session(),
            "/compact" => self.compact(arg),
            "/resume" => self.open_screen(Tab::History, |t| matches!(t, Target::Session(_))),
            "/rewind" => self.open_screen(Tab::History, |t| matches!(t, Target::Mark(_))),
            "/expand" => self.expand_tools = !self.expand_tools,
            "/diff" => self.diff_since(None),
            "/tasks" => self.open_screen(Tab::Subagents, |_| true),
            "/usage" => self.open_screen(Tab::Limits, |_| true),
            "/stats" => self.open_screen(Tab::Activity, |_| true),
            "/copy" => self.copy_reply(),
            "/export" => self.export(arg),
            "/lang" if !arg.is_empty() => self.lang_command(arg),
            "/lang" => self.open_lang(),
            "/help" => self.open_screen(Tab::Commands, |_| true),
            "/memory" => self.open_screen(Tab::Memory, |t| matches!(t, Target::Fact(..))),
            "/trail" => self.open_screen(Tab::Memory, |t| matches!(t, Target::File(_) | Target::DeadEnd(..))),
            "/skills" => self.open_screen(Tab::Skills, |_| true),
            "/mcp" => self.open_screen(Tab::Servers, |_| true),
            "/agents" => self.open_screen(Tab::Agents, |_| true),
            "/hooks" => self.open_screen(Tab::Hooks, |_| true),
            "/discover" => self.open_screen(Tab::Discover, |_| true),
            "/quit" => self.quit = true,
            _ => {}
        }
    }
}
