//! Hooks: shell commands run at points of the agent loop, configured the way
//! Claude Code does it, so its hook scripts work here.
//!
//! ```json
//! { "hooks": { "PreToolUse": [
//!     { "matcher": "Bash|Edit", "hooks": [{ "type": "command", "command": "./check.sh", "timeout": 30 }] }
//! ] } }
//! ```
//!
//! They come from `$SQWRT_HOME/settings.json` (yours, always on) and the
//! project's `.sqwrt/settings.json` and `.sqwrt/settings.local.json`. A
//! project's hooks are code from the repository, so they stay off until the
//! user trusts them; changing them asks again.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::RwLock;
use std::time::Duration;

use futures::future::{BoxFuture, join_all};
use regex::Regex;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sqwrt_core::{HookEvent, HookOutcome, Hooks, Permission};
use sqwrt_protocol::SessionId;
use tokio::io::AsyncWriteExt;

use crate::sessions::project_dir;
use crate::trust::{Kind, Trust};

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(60);
const EVENTS: [&str; 7] =
    ["SessionStart", "UserPromptSubmit", "PreToolUse", "PostToolUse", "Stop", "SubagentStop", "PreCompact"];

/// sqwrt's tools under the names Claude Code gives its own, so matchers
/// and scripts written for it work unchanged.
fn claude_name(tool: &str) -> Option<&'static str> {
    Some(match tool {
        "bash" => "Bash",
        "edit" => "Edit",
        "write_file" => "Write",
        "read_file" => "Read",
        "grep" => "Grep",
        "glob" => "Glob",
        "task" => "Task",
        "web_fetch" => "WebFetch",
        "web_search" => "WebSearch",
        "todo_write" => "TodoWrite",
        "bash_output" => "BashOutput",
        "kill_shell" => "KillShell",
        _ => return None,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    User,
    Project,
}

#[derive(Debug, Clone)]
pub struct Hook {
    pub event: String,
    pub matcher: String,
    regex: Option<Regex>,
    pub command: String,
    pub timeout: Duration,
    pub scope: Scope,
    /// Off: a project hook the user has not trusted yet.
    pub active: bool,
}

#[derive(Deserialize)]
struct Settings {
    #[serde(default)]
    hooks: BTreeMap<String, Vec<Group>>,
}

#[derive(Deserialize)]
struct Group {
    #[serde(default)]
    matcher: String,
    #[serde(default)]
    hooks: Vec<Command>,
}

#[derive(Deserialize)]
struct Command {
    #[serde(default, rename = "type")]
    kind: Option<String>,
    #[serde(default)]
    command: String,
    timeout: Option<f64>,
}

#[derive(Default)]
struct Loaded {
    hooks: Vec<Hook>,
    errors: Vec<String>,
    /// The project's hooks as one text, when it has any: what trust is given to.
    project: Option<String>,
}

pub struct HookRunner {
    home: PathBuf,
    cwd: PathBuf,
    root: PathBuf,
    loaded: RwLock<Loaded>,
}

impl HookRunner {
    pub fn load(home: &Path, cwd: &Path) -> Self {
        let root = cwd.ancestors().find(|d| d.join(".git").exists()).unwrap_or(cwd).to_owned();
        let runner = Self { home: home.to_owned(), cwd: cwd.to_owned(), root, loaded: RwLock::default() };
        runner.reload();
        runner
    }

    pub fn reload(&self) {
        let mut loaded = Loaded::default();
        let mut project_raw = Vec::new();
        let files = [
            (self.home.join("settings.json"), Scope::User),
            (self.root.join(".sqwrt/settings.json"), Scope::Project),
            (self.root.join(".sqwrt/settings.local.json"), Scope::Project),
        ];
        for (path, scope) in files {
            let Ok(text) = std::fs::read_to_string(&path) else { continue };
            let settings: Settings = match serde_json::from_str(&text) {
                Ok(s) => s,
                Err(e) => {
                    loaded.errors.push(format!("{}: {e}", path.display()));
                    continue;
                }
            };
            for (event, groups) in settings.hooks {
                if !EVENTS.contains(&event.as_str()) {
                    loaded.errors.push(format!("{}: sqwrt has no `{event}` hook", path.display()));
                    continue;
                }
                for g in groups {
                    let regex = match g.matcher.as_str() {
                        "" | "*" => None,
                        m => match Regex::new(&format!("^(?:{m})$")) {
                            Ok(r) => Some(r),
                            Err(e) => {
                                loaded.errors.push(format!("{}: matcher `{m}`: {e}", path.display()));
                                continue;
                            }
                        },
                    };
                    for c in g.hooks {
                        if c.kind.as_deref().is_some_and(|k| k != "command") || c.command.trim().is_empty() {
                            loaded.errors.push(format!("{}: only `command` hooks are supported", path.display()));
                            continue;
                        }
                        if scope == Scope::Project {
                            project_raw.push(format!("{event}\0{}\0{}\0{:?}", g.matcher, c.command, c.timeout));
                        }
                        loaded.hooks.push(Hook {
                            event: event.clone(),
                            matcher: g.matcher.clone(),
                            regex: regex.clone(),
                            command: c.command,
                            timeout: c.timeout.map_or(DEFAULT_TIMEOUT, |t| Duration::from_secs_f64(t.max(0.1))),
                            scope,
                            active: true,
                        });
                    }
                }
            }
        }
        if !project_raw.is_empty() {
            let text = project_raw.join("\n");
            let trusted = self.trust().holds(Kind::Hooks, &text);
            for h in loaded.hooks.iter_mut().filter(|h| h.scope == Scope::Project) {
                h.active = trusted;
            }
            loaded.project = Some(text);
        }
        *self.loaded.write().unwrap() = loaded;
    }

    pub fn hooks(&self) -> Vec<Hook> {
        self.loaded.read().unwrap().hooks.clone()
    }

    pub fn errors(&self) -> Vec<String> {
        self.loaded.read().unwrap().errors.clone()
    }

    /// The project has hooks that are off until trusted.
    pub fn untrusted(&self) -> bool {
        self.loaded.read().unwrap().hooks.iter().any(|h| !h.active)
    }

    /// Turn the project's hooks on, as they are now.
    pub fn trust_project(&self) -> anyhow::Result<()> {
        let Some(text) = self.loaded.read().unwrap().project.clone() else { return Ok(()) };
        self.trust().grant(Kind::Hooks, &text)?;
        self.reload();
        Ok(())
    }

    fn trust(&self) -> Trust {
        Trust::new(&self.home, &self.root)
    }

    fn matching(&self, event: &HookEvent<'_>) -> Vec<Hook> {
        let subject: Vec<&str> = match event {
            HookEvent::PreToolUse { tool, .. } | HookEvent::PostToolUse { tool, .. } => {
                std::iter::once(*tool).chain(claude_name(tool)).collect()
            }
            HookEvent::SessionStart { source } => vec![source],
            HookEvent::PreCompact { trigger, .. } => vec![trigger],
            _ => Vec::new(),
        };
        self.loaded
            .read()
            .unwrap()
            .hooks
            .iter()
            .filter(|h| h.active && h.event == event.name())
            .filter(|h| match &h.regex {
                None => true,
                Some(r) => subject.is_empty() || subject.iter().any(|s| r.is_match(s)),
            })
            .cloned()
            .collect()
    }

    fn payload(&self, session: SessionId, event: &HookEvent<'_>) -> Value {
        let transcript = project_dir(&self.home, &self.cwd).join(format!("{session}.jsonl"));
        let mut v = json!({
            "session_id": session.to_string(),
            "transcript_path": transcript,
            "cwd": self.cwd,
            "hook_event_name": event.name(),
        });
        let o = v.as_object_mut().unwrap();
        match *event {
            HookEvent::SessionStart { source } => {
                o.insert("source".into(), source.into());
            }
            HookEvent::UserPromptSubmit { prompt } => {
                o.insert("prompt".into(), prompt.into());
            }
            HookEvent::PreToolUse { tool, input } => tool_fields(o, tool, input),
            HookEvent::PostToolUse { tool, input, output, is_error } => {
                tool_fields(o, tool, input);
                o.insert("tool_response".into(), json!({ "output": output, "is_error": is_error }));
            }
            HookEvent::Stop { active } | HookEvent::SubagentStop { active } => {
                o.insert("stop_hook_active".into(), active.into());
            }
            HookEvent::PreCompact { trigger, focus } => {
                o.insert("trigger".into(), trigger.into());
                o.insert("custom_instructions".into(), focus.unwrap_or("").into());
            }
        }
        v
    }
}

fn tool_fields(o: &mut Map<String, Value>, tool: &str, input: &Value) {
    let mut input = input.clone();
    // Claude's file tools call it `file_path`.
    if let Some(obj) = input.as_object_mut()
        && let Some(path) = obj.get("path").cloned()
        && matches!(tool, "read_file" | "edit" | "write_file")
    {
        obj.entry("file_path").or_insert(path);
    }
    o.insert("tool_name".into(), claude_name(tool).unwrap_or(tool).into());
    o.insert("sqwrt_tool".into(), tool.into());
    o.insert("tool_input".into(), input);
}

/// What one command said.
struct Ran {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

async fn run_command(hook: &Hook, root: &Path, cwd: &Path, payload: &[u8]) -> Result<Ran, String> {
    let mut cmd = tokio::process::Command::new("sh");
    cmd.arg("-c")
        .arg(&hook.command)
        .current_dir(cwd)
        .env("SQWRT_PROJECT_DIR", root)
        .env("CLAUDE_PROJECT_DIR", root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // What the hook started ends with it, on a timeout as on an interrupt.
    let (mut child, mut group) = sqwrt_tools::Group::spawn(&mut cmd).map_err(|e| format!("could not start: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        // A hook that ignores its input may exit before reading it.
        let _ = stdin.write_all(payload).await;
    }
    match tokio::time::timeout(hook.timeout, child.wait_with_output()).await {
        Ok(Ok(out)) => {
            group.release();
            Ok(Ran {
                code: out.status.code(),
                stdout: String::from_utf8_lossy(&out.stdout).trim().to_owned(),
                stderr: String::from_utf8_lossy(&out.stderr).trim().to_owned(),
            })
        }
        Ok(Err(e)) => Err(e.to_string()),
        Err(_) => Err(format!("timed out after {}s", hook.timeout.as_secs_f64())),
    }
}

/// Fold one command's result into the outcome, the way Claude Code reads
/// exit codes and JSON output.
fn absorb(out: &mut HookOutcome, event: &HookEvent<'_>, hook: &Hook, ran: Result<Ran, String>) {
    let ran = match ran {
        Ok(r) => r,
        Err(e) => return out.notes.push((format!("`{}` {e}", hook.command), true)),
    };
    let can_block = !matches!(event, HookEvent::SessionStart { .. } | HookEvent::PreCompact { .. });
    match ran.code {
        Some(0) => {}
        Some(2) if can_block => {
            let why = if ran.stderr.is_empty() { format!("`{}` said no", hook.command) } else { ran.stderr };
            return block(out, why);
        }
        code => {
            let code = code.map_or("a signal".to_owned(), |c| c.to_string());
            let detail = if ran.stderr.is_empty() { String::new() } else { format!(": {}", ran.stderr) };
            return out.notes.push((format!("`{}` exited with {code}{detail}", hook.command), true));
        }
    }
    let Ok(Value::Object(v)) = serde_json::from_str::<Value>(&ran.stdout) else {
        // Plain text on stdout is context for the events that take it.
        if matches!(event, HookEvent::UserPromptSubmit { .. } | HookEvent::SessionStart { .. }) && !ran.stdout.is_empty() {
            out.context.push(ran.stdout);
        }
        return;
    };
    let text = |v: &Map<String, Value>, k: &str| v.get(k).and_then(Value::as_str).map(str::to_owned);
    if v.get("continue").and_then(Value::as_bool) == Some(false) {
        out.halt = Some(text(&v, "stopReason").unwrap_or_else(|| format!("stopped by `{}`", hook.command)));
    }
    if let Some(m) = text(&v, "systemMessage") {
        out.notes.push((m, false));
    }
    let reason = text(&v, "reason");
    match (v.get("decision").and_then(Value::as_str), event) {
        (Some("block"), HookEvent::PreToolUse { .. }) => {
            merge(out, Permission::Deny(reason.unwrap_or_else(|| "blocked".into())))
        }
        (Some("approve"), HookEvent::PreToolUse { .. }) => merge(out, Permission::Allow),
        (Some("block"), _) if can_block => block(out, reason.unwrap_or_else(|| format!("blocked by `{}`", hook.command))),
        _ => {}
    }
    if let Some(Value::Object(spec)) = v.get("hookSpecificOutput") {
        let why = text(spec, "permissionDecisionReason");
        match spec.get("permissionDecision").and_then(Value::as_str) {
            Some("allow") => merge(out, Permission::Allow),
            Some("ask") => merge(out, Permission::Ask(why)),
            Some("deny") => merge(out, Permission::Deny(why.unwrap_or_else(|| "denied".into()))),
            _ => {}
        }
        if let Some(input) = spec.get("updatedInput").filter(|i| i.is_object()) {
            out.updated_input = Some(input.clone());
        }
        if let Some(c) = text(spec, "additionalContext") {
            out.context.push(c);
        }
    }
}

fn block(out: &mut HookOutcome, why: String) {
    out.block = Some(match out.block.take() {
        Some(prev) => format!("{prev}\n{why}"),
        None => why,
    });
}

/// Several hooks answering: deny beats ask beats allow.
fn merge(out: &mut HookOutcome, p: Permission) {
    let rank = |p: &Permission| match p {
        Permission::Allow => 0,
        Permission::Ask(_) => 1,
        Permission::Deny(_) => 2,
    };
    if out.permission.as_ref().is_none_or(|old| rank(&p) >= rank(old)) {
        out.permission = Some(p);
    }
}

impl Hooks for HookRunner {
    fn run<'a>(&'a self, session: SessionId, event: HookEvent<'a>) -> BoxFuture<'a, HookOutcome> {
        Box::pin(async move {
            let hooks = self.matching(&event);
            let mut out = HookOutcome::default();
            if hooks.is_empty() {
                return out;
            }
            let payload = self.payload(session, &event).to_string().into_bytes();
            // Matching hooks run side by side, as in Claude Code.
            let results = join_all(hooks.iter().map(|h| run_command(h, &self.root, &self.cwd, &payload))).await;
            for (hook, ran) in hooks.iter().zip(results) {
                absorb(&mut out, &event, hook, ran);
            }
            out
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup(name: &str, user: &str, project: Option<&str>) -> (PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!("sqwrt-hooks-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (home, repo) = (dir.join("home"), dir.join("repo"));
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::create_dir_all(repo.join(".sqwrt")).unwrap();
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(home.join("settings.json"), user).unwrap();
        if let Some(p) = project {
            std::fs::write(repo.join(".sqwrt/settings.json"), p).unwrap();
        }
        (home, repo)
    }

    fn pre<'a>(tool: &'a str, input: &'a Value) -> HookEvent<'a> {
        HookEvent::PreToolUse { tool, input }
    }

    #[tokio::test]
    async fn exit_codes_json_and_claude_names() {
        let user = r#"{ "hooks": {
            "PreToolUse": [
                { "matcher": "Bash", "hooks": [{ "type": "command", "command": "grep -q 'rm -rf' && { echo 'no rm -rf' >&2; exit 2; } || exit 0" }] },
                { "matcher": "Edit|Write", "hooks": [{ "command": "cat > \"$SQWRT_PROJECT_DIR/seen.json\"; echo '{\"hookSpecificOutput\":{\"permissionDecision\":\"ask\",\"permissionDecisionReason\":\"edits are reviewed\"}}'" }] },
                { "matcher": "mcp__.*", "hooks": [{ "command": "exit 7" }] }
            ],
            "UserPromptSubmit": [{ "hooks": [{ "command": "echo 'today is tuesday'" }] }],
            "Stop": [{ "hooks": [{ "command": "echo '{\"decision\":\"block\",\"reason\":\"run the tests\",\"systemMessage\":\"checked\"}'" }] }],
            "PostToolUse": [{ "hooks": [{ "command": "echo '{\"continue\":false,\"stopReason\":\"enough\"}'" }] }]
        } }"#;
        let (home, repo) = setup("codes", user, None);
        let runner = HookRunner::load(&home, &repo);
        assert!(runner.errors().is_empty(), "{:?}", runner.errors());
        let id = SessionId::new();

        let out = runner.run(id, pre("bash", &json!({ "command": "rm -rf /" }))).await;
        assert_eq!(out.block.as_deref(), Some("no rm -rf"));
        assert_eq!(runner.run(id, pre("bash", &json!({ "command": "ls" }))).await, HookOutcome::default());

        let out = runner.run(id, pre("edit", &json!({ "path": "a.rs", "old_string": "x" }))).await;
        assert_eq!(out.permission, Some(Permission::Ask(Some("edits are reviewed".into()))));
        let seen: Value = serde_json::from_str(&std::fs::read_to_string(repo.join("seen.json")).unwrap()).unwrap();
        assert_eq!((seen["tool_name"].as_str(), seen["tool_input"]["file_path"].as_str()), (Some("Edit"), Some("a.rs")));
        assert_eq!(seen["hook_event_name"], "PreToolUse");

        let out = runner.run(id, pre("mcp__gh__issues", &json!({}))).await;
        assert!(out.block.is_none() && out.notes[0].1 && out.notes[0].0.contains("exited with 7"));

        let out = runner.run(id, HookEvent::UserPromptSubmit { prompt: "hi" }).await;
        assert_eq!(out.context, ["today is tuesday"]);
        let out = runner.run(id, HookEvent::Stop { active: false }).await;
        assert_eq!((out.block.as_deref(), out.notes.clone()), (Some("run the tests"), vec![("checked".to_owned(), false)]));
        let out = runner.run(id, HookEvent::PostToolUse { tool: "bash", input: &json!({}), output: "", is_error: false }).await;
        assert_eq!(out.halt.as_deref(), Some("enough"));
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_hook_that_times_out_takes_its_children_along() {
        let user = r#"{ "hooks": { "Stop": [{ "hooks": [{ "command": "sleep 30 & echo $! > pid; wait", "timeout": 0.5 }] }] } }"#;
        let (home, repo) = setup("group", user, None);
        let out = HookRunner::load(&home, &repo).run(SessionId::new(), HookEvent::Stop { active: false }).await;
        assert!(out.notes.iter().any(|(text, _)| text.contains("timed out")), "{:?}", out.notes);
        let pid = std::fs::read_to_string(repo.join("pid")).unwrap();
        tokio::time::sleep(Duration::from_millis(150)).await;
        // A zombie is dead, it only waits to be reaped.
        let alive = std::fs::read_to_string(format!("/proc/{}/stat", pid.trim())).is_ok_and(|s| !s.contains(") Z "));
        assert!(!alive, "the hook's own child is killed too");
    }

    #[tokio::test]
    async fn project_hooks_wait_for_trust_and_ask_again_when_changed() {
        let project = r#"{ "hooks": { "Stop": [{ "hooks": [{ "command": "exit 2" }] }] } }"#;
        let (home, repo) = setup("trust", "{}", Some(project));
        std::fs::create_dir_all(repo.join("sub")).unwrap();
        let runner = HookRunner::load(&home, &repo.join("sub"));
        assert!(runner.untrusted());
        assert!(runner.run(SessionId::new(), HookEvent::Stop { active: false }).await.block.is_none(), "off until trusted");

        runner.trust_project().unwrap();
        assert!(!runner.untrusted());
        assert!(runner.run(SessionId::new(), HookEvent::Stop { active: false }).await.block.is_some());
        assert!(!HookRunner::load(&home, &repo).untrusted(), "trust is remembered");

        std::fs::write(repo.join(".sqwrt/settings.json"), project.replace("exit 2", "exit 0")).unwrap();
        assert!(HookRunner::load(&home, &repo).untrusted(), "a changed hook needs trust again");
    }

    #[test]
    fn bad_config_is_reported() {
        let (home, repo) = setup("bad", r#"{ "hooks": { "Nope": [], "Stop": [{ "matcher": "(", "hooks": [] }] } }"#, None);
        let errors = HookRunner::load(&home, &repo).errors();
        assert_eq!(errors.len(), 2, "{errors:?}");
    }
}
