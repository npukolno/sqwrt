//! What the core reports: text, tool calls, and what a turn's end leaves behind.

use super::*;

impl App {
    pub(super) fn push(&mut self, kind: EntryKind) {
        self.entries.push(Entry { kind, rev: 0 });
    }

    /// Said again right after itself, a notice counts up instead.
    pub(super) fn notice(&mut self, text: impl Into<String>, level: Level) {
        let text = text.into();
        match self.entries.last_mut() {
            Some(Entry { kind: EntryKind::Notice { text: last, level: l, times }, rev }) if *last == text && *l == level => {
                *times += 1;
                *rev += 1;
            }
            _ => self.push(EntryKind::Notice { text, level, times: 1 }),
        }
    }

    /// A notice that is not repeated when it is already the last thing shown.
    pub(super) fn nudge(&mut self, text: &str) {
        let repeated = matches!(self.entries.last(), Some(Entry { kind: EntryKind::Notice { text: t, .. }, .. }) if t == text);
        if !repeated {
            self.notice(text, Level::Info);
        }
        self.scroll = 0;
    }

    /// The main session's card for `call_id`.
    pub(super) fn tool_entry(&mut self, call_id: &str) -> Option<&mut Entry> {
        self.owned_entry(None, call_id)
    }

    /// A card by its call id, among the main session's (`owner` None) or one
    /// subagent's; ids are only unique within one session.
    pub(super) fn owned_entry(&mut self, owner: Option<&str>, call_id: &str) -> Option<&mut Entry> {
        self.entries.iter_mut().rev().find(|e| {
            matches!(&e.kind, EntryKind::Tool { call_id: id, owner: o, .. } if id == call_id && o.as_deref() == owner)
        })
    }

    /// Add a card: the main session's at the end, a subagent's right under
    /// its task's card and the subagent's earlier cards.
    pub(super) fn place(&mut self, kind: EntryKind) {
        let owner = match &kind {
            EntryKind::Tool { owner: Some(o), .. } => o.clone(),
            _ => return self.push(kind),
        };
        let belongs = |e: &Entry| match &e.kind {
            EntryKind::Tool { owner: Some(o), .. } => *o == owner,
            EntryKind::Tool { call_id, owner: None, .. } => *call_id == owner,
            _ => false,
        };
        match self.entries.iter().rposition(belongs) {
            Some(i) => {
                self.entries.insert(i + 1, Entry { kind, rev: 0 });
                // The view's cache lines up with the entries by index.
                if self.cache.len() > i + 1 {
                    self.cache.insert(i + 1, Cached::default());
                }
            }
            None => self.push(kind),
        }
    }

    /// Whether `task`'s card has finished and whether it is open.
    pub fn task_card(&self, task: &str) -> (bool, bool) {
        self.entries
            .iter()
            .find_map(|e| match &e.kind {
                EntryKind::Tool { call_id, owner: None, state, open, .. } if call_id == task => {
                    Some((matches!(state, ToolState::Done { .. }), *open))
                }
                _ => None,
            })
            .unwrap_or((true, false))
    }

    /// Count a response's tokens, and their price when the model has one.
    pub(super) fn add_spent(&mut self, tokens: Tokens) {
        self.spent += tokens;
        let price = self.model.as_deref().and_then(|m| self.store.load_config().ok()?.price(m));
        if let Some(p) = price {
            *self.cost.get_or_insert(0.0) += p.usd(&tokens);
        }
    }

    /// The main session's task list, as its latest `todo_write` set it; for
    /// a panel that keeps it in view.
    pub fn todos(&self) -> Vec<(String, TodoStatus)> {
        self.entries
            .iter()
            .rev()
            .find_map(|e| match &e.kind {
                EntryKind::Tool { tool, input, owner: None, state, .. }
                    if tool == "todo_write" && *state != (ToolState::Done { ok: false }) =>
                {
                    sqwrt_tools::builtin::todos(input)
                }
                _ => None,
            })
            .map(|list| list.into_iter().map(|t| (t.content, t.status)).collect())
            .unwrap_or_default()
    }

    /// How many calls the subagent of `task` has made.
    pub fn subagent_calls(&self, task: &str) -> usize {
        self.entries.iter().filter(|e| matches!(&e.kind, EntryKind::Tool { owner: Some(o), .. } if o == task)).count()
    }

    /// Cards of the subagent working for `task`, re-drawn when the task's
    /// card opens, closes or finishes.
    pub(super) fn touch_owned(&mut self, task: &str) {
        for e in &mut self.entries {
            if matches!(&e.kind, EntryKind::Tool { owner: Some(o), .. } if o == task) {
                e.rev += 1;
            }
        }
    }

    /// The thinking that goes on has ended: it took as long as it took.
    fn end_thought(&mut self) {
        for e in self.entries.iter_mut().rev().take(3) {
            if let EntryKind::Thought { since: since @ Some(_), took, .. } = &mut e.kind {
                *took = since.take().map(|at| at.elapsed());
                e.rev += 1;
            }
        }
    }

    /// For a call a running tool makes (a script's): the card of that tool,
    /// which its calls hang under like a subagent's under its task.
    fn calling_tool(&self, kind: &EventKind) -> Option<String> {
        let (EventKind::ApprovalRequest { call_id, .. }
        | EventKind::ToolCallBegin { call_id, .. }
        | EventKind::ToolImages { call_id, .. }
        | EventKind::ToolCallEnd { call_id, .. }) = kind
        else {
            return None;
        };
        if !call_id.starts_with(sqwrt_core::NESTED) {
            return None;
        }
        // Its own calls are known by the cards they already have.
        let known = self.entries.iter().rev().find_map(|e| match &e.kind {
            EntryKind::Tool { call_id: id, owner: Some(owner), .. } if id == call_id => Some(owner.clone()),
            _ => None,
        });
        known.or_else(|| {
            self.entries.iter().rev().find_map(|e| match &e.kind {
                EntryKind::Tool { call_id, owner: None, state: ToolState::Running, .. } => Some(call_id.clone()),
                _ => None,
            })
        })
    }

    /// Approval requests and tool calls, from the main session (`owner`
    /// None) or a subagent.
    pub(super) fn tool_event(&mut self, owner: Option<String>, kind: EventKind) {
        match kind {
            EventKind::ApprovalRequest { call_id, tool, input, reason } => {
                self.tell_desktop(format!("allow {tool}? {}", crate::run::brief(&input)));
                self.approval_choice = 0;
                self.approval_reason = reason;
                self.place(EntryKind::Tool {
                    call_id,
                    tool,
                    input,
                    state: ToolState::AwaitingApproval,
                    output: String::new(),
                    open: false,
                    images: Vec::new(),
                    owner,
                })
            }
            EventKind::ToolCallBegin { call_id, tool, input } => match self.owned_entry(owner.as_deref(), &call_id) {
                Some(Entry { kind: EntryKind::Tool { state, .. }, rev }) => {
                    *state = ToolState::Running;
                    *rev += 1;
                }
                _ => self.place(EntryKind::Tool {
                    call_id,
                    tool,
                    input,
                    state: ToolState::Running,
                    output: String::new(),
                    open: false,
                    images: Vec::new(),
                    owner,
                }),
            },
            EventKind::ToolImages { call_id, images: got } => {
                if let Some(Entry { kind: EntryKind::Tool { images, .. }, rev }) = self.owned_entry(owner.as_deref(), &call_id) {
                    *images = got;
                    *rev += 1;
                }
            }
            EventKind::ToolCallEnd { call_id, output: out, is_error } => {
                match self.owned_entry(owner.as_deref(), &call_id) {
                    Some(Entry { kind: EntryKind::Tool { state, output, .. }, rev }) => {
                        *state = ToolState::Done { ok: !is_error };
                        *output = out;
                        *rev += 1;
                    }
                    _ => self.place(EntryKind::Tool {
                        call_id: call_id.clone(),
                        tool: "tool".into(),
                        input: Value::Null,
                        state: ToolState::Done { ok: !is_error },
                        output: out,
                        open: false,
                        images: Vec::new(),
                        owner: owner.clone(),
                    }),
                }
                if owner.is_none() {
                    self.touch_owned(&call_id);
                }
            }
            _ => {}
        }
    }

    /// Events of a subagent: its tool calls show under its task's card,
    /// hook notes and errors as notices; its text is only for its report.
    pub(super) fn on_child_event(&mut self, task: String, kind: EventKind) {
        match kind {
            k @ (EventKind::ApprovalRequest { .. }
            | EventKind::ToolCallBegin { .. }
            | EventKind::ToolImages { .. }
            | EventKind::ToolCallEnd { .. }) => {
                self.tool_event(Some(task), k)
            }
            EventKind::HookNote { event, text, is_error } => {
                self.notice(format!("{event} hook: {text}"), if is_error { Level::Error } else { Level::Info })
            }
            EventKind::Error { message } => self.notice(message, Level::Error),
            EventKind::Tokens { input, output, cache_read, cache_write } => {
                self.add_spent(Tokens { input, output, cache_read, cache_write })
            }
            _ => {}
        }
    }

    pub fn on_event(&mut self, ev: Event) {
        self.stamp += 1;
        self.take_event(ev);
        self.stamp += 1;
    }

    fn take_event(&mut self, ev: Event) {
        if self.session.as_ref().map(|s| s.id) != Some(ev.session) {
            if let EventKind::SessionStarted { parent: Some(p), call_id: Some(task) } = &ev.kind
                && self.session.as_ref().is_some_and(|s| s.id == *p)
            {
                self.children.insert(ev.session, task.clone());
            }
            if let Some(task) = self.children.get(&ev.session).cloned() {
                self.on_child_event(task, ev.kind);
            }
            return; // or a session we already dropped
        }
        // Anything the response goes on with ends the thinking before it.
        if matches!(
            ev.kind,
            EventKind::TextDelta { .. }
                | EventKind::ApprovalRequest { .. }
                | EventKind::ToolCallBegin { .. }
                | EventKind::TurnComplete
                | EventKind::TurnAborted { .. }
                | EventKind::Retrying { .. }
                | EventKind::Error { .. }
        ) {
            self.end_thought();
        }
        match ev.kind {
            EventKind::SessionStarted { .. } => {}
            EventKind::Thinking { text } => match self.entries.last_mut() {
                Some(Entry { kind: EntryKind::Thought { text: thought, since: Some(_), .. }, rev }) => {
                    thought.push_str(&text);
                    *rev += 1;
                }
                _ => self.push(EntryKind::Thought { text, since: Some(Instant::now()), took: None, open: false }),
            },
            EventKind::TextDelta { text } => match self.entries.last_mut() {
                Some(Entry { kind: EntryKind::Assistant(buf), rev }) => {
                    buf.push_str(&text);
                    *rev += 1;
                }
                _ => self.push(EntryKind::Assistant(text)),
            },
            k @ (EventKind::ApprovalRequest { .. }
            | EventKind::ToolCallBegin { .. }
            | EventKind::ToolImages { .. }
            | EventKind::ToolCallEnd { .. }) => {
                let owner = self.calling_tool(&k);
                self.tool_event(owner, k)
            }
            EventKind::TurnComplete => {
                // A Google account's plan is looked up on its first request.
                self.refresh_plan();
                if self.turns_pending <= 1 {
                    self.tell_desktop(format!("done: {}", self.title().unwrap_or("the turn")));
                }
                self.turn_finished();
                self.flash(Mood::Happy);
            }
            EventKind::TurnAborted { reason } => {
                self.turn_finished();
                // Say why the turn ended: the user, or what went wrong.
                if reason == "interrupted" {
                    self.notice("■ canceled by user", Level::Info);
                } else {
                    self.flash(Mood::Sad);
                    self.tell_desktop(format!("stopped: {}", crate::tui::errors::of_json(&reason).unwrap_or_else(|| reason.clone())));
                    self.notice(format!("■ stopped · {reason}"), Level::Error);
                }
            }
            EventKind::ModeChanged { mode } => self.mode = mode,
            EventKind::EffortChanged { effort } => self.effort = effort,
            EventKind::AccountUsed { account } => {
                self.account = Some(account);
                // Another account has limits of its own.
                self.limits = None;
                self.refresh_plan();
            }
            EventKind::Limits(limits) => self.limits = Some(limits),
            EventKind::Usage { used, window } => self.context = Some((used, window)),
            EventKind::Tokens { input, output, cache_read, cache_write } => {
                self.add_spent(Tokens { input, output, cache_read, cache_write })
            }
            EventKind::Retrying { attempt, of, reason } => {
                // The broken try's text and thinking are not in the history;
                // take them off the screen too. Anything after them is not
                // that try's.
                while matches!(self.entries.last(), Some(Entry { kind: EntryKind::Assistant(_) | EntryKind::Thought { .. }, .. })) {
                    self.entries.pop();
                }
                self.cache.truncate(self.entries.len());
                // One line for the tries of one request, not one each.
                let text = format!("connection dropped · retrying {attempt}/{of} · {reason}");
                match self.entries.last_mut() {
                    Some(Entry { kind: EntryKind::Notice { text: last, times, .. }, rev }) if attempt > 1 && last.starts_with("connection dropped · retrying ") => {
                        (*last, *times) = (text, 1);
                        *rev += 1;
                    }
                    _ => self.notice(text, Level::Info),
                }
            }
            EventKind::Compacting => self.push(EntryKind::Tool {
                call_id: "compact".into(),
                tool: "compacting context".into(),
                input: Value::Null,
                state: ToolState::Running,
                output: String::new(),
                open: false,
                images: Vec::new(),
                owner: None,
            }),
            EventKind::Compacted { summary } => {
                if let Some(Entry { kind: EntryKind::Tool { call_id, tool, state, output, .. }, rev }) =
                    self.tool_entry("compact")
                {
                    // Retire the id so the next compaction gets a card of its own.
                    *call_id = "compacted".into();
                    *tool = "context compacted".into();
                    *state = ToolState::Done { ok: true };
                    *output = summary;
                    *rev += 1;
                }
            }
            EventKind::ModelChanged { model } => {
                self.toast(format!("model → {model}"), Level::Info);
                self.model = Some(model);
                self.account = None;
                self.limits = None;
                self.refresh_plan();
            }
            EventKind::Titled { title } => self.named = Some(title),
            EventKind::HookNote { event, text, is_error } => {
                let level = if is_error { Level::Error } else { Level::Info };
                self.notice(format!("{event} hook: {text}"), level);
            }
            EventKind::Checkpoint { id, files, saved, note } => {
                if let Some(why) = note {
                    self.toast(format!("files not saved for /rewind: {why}"), Level::Error);
                }
                // It stands before the first prompt that has no mark yet.
                let from = self.marks.iter().rev().find_map(|m| m.entry).map_or(self.marks_from, |e| e + 1);
                let prompt = self.entries.iter().enumerate().skip(from).find_map(|(i, e)| match &e.kind {
                    EntryKind::User(text) => Some((i, text.clone())),
                    _ => None,
                });
                if let Some((entry, shown)) = prompt {
                    let text = crate::tui::input::without_images(&shown);
                    self.marks.push(Mark { id, entry: Some(entry), text, files, saved });
                }
            }
            EventKind::Rewound { id, conversation, files, undo } => {
                if conversation {
                    if let Some(Mark { entry: Some(entry), text, .. }) = self.marks.iter().find(|m| m.id == id).cloned() {
                        self.entries.truncate(entry);
                        self.cache.truncate(entry);
                        self.pointer.selection = None;
                        self.scroll = 0;
                        // What was asked there is ready to be asked differently.
                        if self.input.is_empty() {
                            self.input.set(text);
                        }
                    }
                    self.marks.retain(|m| m.id < id);
                    // Back before the first prompt, the next one names it anew.
                    if self.title().is_none() {
                        self.named = None;
                    }
                }
                // One way back from a rewind is enough.
                self.marks.retain(|m| m.entry.is_some());
                if let Some(id) = undo {
                    self.marks.push(Mark { id, entry: None, text: String::new(), files: true, saved: None });
                }
                self.toast(
                    match files.map(|f| f.len()) {
                        None => "went back · the files are as they were".to_owned(),
                        Some(0) => "went back · no file had changed".to_owned(),
                        Some(1) => "went back · 1 file put back · /rewind undoes it".to_owned(),
                        Some(n) => format!("went back · {n} files put back · /rewind undoes it"),
                    },
                    Level::Info,
                );
            }
            EventKind::Error { message } => {
                self.flash(Mood::Sad);
                self.notice(message, Level::Error);
            }
        }
    }

    pub(super) fn turn_finished(&mut self) {
        self.turns_pending = self.turns_pending.saturating_sub(1);
        self.turn_started = (self.turns_pending > 0).then(Instant::now);
        // Cards still spinning were cut off by an interrupt or an error.
        for e in &mut self.entries {
            if let EntryKind::Tool { state: state @ (ToolState::Running | ToolState::AwaitingApproval), call_id, .. } = &mut e.kind {
                *state = ToolState::Done { ok: false };
                if call_id == "compact" {
                    *call_id = "compacted".into();
                }
                e.rev += 1;
            }
        }
    }
}
