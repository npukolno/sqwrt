//! What the frontends (the TUI, the line-mode runner and the ACP server)
//! read alike out of the core's events: whose an event is, what a tool call
//! is about, and the question a call that needs a yes asks. Each frontend
//! words and colours them its own way. What they say is in the user's
//! language; tool names and what the call carries stay as they are.

use std::collections::HashMap;

use serde_json::Value;
use sqwrt_protocol::{Event, EventKind, SessionId};
use sqwrt_tools::builtin::{TodoStatus, todos};

use crate::i18n::t;
use crate::text::cut;

/// Whose an event is.
#[derive(Debug, PartialEq)]
pub enum Whose<'a> {
    /// The main session's: the one the user talks to.
    Main,
    /// A subagent's, with the main session's `task` call that started it.
    Child(&'a str),
    /// A session no longer followed (one left behind by `/new`), or one
    /// that is no subagent of the main session.
    Other,
}

/// The main session's subagents, by the `task` call that started each.
#[derive(Debug, Default)]
pub struct Family(HashMap<SessionId, String>);

impl Family {
    /// Whose `ev` is, when `main` is the main session; a subagent is known
    /// from the event it starts with.
    pub fn whose(&mut self, main: Option<SessionId>, ev: &Event) -> Whose<'_> {
        if main == Some(ev.session) {
            return Whose::Main;
        }
        if let EventKind::SessionStarted { parent: Some(p), call_id: Some(task) } = &ev.kind
            && main == Some(*p)
        {
            self.0.insert(ev.session, task.clone());
        }
        self.0.get(&ev.session).map_or(Whose::Other, |task| Whose::Child(task))
    }

    /// The `task` calls whose subagents were seen.
    pub fn tasks(&self) -> impl Iterator<Item = &str> {
        self.0.values().map(String::as_str)
    }
}

/// What a tool call is about, read from its input.
#[derive(Debug, PartialEq)]
pub enum About<'a> {
    /// A subagent's task: its kind, when named, and what it is for.
    Task { kind: Option<&'a str>, description: &'a str },
    /// A task list, with how much of it is done.
    Todos { done: usize, of: usize },
    /// A script, whole.
    Script(&'a str),
    /// A shell command; `background` when it goes on without being waited for.
    Command { command: &'a str, background: bool },
    /// A search (grep, glob), and where.
    Search { pattern: &'a str, path: Option<&'a str> },
    /// A file's text replaced by other text.
    Edit { path: &'a str, old: &'a str, new: &'a str },
    /// A file written whole.
    Write { path: &'a str, content: &'a str },
    /// A file or folder.
    Path(&'a str),
    /// What a fetch or a search of the web sends out: the URL or the query.
    Out(&'a str),
    /// The background command a call reads or stops, by its id.
    Shell(&'a str),
    /// No input, or one without fields: a screenshot takes none.
    Nothing,
    /// Anything else, as it came.
    Other(&'a Value),
}

/// What `input` is about.
pub fn about(input: &Value) -> About<'_> {
    let field = |k: &str| input.get(k).and_then(|v| v.as_str());
    if let Some(description) = field("description").filter(|_| input.get("prompt").is_some()) {
        return About::Task { kind: field("subagent_type"), description };
    }
    if let Some(list) = todos(input) {
        return About::Todos { done: list.iter().filter(|t| t.status == TodoStatus::Completed).count(), of: list.len() };
    }
    if let Some(code) = field("code") {
        return About::Script(code);
    }
    if let Some(command) = field("command") {
        return About::Command { command, background: input.get("background") == Some(&Value::Bool(true)) };
    }
    if let Some(pattern) = field("pattern") {
        return About::Search { pattern, path: field("path") };
    }
    if let Some(path) = field("path") {
        return match (field("old_string"), field("new_string"), field("content")) {
            (Some(old), Some(new), _) => About::Edit { path, old, new },
            (_, _, Some(content)) => About::Write { path, content },
            _ => About::Path(path),
        };
    }
    if input.is_null() || input.as_object().is_some_and(|o| o.is_empty()) {
        return About::Nothing;
    }
    match (field("url").or(field("query")), field("id")) {
        (Some(out), _) => About::Out(out),
        (None, Some(id)) => About::Shell(id),
        (None, None) => About::Other(input),
    }
}

/// The most of a call that [`brief`] shows, in characters.
const BRIEF_LEN: usize = 121;

/// A call in one line, without its tool's name: `cargo test`,
/// `explore · find the auth code`, `2/5 done`; empty for a call without input.
pub fn brief(input: &Value) -> String {
    let s = match about(input) {
        About::Task { kind: Some(kind), description } => return format!("{kind} · {description}"),
        About::Task { kind: None, description } => return description.to_owned(),
        // The TUI draws the list itself.
        About::Todos { done, of } => return t!("{}/{} done", done, of),
        // A script: its first line.
        About::Script(code) => code.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or_default().to_owned(),
        // Like a shell's trailing `&`.
        About::Command { command, background: true } => format!("{command} &"),
        About::Command { command, background: false } => command.to_owned(),
        About::Search { pattern, path: Some(path) } => format!("{pattern}{}{path}", t!("  in ")),
        About::Search { pattern, path: None } => pattern.to_owned(),
        About::Edit { path, .. } | About::Write { path, .. } | About::Path(path) => path.to_owned(),
        About::Out(s) | About::Shell(s) => s.to_owned(),
        About::Nothing => String::new(),
        About::Other(input) => input.to_string(),
    };
    cut(&s, BRIEF_LEN)
}

/// A call with its tool's name: `bash cargo test`, or `screenshot` alone.
pub fn title(tool: &str, input: &Value) -> String {
    match brief(input) {
        b if b.is_empty() => tool.to_owned(),
        b => format!("{tool} {b}"),
    }
}

/// What a call that needs a yes asks; what the call is about goes after it.
pub fn question(tool: &str) -> String {
    t!("allow {}?", tool)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_call_is_told_by_what_it_is_about() {
        assert_eq!(title("bash", &json!({ "command": "cargo test" })), "bash cargo test");
        assert_eq!(brief(&json!({ "command": "sleep 9", "background": true })), "sleep 9 &");
        assert_eq!(brief(&json!({ "description": "find auth", "prompt": "…", "subagent_type": "explore" })), "explore · find auth");
        assert_eq!(brief(&json!({ "pattern": "fn main", "path": "src" })), "fn main  in src");
        assert_eq!(brief(&json!({ "code": "\n  let x = 1;\nlet y = 2;" })), "let x = 1;");
        assert_eq!(brief(&json!({ "todos": [{ "content": "a", "status": "completed" }, { "content": "b", "status": "pending" }] })), "1/2 done");
        assert_eq!(about(&json!({ "path": "a.rs", "old_string": "x", "new_string": "y" })), About::Edit { path: "a.rs", old: "x", new: "y" });
        assert_eq!(about(&json!({ "path": "a.rs", "content": "x" })), About::Write { path: "a.rs", content: "x" });
        assert_eq!(about(&json!({ "id": "b1" })), About::Shell("b1"));
        assert_eq!(title("screenshot", &json!({})), "screenshot");
        assert_eq!(brief(&json!({ "n": 1 })), r#"{"n":1}"#);
        assert_eq!(brief(&json!({ "command": "x".repeat(200) })).chars().count(), BRIEF_LEN);
    }

    #[test]
    fn what_a_call_is_about_in_russian() {
        let _ru = crate::i18n::scoped(crate::i18n::Lang::Ru);
        assert_eq!(question("bash"), "разрешить bash?");
        assert_eq!(brief(&json!({ "pattern": "fn main", "path": "src" })), "fn main  в src");
        assert_eq!(brief(&json!({ "todos": [{ "content": "a", "status": "completed" }, { "content": "b", "status": "pending" }] })), "готово 1/2");
        assert_eq!(title("bash", &json!({ "command": "cargo test" })), "bash cargo test", "tools and commands stay");
    }

    #[test]
    fn a_subagent_is_known_by_the_session_it_starts() {
        let (main, child, stranger) = (SessionId::new(), SessionId::new(), SessionId::new());
        let ev = |session, kind| Event { session, kind };
        let mut family = Family::default();
        assert_eq!(family.whose(Some(main), &ev(main, EventKind::TurnComplete)), Whose::Main);
        let started = EventKind::SessionStarted { parent: Some(main), call_id: Some("t1".into()) };
        assert_eq!(family.whose(Some(main), &ev(child, started)), Whose::Child("t1"));
        assert_eq!(family.whose(Some(main), &ev(child, EventKind::TurnComplete)), Whose::Child("t1"));
        assert_eq!(family.whose(Some(main), &ev(stranger, EventKind::TurnComplete)), Whose::Other);
        // After `/new`, the old session and its subagents are no one's.
        assert_eq!(family.whose(Some(stranger), &ev(main, EventKind::TurnComplete)), Whose::Other);
        assert_eq!(family.tasks().collect::<Vec<_>>(), ["t1"]);
    }
}
