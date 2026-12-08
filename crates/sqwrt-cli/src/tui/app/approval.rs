//! Answering a call that waits for a yes: once, always (the rules kept in
//! the settings), for this session only, or no; and writing the rules
//! "always" keeps before it keeps them.

use super::*;
use sqwrt_protocol::ApprovalDecision;

/// What the core said of a call it asks about.
#[derive(Debug, Clone, Default)]
pub struct Asked {
    /// The rules "always" would keep.
    pub suggested: Vec<String>,
    /// No rule lifts the question: only this call's yes or no.
    pub forced: bool,
}

/// The rules of an "always" being written before they are kept.
#[derive(Debug, Clone, Default)]
pub struct RulesEdit {
    pub text: String,
    /// Why what is written cannot be kept, said under it.
    pub error: Option<String>,
}

impl App {
    /// What the core said of the call that waits, if one does.
    pub fn asked(&self) -> Option<&Asked> {
        let i = self.awaiting_approval()?;
        match &self.entries[i].kind {
            EntryKind::Tool { call_id, .. } => self.approval_rules.get(call_id),
            _ => None,
        }
    }

    /// The buttons the approval panel has, left to right: "always" when
    /// there are rules to keep, neither it nor "this session" when no rule
    /// lifts the question.
    pub fn approval_choices(&self) -> Vec<Choice> {
        let asked = self.asked().cloned().unwrap_or_default();
        let mut choices = vec![Choice::Allow];
        if !asked.forced && !asked.suggested.is_empty() {
            choices.push(Choice::Always);
        }
        if !asked.forced {
            choices.push(Choice::Session);
        }
        choices.push(Choice::Deny);
        choices
    }

    /// Where the keys of the approval panel are looked up: a question no
    /// rule lifts has only a yes and a no.
    pub fn approval_place(&self) -> Place {
        match self.asked() {
            Some(a) if a.forced => Place::Forced,
            _ => Place::Approval,
        }
    }

    /// Keys while a call waits: the buttons, or the rules being written.
    pub(super) fn on_approval_key(&mut self, key: KeyEvent) {
        if self.approval_edit.is_some() {
            return self.on_rules_edit_key(key);
        }
        let choices = self.approval_choices();
        let n = choices.len();
        let choice = match keymap::action(&[self.approval_place()], key) {
            Some(Action::Left) => return self.approval_choice = (self.approval_choice.min(n - 1) + n - 1) % n,
            Some(Action::Right) => return self.approval_choice = (self.approval_choice.min(n - 1) + 1) % n,
            Some(Action::Open) => choices[self.approval_choice.min(n - 1)],
            Some(Action::Allow) => Choice::Allow,
            Some(Action::AlwaysAllow) => Choice::Always,
            Some(Action::ThisSession) => Choice::Session,
            Some(Action::Deny) => Choice::Deny,
            Some(Action::Edit) => return self.edit_approval_rules(),
            _ => return,
        };
        // A key for a button that is not there does nothing.
        if choices.contains(&choice) {
            self.decide(choice);
        }
    }

    /// Write the rules "always" keeps, starting from the suggested ones.
    fn edit_approval_rules(&mut self) {
        let text = self.asked().map(|a| a.suggested.join(", ")).unwrap_or_default();
        self.approval_edit = Some(RulesEdit { text, error: None });
    }

    fn on_rules_edit_key(&mut self, key: KeyEvent) {
        let Some(edit) = &mut self.approval_edit else { return };
        match keymap::action(&[Place::Edit], key) {
            Some(Action::Back) => self.approval_edit = None,
            Some(Action::ClearFilter) => edit.text.clear(),
            Some(Action::Open) => match read_rules(&edit.text) {
                Ok(rules) => self.answer(Choice::Always, Some(rules)),
                Err(why) => edit.error = Some(why),
            },
            _ => {
                if dialog::edit_query(&mut edit.text, key) {
                    edit.error = None;
                }
            }
        }
    }

    pub(super) fn decide(&mut self, choice: Choice) {
        self.answer(choice, None);
    }

    /// Answer the call that waits; `rules` in place of the suggested ones.
    fn answer(&mut self, choice: Choice, rules: Option<Vec<String>>) {
        let Some(i) = self.awaiting_approval() else { return };
        self.approval_edit = None;
        let entry = &mut self.entries[i];
        let EntryKind::Tool { call_id, tool, state, .. } = &mut entry.kind else { return };
        *state = match choice {
            Choice::Deny => ToolState::Done { ok: false },
            _ => ToolState::Running,
        };
        entry.rev += 1;
        let (call_id, tool) = (call_id.clone(), tool.clone());
        let asked = self.approval_rules.remove(&call_id).unwrap_or_default();
        let rules = rules.unwrap_or(asked.suggested);
        let decision = match choice {
            Choice::Allow => ApprovalDecision::Approve,
            Choice::Always => ApprovalDecision::Always { rules: rules.clone(), save: true },
            Choice::Session => ApprovalDecision::Always { rules: rules.clone(), save: false },
            Choice::Deny => ApprovalDecision::Deny,
        };
        self.send(Op::Approval { call_id, decision });
        match choice {
            Choice::Always => self.save_rules(&rules),
            Choice::Session => {
                // None suggested is the whole tool, for the session.
                let held = if rules.is_empty() { vec![tool] } else { rules };
                for rule in &held {
                    if !self.session_rules.contains(rule) {
                        self.session_rules.push(rule.clone());
                    }
                }
                self.toast(t!("allowed for this session: {}", held.join(", ")), Level::Info);
            }
            Choice::Allow | Choice::Deny => {}
        }
    }

    /// Keep the rules "always" added in the project's settings, so later
    /// sessions, and those running now, allow the same calls.
    fn save_rules(&mut self, rules: &[String]) {
        match self.rules.allow(rules) {
            Ok(()) if rules.is_empty() => {}
            Ok(()) => self.toast(t!("always allowed: {}", rules.join(", ")), Level::Info),
            Err(e) => self.toast(t!("could not save the rules: {}", tr(&format!("{e:#}"))), Level::Error),
        }
    }

    /// How many calls the app holds what the core said of.
    #[cfg(test)]
    pub fn asking(&self) -> usize {
        self.approval_rules.len()
    }

    /// The call is over: what was said of it is no longer needed.
    pub(super) fn forget_asked(&mut self, call_id: &str) {
        self.approval_rules.remove(call_id);
    }
}

/// Rules written one per line or apart by commas, each read; a comma
/// inside a pattern's brackets is part of it.
pub fn read_rules(text: &str) -> Result<Vec<String>, String> {
    let mut rules = Vec::new();
    let (mut depth, mut at) = (0usize, 0);
    let mut take = |piece: &str| {
        let piece = piece.trim();
        if !piece.is_empty() && !rules.iter().any(|r| r == piece) {
            rules.push(piece.to_owned());
        }
    };
    for (i, c) in text.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            '\n' => {
                take(&text[at..i]);
                (depth, at) = (0, i + 1);
            }
            ',' if depth == 0 => {
                take(&text[at..i]);
                at = i + 1;
            }
            _ => {}
        }
    }
    take(&text[at..]);
    if rules.is_empty() {
        return Err(t!("write a rule, such as bash(npm test *)").to_owned());
    }
    for rule in &rules {
        sqwrt_core::Rule::parse(rule).map_err(|e| tr(&e).into_owned())?;
    }
    Ok(rules)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rules_are_read_apart_by_commas_and_lines_but_not_inside_brackets() {
        assert_eq!(read_rules("bash(npm test *), edit(src/**)\nweb_search").unwrap(), ["bash(npm test *)", "edit(src/**)", "web_search"]);
        assert_eq!(read_rules("bash(echo a, b)").unwrap(), ["bash(echo a, b)"]);
        assert_eq!(read_rules(" , ").unwrap_err(), "write a rule, such as bash(npm test *)");
        assert_eq!(read_rules("bash(npm").unwrap_err(), "`bash(npm`: the pattern must end with `)`");
    }
}
