//! Starting, switching and resuming sessions.

use super::*;

impl App {
    pub(super) fn start_session(&mut self, model_ref: &str) -> bool {
        match agent::build(self.resolver.clone(), &self.shared(), model_ref, self.cwd.clone()) {
            Ok(mut agent) => {
                agent.mode = self.mode;
                self.effort = agent.effort;
                self.shells = Some(agent.ctx.shells.clone());
                self.session = Some(agent.spawn(self.events_tx.clone(), None));
                self.model = Some(model_ref.to_owned());
                self.account = None;
                self.refresh_plan();
                true
            }
            Err(e) => {
                self.notice(tr(&format!("{e:#}")), Level::Error);
                false
            }
        }
    }

    pub(super) fn new_session(&mut self) {
        self.session = None; // dropping the handle ends the old session
        self.started = SystemTime::now();
        self.named = None;
        self.entries.truncate(1);
        self.marks.clear();
        self.marks_from = 1;
        self.context = None;
        self.spent = Tokens::default();
        self.limits = None;
        self.cost = None;
        self.cache.clear();
        self.turns_pending = 0;
        self.turn_started = None;
        self.scroll = 0;
        // A new session has its own: nothing waits, nothing is allowed yet.
        self.approval_rules.clear();
        self.approval_edit = None;
        self.session_rules.clear();
        self.asides.clear();
        self.look_around();
        if let Some(model) = self.model.clone() {
            self.start_session(&model);
        }
    }

    pub(super) fn send(&mut self, op: Op) {
        if let Some(s) = &self.session {
            let _ = s.ops.send(op);
        }
    }

    /// Stop the turn that is running, as esc does.
    pub fn interrupt(&mut self) {
        if self.busy() {
            self.send(Op::Interrupt);
            self.toast(t!("interrupted by `sqwrt stop`"), Level::Info);
        }
    }

    pub(super) fn select_model(&mut self, model_ref: String) {
        if let Err(e) = self.save_default(&model_ref) {
            self.toast(t!("could not save default model: {}", tr(&format!("{e:#}"))), Level::Error);
        }
        if self.session.is_some() {
            if let Some(note) = self.switch_note(&model_ref) {
                self.notice(note, Level::Info);
            }
            self.send(Op::SetModel { model: model_ref });
        } else if self.start_session(&model_ref) {
            self.toast(t!("model → {}", model_ref), Level::Info);
        }
    }

    /// What changing to `model_ref` in the middle of a conversation costs,
    /// for the transcript; None when nothing was said yet or it is the
    /// model already in use.
    pub(super) fn switch_note(&self, model_ref: &str) -> Option<String> {
        let (used, _) = self.context.filter(|(used, _)| *used > 0)?;
        if self.model.as_deref() == Some(model_ref) {
            return None;
        }
        let mut note = t!(
            "switching to {}: it reads the conversation so far (~{} tokens) anew, at full price, since \
             nothing of it is in its prompt cache, and the reasoning the earlier model kept is not passed on.",
            model_ref,
            super::super::side::tokens(used)
        );
        // The same limit the session compacts at, for a reply of the usual size.
        let window = agent::window(&self.store, model_ref);
        if window.is_some_and(|w| used > w / 5 * 4) {
            note.push_str(t!(" It is more than the new model's context holds, so it will be compacted first."));
        }
        Some(note)
    }

    pub(super) fn save_default(&self, model_ref: &str) -> anyhow::Result<()> {
        let mut config = self.store.load_config()?;
        config.default_model = Some(model_ref.to_owned());
        self.store.save_config(&config)
    }

    /// Load a saved session, show it, and carry on talking in it.
    pub(super) fn resume(&mut self, id: SessionId) {
        let Some(model) = self.model.clone() else {
            self.nudge(t!("pick a model first — /model"));
            return self.open_models();
        };
        let sessions = agent::sessions(&self.store, &self.cwd);
        let history = match sessions.load(id) {
            Ok(h) => h,
            Err(e) => return self.toast(tr(&format!("{e:#}")), Level::Error),
        };
        let mut agent = match agent::build(self.resolver.clone(), &self.shared(), &model, self.cwd.clone()) {
            Ok(a) => a,
            Err(e) => return self.toast(tr(&format!("{e:#}")), Level::Error),
        };
        agent.mode = self.mode;
        self.effort = agent.effort;
        self.shells = Some(agent.ctx.shells.clone());
        self.session = Some(agent.resume(self.events_tx.clone(), id, history.clone()));
        self.named = sessions.title(id);
        self.entries.truncate(1);
        self.context = None;
        self.spent = Tokens::default();
        self.limits = None;
        self.cost = None;
        self.cache.clear();
        self.turns_pending = 0;
        self.turn_started = None;
        self.scroll = 0;
        // A new session has its own: nothing waits, nothing is allowed yet.
        self.approval_rules.clear();
        self.approval_edit = None;
        self.session_rules.clear();
        for kind in replay(&history) {
            self.push(kind);
        }
        self.marks.clear();
        self.marks_from = self.entries.len();
        let prompts = history.iter().filter_map(crate::sessions::prompt).count();
        self.toast(plural(prompts as u64, "resumed · {} prompt", "resumed · {} prompts"), Level::Info);
    }
}

/// Transcript entries for a saved conversation: prompts, replies, and tool
/// cards with their results.
fn replay(history: &[Message]) -> Vec<EntryKind> {
    let mut out: Vec<EntryKind> = Vec::new();
    for m in history {
        // Pictures of this message so far, to number the next one.
        let mut pictures = 0;
        for block in &m.content {
            match (m.role, block) {
                (Role::User, ContentBlock::Text { text }) => out.push(EntryKind::User(text.clone())),
                (Role::Assistant, ContentBlock::Text { text }) => out.push(EntryKind::Assistant(text.clone())),
                // Until its result shows up it never finished.
                (_, ContentBlock::ToolUse { id, name, input }) => {
                    out.push(EntryKind::card(id, name, input.clone(), ToolState::Done { ok: false }, None).printed(t!("interrupted")))
                }
                // What it showed of its thinking; how long it took is not kept.
                (_, ContentBlock::Reasoning(r)) if !r.text.trim().is_empty() => {
                    out.push(EntryKind::Thought { text: r.text.clone(), since: None, took: None, open: false });
                }
                (_, ContentBlock::Reasoning(_)) => {}
                // A picture a tool handed over shows in its card, not as one the user attached.
                (_, ContentBlock::Image(image)) if m.content.iter().any(|b| matches!(b, ContentBlock::ToolResult { .. })) => {
                    let result = m.content.iter().rev().find_map(|b| match b {
                        ContentBlock::ToolResult { tool_use_id, .. } => Some(tool_use_id),
                        _ => None,
                    });
                    let card = out.iter_mut().rev().find_map(|e| match e {
                        EntryKind::Tool { call_id, images, .. } if Some(&*call_id) == result => Some(images),
                        _ => None,
                    });
                    if let Some(images) = card {
                        images.push(image.clone());
                    }
                }
                (_, ContentBlock::Image(_)) => {
                    pictures += 1;
                    let label = image_label(pictures);
                    match out.last_mut() {
                        // Named where the prompt named it; a prompt of before
                        // that did not gets the name on a line of its own.
                        Some(EntryKind::User(text)) if crate::tui::input::images_in(text).contains(&label.as_str()) => {}
                        Some(EntryKind::User(text)) => text.push_str(&format!("\n{label}")),
                        _ => out.push(EntryKind::User(label)),
                    }
                }
                (_, ContentBlock::ToolResult { tool_use_id, content, is_error }) => {
                    let card = out.iter_mut().rev().find_map(|e| match e {
                        EntryKind::Tool { call_id, state, output, .. } if call_id == tool_use_id => Some((state, output)),
                        _ => None,
                    });
                    if let Some((state, output)) = card {
                        *state = ToolState::Done { ok: !is_error };
                        *output = content.clone();
                    }
                }
            }
        }
    }
    out
}
