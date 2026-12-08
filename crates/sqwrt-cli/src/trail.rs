//! The slime trail: where the agent has been in this folder and what did not
//! work there. A slime mold leaves slime where it has already searched and
//! does not search there again; sqwrt keeps the agent's version of it from
//! the messages of every session, so nothing depends on the model choosing
//! to remember.
//!
//! `$SQWRT_HOME/projects/<launch dir>/trail.json` holds
//! - files the agent read, edited or found with a search, each with a
//!   weight that every use adds to and time wears down (half-life two weeks);
//! - dead ends: failed commands and tool calls with their first error lines,
//!   turns that ended early, and notes the model left with `mark_dead_end`
//!   (half-life a month). A call that fails and later succeeds is dropped:
//!   it was a step of the work, not a dead end.
//!
//! The strongest of both open every session's system prompt as `# Trail`.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context as _, Result};
use futures::future::BoxFuture;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqwrt_core::Journal;
use sqwrt_llm::{ContentBlock, Message, Role};
use sqwrt_protocol::SessionId;
use sqwrt_tools::{Risk, Tool, ToolContext, ToolOutput};

use crate::sessions::project_dir;

const DAY: u64 = 86_400;
/// Two weeks: a file worked on every few days stays on top, one read once
/// a month ago has faded to a quarter.
pub const FILE_HALF_LIFE: u64 = 14 * DAY;
/// A month: lessons outlast the focus on particular files, but toolchains
/// and dependencies move on.
pub const DEAD_END_HALF_LIFE: u64 = 30 * DAY;

/// What one use adds to a file's weight. A search finds many files at once,
/// so being found says little; an edit says the most.
const READ: f64 = 1.0;
const EDIT: f64 = 3.0;
const HIT: f64 = 0.25;
/// Files counted per search result.
const MAX_HITS: usize = 20;
/// What a failure adds each time it happens; a note is deliberate, so it
/// starts stronger.
const FAIL: f64 = 1.0;
const NOTE: f64 = 2.0;

/// Below these an entry is forgotten: a single read after ~46 days, an edit
/// after ~69, a failure after 60, a note after 90.
const FILE_FLOOR: f64 = 0.1;
const DEAD_END_FLOOR: f64 = 0.25;
const MAX_FILES: usize = 200;
const MAX_DEAD_ENDS: usize = 50;

/// What the system prompt shows, and its size: about 1.5k tokens.
const SHOW_FILES: usize = 15;
const SHOW_DEAD_ENDS: usize = 8;
const SHOW_NOTES: usize = 8;
pub const MAX_RENDER: usize = 6_000;
const WHAT_LEN: usize = 160;
const WHY_LEN: usize = 240;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Data {
    #[serde(default)]
    pub files: Vec<FileTrace>,
    #[serde(default)]
    pub dead_ends: Vec<DeadEnd>,
}

/// A file and how it was used. `weight` is as of `at`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FileTrace {
    /// Relative to the launch directory when inside it.
    pub path: String,
    pub weight: f64,
    /// Unix seconds of the last use.
    pub at: u64,
    #[serde(default)]
    pub reads: u32,
    #[serde(default)]
    pub edits: u32,
    #[serde(default)]
    pub hits: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// A `bash` command that exited non-zero.
    Bash,
    /// Any other tool call that returned an error.
    Tool,
    /// A turn that ended early.
    Turn,
    /// Left by the model with `mark_dead_end`.
    Note,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Kind::Bash => "bash",
            Kind::Tool => "tool",
            Kind::Turn => "turn",
            Kind::Note => "note",
        }
    }
}

/// Something that did not work. `weight` is as of `at`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DeadEnd {
    pub kind: Kind,
    /// The command, the call (`edit src/x.rs`), or what the model tried.
    pub what: String,
    /// The first error lines, or the model's reason; the latest one.
    #[serde(default)]
    pub why: String,
    pub weight: f64,
    pub at: u64,
    #[serde(default = "one")]
    pub count: u32,
}

fn one() -> u32 {
    1
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Use {
    Read,
    Edit,
    Hit,
}

/// `weight` set at `at`, worn down to `now`.
fn decayed(weight: f64, at: u64, now: u64, half_life: u64) -> f64 {
    weight * 0.5f64.powf(now.saturating_sub(at) as f64 / half_life as f64)
}

impl FileTrace {
    pub fn weight_at(&self, now: u64) -> f64 {
        decayed(self.weight, self.at, now, FILE_HALF_LIFE)
    }
}

impl DeadEnd {
    pub fn weight_at(&self, now: u64) -> f64 {
        decayed(self.weight, self.at, now, DEAD_END_HALF_LIFE)
    }
}

impl Data {
    /// Reinforce `path` for one use.
    pub fn touch(&mut self, path: &str, how: Use, now: u64) {
        let i = match self.files.iter().position(|f| f.path == path) {
            Some(i) => i,
            None => {
                let f = FileTrace { path: path.to_owned(), weight: 0.0, at: now, reads: 0, edits: 0, hits: 0 };
                self.files.push(f);
                self.files.len() - 1
            }
        };
        let f = &mut self.files[i];
        let (bump, counter) = match how {
            Use::Read => (READ, &mut f.reads),
            Use::Edit => (EDIT, &mut f.edits),
            Use::Hit => (HIT, &mut f.hits),
        };
        *counter += 1;
        f.weight = f.weight_at(now) + bump;
        f.at = now;
    }

    /// Record a failure; the same one again reinforces it and keeps the newest cause.
    pub fn fail(&mut self, kind: Kind, what: &str, why: &str, now: u64) {
        let (what, why) = (cut(&squash(what), WHAT_LEN), cut(&squash(why), WHY_LEN));
        if what.is_empty() {
            return;
        }
        let bump = if kind == Kind::Note { NOTE } else { FAIL };
        match self.dead_ends.iter_mut().find(|d| d.kind == kind && d.what == what) {
            Some(d) => {
                d.weight = d.weight_at(now) + bump;
                d.at = now;
                d.count += 1;
                d.why = why;
            }
            None => self.dead_ends.push(DeadEnd { kind, what, why, weight: bump, at: now, count: 1 }),
        }
    }

    /// The call now works, so its failure was a step, not a dead end.
    pub fn resolve(&mut self, kind: Kind, what: &str) {
        let what = cut(&squash(what), WHAT_LEN);
        self.dead_ends.retain(|d| !(d.kind == kind && d.what == what));
    }

    pub fn forget_file(&mut self, path: &str) {
        self.files.retain(|f| f.path != path);
    }

    pub fn forget_dead_end(&mut self, kind: Kind, what: &str) {
        self.dead_ends.retain(|d| !(d.kind == kind && d.what == what));
    }

    /// Drop what has faded, strongest first, within the caps.
    pub fn prune(&mut self, now: u64) {
        self.files.retain(|f| f.weight_at(now) >= FILE_FLOOR);
        self.files.sort_by(|a, b| b.weight_at(now).total_cmp(&a.weight_at(now)));
        self.files.truncate(MAX_FILES);
        self.dead_ends.retain(|d| d.weight_at(now) >= DEAD_END_FLOOR);
        self.dead_ends.sort_by(|a, b| b.weight_at(now).total_cmp(&a.weight_at(now)));
        self.dead_ends.truncate(MAX_DEAD_ENDS);
    }

    fn apply(&mut self, effect: Effect, now: u64) {
        match effect {
            Effect::Touch(path, how) => self.touch(&path, how, now),
            Effect::Fail(kind, what, why) => self.fail(kind, &what, &why, now),
            Effect::Resolve(kind, what) => self.resolve(kind, &what),
        }
    }

    /// The `# Trail` section of the system prompt, or nothing when the trail
    /// is empty. Expects a pruned trail, strongest first. Over [`MAX_RENDER`],
    /// files are dropped first, then notes: failures teach the most.
    pub fn render(&self, now: u64) -> String {
        let files: Vec<String> =
            self.files.iter().take(SHOW_FILES).map(|f| format!("- {} · {} · {}", f.path, uses(f), age(now, f.at))).collect();
        let (notes, failures): (Vec<&DeadEnd>, Vec<&DeadEnd>) = self.dead_ends.iter().partition(|d| d.kind == Kind::Note);
        let failures: Vec<String> = failures.iter().take(SHOW_DEAD_ENDS).map(|d| dead_end_line(d, now)).collect();
        let notes: Vec<String> = notes.iter().take(SHOW_NOTES).map(|d| dead_end_line(d, now)).collect();
        let mut sections = [("Files, most used first:", files), ("Dead ends not yet resolved:", failures), ("Notes:", notes)];
        if sections.iter().all(|(_, lines)| lines.is_empty()) {
            return String::new();
        }

        let head = "\n\n# Trail\n\nRecorded by sqwrt from earlier sessions in this folder, strongest first and fading with \
                    time: the files the agent worked with and what failed. Start from it instead of exploring from \
                    zero, and do not retry a dead end without a new idea. When an approach does not work, record \
                    what and why with mark_dead_end.";
        let size = |sections: &[(&str, Vec<String>)]| {
            head.len()
                + sections
                    .iter()
                    .filter(|(_, l)| !l.is_empty())
                    .map(|(t, l)| t.len() + 2 + l.iter().map(|s| s.len() + 1).sum::<usize>())
                    .sum::<usize>()
        };
        for i in [0, 2, 1] {
            while size(&sections) > MAX_RENDER && sections[i].1.pop().is_some() {}
        }

        let mut out = head.to_owned();
        for (title, lines) in sections.iter().filter(|(_, l)| !l.is_empty()) {
            out.push_str(&format!("\n\n{title}"));
            for l in lines {
                out.push('\n');
                out.push_str(l);
            }
        }
        out
    }
}

/// `edited 2×, read 5×`.
pub fn uses(f: &FileTrace) -> String {
    let parts: Vec<String> = [("edited", f.edits), ("read", f.reads), ("found", f.hits)]
        .into_iter()
        .filter(|(_, n)| *n > 0)
        .map(|(verb, n)| format!("{verb} {n}×"))
        .collect();
    parts.join(", ")
}

fn dead_end_line(d: &DeadEnd, now: u64) -> String {
    let what = match d.kind {
        Kind::Bash => format!("`{}`", d.what),
        Kind::Turn => format!("turn ended: {}", d.what),
        Kind::Tool | Kind::Note => d.what.clone(),
    };
    let why = if d.why.is_empty() { String::new() } else { format!(" → {}", d.why) };
    let times = if d.count > 1 { format!("{}×, ", d.count) } else { String::new() };
    format!("- {what}{why} ({times}{})", age(now, d.at))
}

pub fn age(now: u64, at: u64) -> String {
    crate::sessions::age(now.saturating_sub(at))
}

/// What one tool result says about the trail.
#[derive(Debug, PartialEq)]
enum Effect {
    Touch(String, Use),
    Fail(Kind, String, String),
    Resolve(Kind, String),
}

/// Results that say nothing about the project: the user, a hook or the mode
/// said no, or the call was cut off.
fn not_a_failure(content: &str) -> bool {
    content == "interrupted" || content.starts_with("denied by") || content.starts_with("plan mode is on")
}

/// A command that failed without a word, like `grep -q` or `test -f`
/// answering no: a question asked, not a dead end.
fn silent(content: &str) -> bool {
    content.lines().map(str::trim).all(|l| l.is_empty() || l.starts_with("[exit code ") || l.starts_with("[sandbox:"))
}

fn observe(cwd: &Path, name: &str, input: &Value, content: &str, is_error: bool) -> Vec<Effect> {
    if name == MarkDeadEnd::NAME || (is_error && not_a_failure(content)) {
        return Vec::new();
    }
    if name == "bash" {
        let Some(command) = input.get("command").and_then(Value::as_str).map(squash).filter(|c| !c.is_empty()) else {
            return Vec::new();
        };
        return match (is_error, silent(content)) {
            (true, true) => Vec::new(),
            (true, false) => vec![Effect::Fail(Kind::Bash, command, gist(content))],
            (false, _) => vec![Effect::Resolve(Kind::Bash, command)],
        };
    }
    let call = label(cwd, name, input);
    if is_error {
        return vec![Effect::Fail(Kind::Tool, call, gist(content))];
    }
    let path = input.get("path").and_then(Value::as_str).map(|p| relative(cwd, p));
    let mut out: Vec<Effect> = match (name, path) {
        ("read_file", Some(p)) => vec![Effect::Touch(p, Use::Read)],
        ("edit" | "write_file", Some(p)) => vec![Effect::Touch(p, Use::Edit)],
        ("grep" | "glob", _) => {
            let whole_lines = name == "glob" || input.get("files_only").and_then(Value::as_bool) == Some(true);
            hits(content, whole_lines).into_iter().map(|p| Effect::Touch(relative(cwd, &p), Use::Hit)).collect()
        }
        _ => Vec::new(),
    };
    out.push(Effect::Resolve(Kind::Tool, call));
    out
}

/// `edit src/x.rs`: the tool and what it was pointed at, so a later call on
/// the same target can resolve it.
fn label(cwd: &Path, name: &str, input: &Value) -> String {
    let obj = input.as_object();
    // A search's pattern says more than the folder it ran in.
    let named = ["pattern", "command", "url", "query", "prompt"].iter().find_map(|k| obj?.get(*k)?.as_str());
    let target = match (named, obj.and_then(|o| o.get("path")).and_then(Value::as_str)) {
        (Some(t), _) => Some(squash(t)),
        (None, Some(p)) => Some(relative(cwd, p)),
        (None, None) => obj.and_then(|o| o.values().find_map(Value::as_str)).map(squash),
    };
    match target {
        Some(t) if !t.is_empty() => format!("{name} {t}"),
        _ => name.to_owned(),
    }
}

/// Files a grep or glob result names, each once.
fn hits(content: &str, whole_lines: bool) -> Vec<String> {
    static MATCH: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(.+?):\d+: ").unwrap());
    let mut seen = HashSet::new();
    content
        .lines()
        .filter(|l| !l.is_empty() && !l.starts_with('…') && *l != "no matches" && *l != "no files")
        .filter_map(|l| if whole_lines { Some(l.trim()) } else { MATCH.captures(l).and_then(|c| c.get(1)).map(|m| m.as_str()) })
        .filter(|p| seen.insert(p.to_string()))
        .take(MAX_HITS)
        .map(str::to_owned)
        .collect()
}

/// The lines of a failure worth keeping: the first two that look like an
/// error, else the last two, after the exit code.
fn gist(content: &str) -> String {
    static ERROR: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?i)\b(error|errors|failed|failure|fatal|panicked|cannot|can't|couldn't|not found|no such|denied|exception|traceback|undefined|unresolved|invalid|refused|timed out|mismatch)\b",
        )
        .unwrap()
    });
    let lines: Vec<&str> = content.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with("[sandbox:")).collect();
    let code = lines.iter().rev().find_map(|l| l.strip_prefix("[exit code ")?.strip_suffix(']'));
    let body: Vec<&str> =
        lines.iter().copied().filter(|l| !l.starts_with("[exit code ") && *l != "[killed by signal]").collect();
    let mut pick: Vec<&str> = body.iter().copied().filter(|l| ERROR.is_match(l)).take(2).collect();
    if pick.is_empty() {
        pick = body[body.len().saturating_sub(2)..].to_vec();
    }
    let text = pick.join(" · ");
    let text = match (code, text.is_empty()) {
        (Some(c), true) => format!("exit {c}"),
        (Some(c), false) => format!("exit {c}: {text}"),
        (None, _) => text,
    };
    cut(&text, WHY_LEN)
}

/// `path` relative to `cwd` when inside it, without `./`.
fn relative(cwd: &Path, path: &str) -> String {
    let p = Path::new(path);
    let p = p.strip_prefix(cwd).unwrap_or(p);
    let clean: PathBuf = p.components().filter(|c| !matches!(c, Component::CurDir)).collect();
    sqwrt_tools::platform::shown(&clean)
}

/// One line, single spaces.
fn squash(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn cut(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_owned();
    }
    let mut out: String = s.chars().take(max - 1).collect();
    out.push('…');
    out
}

/// Unix seconds, the trail's clock.
pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// The trail of one launch directory, and the journal that lays it down.
pub struct Trail {
    dir: PathBuf,
    cwd: PathBuf,
    clock: Arc<dyn Fn() -> u64 + Send + Sync>,
    /// Tool calls waiting for their results, by call id.
    calls: Mutex<HashMap<String, (String, Value)>>,
}

impl Trail {
    pub fn for_dir(home: &Path, cwd: &Path) -> Self {
        Self { dir: project_dir(home, cwd), cwd: cwd.to_owned(), clock: Arc::new(now), calls: Mutex::default() }
    }

    /// Tells the time with `clock` (Unix seconds), for tests.
    #[cfg(test)]
    pub fn with_clock(mut self, clock: impl Fn() -> u64 + Send + Sync + 'static) -> Self {
        self.clock = Arc::new(clock);
        self
    }

    pub fn path(&self) -> PathBuf {
        self.dir.join("trail.json")
    }

    /// The file as it is; a missing or unreadable one is an empty trail.
    fn read(&self) -> Data {
        fs::read_to_string(self.path()).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
    }

    /// What is left of the trail now, strongest first, without files that
    /// have since been deleted.
    pub fn load(&self) -> Data {
        let mut data = self.read();
        data.prune((self.clock)());
        data.files.retain(|f| self.cwd.join(&f.path).exists());
        data
    }

    /// Change the trail under a lock, so two sqwrt processes in one folder
    /// add to it instead of overwriting each other, and save it through a
    /// temp file so a crash never leaves half of it.
    pub fn update<T>(&self, f: impl FnOnce(&mut Data, u64) -> T) -> Result<T> {
        fs::create_dir_all(&self.dir).with_context(|| format!("creating {}", self.dir.display()))?;
        let lock = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.dir.join("trail.lock"))
            .context("opening the trail lock")?;
        lock.lock().context("locking the trail")?;
        let now = (self.clock)();
        let mut data = self.read();
        let out = f(&mut data, now);
        data.prune(now);
        let tmp = self.dir.join("trail.json.tmp");
        let mut file = fs::File::create(&tmp).with_context(|| format!("writing {}", tmp.display()))?;
        file.write_all(serde_json::to_string_pretty(&data)?.as_bytes())?;
        file.sync_all()?;
        fs::rename(&tmp, self.path()).with_context(|| format!("replacing {}", self.path().display()))?;
        Ok(out)
    }

    /// The `# Trail` section of the system prompt.
    pub fn render(&self) -> String {
        self.load().render((self.clock)())
    }

    /// The model's own note on something that did not work.
    pub fn note(&self, what: &str, why: &str) -> Result<()> {
        anyhow::ensure!(!what.trim().is_empty(), "say what did not work");
        self.update(|d, now| d.fail(Kind::Note, what, why, now))
    }
}

impl Journal for Trail {
    fn record(&self, _session: SessionId, message: &Message) {
        let mut effects = Vec::new();
        {
            let mut calls = self.calls.lock().unwrap();
            for block in &message.content {
                match (message.role, block) {
                    (Role::Assistant, ContentBlock::ToolUse { id, name, input }) => {
                        calls.insert(id.clone(), (name.clone(), input.clone()));
                    }
                    (Role::User, ContentBlock::ToolResult { tool_use_id, content, is_error }) => {
                        if let Some((name, input)) = calls.remove(tool_use_id) {
                            effects.extend(observe(&self.cwd, &name, &input, content, *is_error));
                        }
                    }
                    _ => {}
                }
            }
        }
        if !effects.is_empty() {
            // Losing a trace must never break the session.
            let _ = self.update(|d, now| effects.into_iter().for_each(|e| d.apply(e, now)));
        }
    }

    fn aborted(&self, _session: SessionId, reason: &str) {
        let _ = self.update(|d, now| d.fail(Kind::Turn, reason, "", now));
    }
}

/// Lets the model mark an approach that did not work, for later sessions.
pub struct MarkDeadEnd(pub Arc<Trail>);

impl MarkDeadEnd {
    pub const NAME: &'static str = "mark_dead_end";
}

impl Tool for MarkDeadEnd {
    fn name(&self) -> &str {
        Self::NAME
    }

    fn description(&self) -> &str {
        "Mark an approach that did not work, and why, on this folder's trail so later sessions do not try \
         it again: e.g. what \"bump tokio to 1.40\", why \"breaks the MSRV of 1.70\". Failed commands and tool \
         errors are recorded on their own; use this for what they do not show: a fix that compiled but was \
         wrong, a design that did not fit, a lead that went nowhere."
    }

    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "what": { "type": "string", "description": "The approach that was tried" },
                "why": { "type": "string", "description": "What went wrong with it" }
            },
            "required": ["what", "why"]
        })
    }

    /// It only writes sqwrt's own trail file, never the project.
    fn risk(&self) -> Risk {
        Risk::ReadOnly
    }

    fn run<'a>(&'a self, input: Value, _ctx: &'a ToolContext) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            let Some(what) = input.get("what").and_then(Value::as_str) else {
                return ToolOutput::err("missing `what`");
            };
            let why = input.get("why").and_then(Value::as_str).unwrap_or_default();
            match self.0.note(what, why) {
                Ok(()) => ToolOutput::ok("marked on the trail"),
                Err(e) => ToolOutput::err(format!("{e:#}")),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    const T0: u64 = 1_700_000_000;

    /// A home and a launch directory with a few files, and a trail whose
    /// clock the test moves.
    fn setup(name: &str) -> (PathBuf, Trail, Arc<AtomicU64>) {
        let tmp = std::env::temp_dir().join(format!("sqwrt-trail-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let cwd = tmp.join("repo");
        fs::create_dir_all(cwd.join("src")).unwrap();
        for f in ["src/main.rs", "src/lib.rs", "Cargo.toml"] {
            fs::write(cwd.join(f), "").unwrap();
        }
        let clock = Arc::new(AtomicU64::new(T0));
        let c = clock.clone();
        let trail = Trail::for_dir(&tmp.join("home"), &cwd).with_clock(move || c.load(Ordering::Relaxed));
        (tmp, trail, clock)
    }

    fn call(trail: &Trail, id: &str, name: &str, input: Value, output: &str, is_error: bool) {
        let session = SessionId::new();
        let use_ = ContentBlock::ToolUse { id: id.into(), name: name.into(), input };
        trail.record(session, &Message { role: Role::Assistant, content: vec![use_] });
        let result = ContentBlock::ToolResult { tool_use_id: id.into(), content: output.into(), is_error };
        trail.record(session, &Message { role: Role::User, content: vec![result] });
    }

    #[test]
    fn journal_messages_lay_down_files_and_dead_ends() {
        let (tmp, trail, _) = setup("record");
        let cwd = trail.cwd.clone();
        call(&trail, "1", "read_file", json!({ "path": cwd.join("src/main.rs").to_str().unwrap() }), "1\tfn main", false);
        call(&trail, "2", "edit", json!({ "path": "./src/main.rs", "old_string": "a", "new_string": "b" }), "edited", false);
        call(&trail, "3", "grep", json!({ "pattern": "fn" }), "src/lib.rs:3: fn a\nsrc/lib.rs:9: fn b\nsrc/main.rs:1: fn main", false);
        call(&trail, "4", "glob", json!({ "pattern": "*.toml" }), "Cargo.toml", false);
        call(&trail, "5", "bash", json!({ "command": "cargo  test" }), "   Compiling x\nerror[E0425]: cannot find value `y`\nwarning: unused\n[exit code 101]", true);
        call(&trail, "6", "read_file", json!({ "path": "src/gone.rs" }), "src/gone.rs: No such file or directory (os error 2)", true);
        call(&trail, "7", "bash", json!({ "command": "rm -rf /" }), "denied by user", true);
        call(&trail, "8", "bash", json!({ "command": "sleep 100" }), "interrupted", true);
        call(&trail, "9", "edit", json!({ "path": "src/lib.rs" }), "denied by a PreToolUse hook: no", true);
        call(&trail, "10", "bash", json!({ "command": "grep -q foo src/lib.rs" }), "\n[exit code 1]", true);
        // A result without its call (from before a resume) is ignored.
        trail.record(SessionId::new(), &Message {
            role: Role::User,
            content: vec![ContentBlock::ToolResult { tool_use_id: "x".into(), content: "e".into(), is_error: true }],
        });

        let data = trail.load();
        let main = data.files.iter().find(|f| f.path == "src/main.rs").unwrap();
        assert_eq!((main.reads, main.edits, main.hits, main.weight), (1, 1, 1, READ + EDIT + HIT));
        let lib = data.files.iter().find(|f| f.path == "src/lib.rs").unwrap();
        assert_eq!((lib.hits, lib.weight), (1, HIT), "one hit per file per search");
        assert!(data.files.iter().any(|f| f.path == "Cargo.toml"));
        assert_eq!(data.files[0].path, "src/main.rs", "strongest first");

        let ends: Vec<(Kind, &str, &str)> = data.dead_ends.iter().map(|d| (d.kind, d.what.as_str(), d.why.as_str())).collect();
        assert_eq!(ends, [
            (Kind::Bash, "cargo test", "exit 101: error[E0425]: cannot find value `y`"),
            (Kind::Tool, "read_file src/gone.rs", "src/gone.rs: No such file or directory (os error 2)"),
        ]);
        assert!(trail.calls.lock().unwrap().is_empty(), "answered calls are let go");

        trail.aborted(SessionId::new(), "the model hit the output limit (8192 tokens) before it finished");
        assert!(trail.load().dead_ends.iter().any(|d| d.kind == Kind::Turn));
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn a_later_success_resolves_a_dead_end() {
        let (tmp, trail, clock) = setup("resolve");
        call(&trail, "1", "bash", json!({ "command": "cargo build" }), "error: could not compile\n[exit code 101]", true);
        call(&trail, "2", "bash", json!({ "command": "cargo build" }), "error: could not compile\n[exit code 101]", true);
        call(&trail, "3", "edit", json!({ "path": "src/lib.rs" }), "src/lib.rs: old_string not found", true);
        let data = trail.load();
        assert_eq!(data.dead_ends.len(), 2);
        assert_eq!((data.dead_ends[0].count, data.dead_ends[0].weight), (2, 2.0), "the same failure reinforces");

        clock.fetch_add(DAY, Ordering::Relaxed);
        call(&trail, "4", "bash", json!({ "command": "cargo build" }), "Finished", false);
        call(&trail, "5", "edit", json!({ "path": "src/lib.rs" }), "edited src/lib.rs", false);
        assert!(trail.load().dead_ends.is_empty());
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn uses_reinforce_and_time_wears_down() {
        let mut d = Data::default();
        d.touch("a", Use::Read, T0);
        assert_eq!(d.files[0].weight_at(T0), READ);
        assert!((d.files[0].weight_at(T0 + FILE_HALF_LIFE) - 0.5).abs() < 1e-9);
        d.touch("a", Use::Edit, T0 + FILE_HALF_LIFE);
        assert!((d.files[0].weight - (0.5 + EDIT)).abs() < 1e-9);
        assert_eq!(d.files[0].at, T0 + FILE_HALF_LIFE);

        // A read fades out after about 46 days, an edit lasts longer.
        d.touch("b", Use::Read, T0 + FILE_HALF_LIFE);
        d.prune(T0 + FILE_HALF_LIFE + 45 * DAY);
        assert_eq!(d.files.len(), 2);
        d.prune(T0 + FILE_HALF_LIFE + 47 * DAY);
        assert_eq!(d.files.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(), ["a"]);

        // Failures fade slower than files.
        d.fail(Kind::Bash, "make", "boom", T0);
        assert!((d.dead_ends[0].weight_at(T0 + DEAD_END_HALF_LIFE) - 0.5).abs() < 1e-9);
        d.prune(T0 + 59 * DAY);
        assert_eq!(d.dead_ends.len(), 1);
        d.prune(T0 + 61 * DAY);
        assert!(d.dead_ends.is_empty());
    }

    #[test]
    fn pruning_keeps_the_strongest_within_the_caps() {
        let mut d = Data::default();
        for i in 0..MAX_FILES + 50 {
            for _ in 0..=i % 7 {
                d.touch(&format!("f{i}"), Use::Read, T0);
            }
        }
        for i in 0..MAX_DEAD_ENDS + 10 {
            d.fail(Kind::Bash, &format!("cmd {i}"), "", T0 + i as u64);
        }
        d.prune(T0 + 100);
        assert_eq!((d.files.len(), d.dead_ends.len()), (MAX_FILES, MAX_DEAD_ENDS));
        assert!(d.files.windows(2).all(|w| w[0].weight >= w[1].weight));
        assert!(d.files.iter().all(|f| f.weight >= 2.0), "the weakest went first");
        assert_eq!(d.dead_ends[0].what, format!("cmd {}", MAX_DEAD_ENDS + 9), "the newest failure is the strongest");
    }

    #[test]
    fn render_fits_the_budget_and_keeps_dead_ends_first() {
        let mut d = Data::default();
        assert_eq!(d.render(T0), "", "an empty trail adds nothing");
        for i in 0..40 {
            d.touch(&format!("src/{}/file{i}.rs", "deep/".repeat(20)), Use::Edit, T0);
            d.fail(Kind::Bash, &format!("cargo test {i} {}", "x".repeat(300)), &"error: no ".repeat(50), T0);
            d.fail(Kind::Note, &format!("tried {i} {}", "y".repeat(300)), &"broke it ".repeat(50), T0);
        }
        d.prune(T0);
        let text = d.render(T0 + 3 * DAY);
        assert!(text.len() <= MAX_RENDER, "{} bytes", text.len());
        assert!(text.starts_with("\n\n# Trail\n\n") && text.contains("mark_dead_end"));
        let count = |prefix: &str| text.lines().filter(|l| l.starts_with(prefix)).count();
        assert_eq!(count("- `cargo test"), SHOW_DEAD_ENDS);
        assert!(count("- tried") > 0 && count("- tried") <= SHOW_NOTES);
        assert!(text.contains("(3d ago)"));

        let mut small = Data::default();
        small.touch("src/main.rs", Use::Read, T0);
        small.touch("src/main.rs", Use::Edit, T0);
        small.fail(Kind::Note, "bump tokio", "breaks MSRV", T0);
        let text = small.render(T0);
        assert!(text.contains("- src/main.rs · edited 1×, read 1× · just now"), "{text}");
        assert!(text.contains("Notes:\n- bump tokio → breaks MSRV (just now)"), "{text}");
        assert!(!text.contains("Dead ends"));
    }

    #[test]
    fn saves_atomically_and_two_writers_both_count() {
        let (tmp, trail, _) = setup("save");
        trail.note("vendoring openssl", "the sandbox blocks the build script").unwrap();
        let again = Trail::for_dir(&tmp.join("home"), &trail.cwd);
        assert_eq!(again.read(), trail.read());
        assert_eq!(trail.read().dead_ends[0].what, "vendoring openssl");
        assert!(!trail.dir.join("trail.json.tmp").exists());

        let trail = Arc::new(trail);
        let writers: Vec<_> = (0..4)
            .map(|_| {
                let t = trail.clone();
                std::thread::spawn(move || (0..25).for_each(|_| t.update(|d, now| d.touch("src/lib.rs", Use::Read, now)).unwrap()))
            })
            .collect();
        writers.into_iter().for_each(|w| w.join().unwrap());
        assert_eq!(trail.load().files[0].reads, 100);

        // Files deleted since are not shown.
        trail.update(|d, now| d.touch("src/deleted.rs", Use::Edit, now)).unwrap();
        assert!(trail.read().files.iter().any(|f| f.path == "src/deleted.rs"));
        assert!(!trail.load().files.iter().any(|f| f.path == "src/deleted.rs"));
        let _ = fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn the_model_marks_dead_ends_with_its_tool() {
        let (tmp, trail, _) = setup("tool");
        let tool = MarkDeadEnd(Arc::new(trail));
        let ctx = ToolContext::new(&tool.0.cwd);
        let out = tool.run(json!({ "what": "mocking the clock with sleep", "why": "flaky on CI" }), &ctx).await;
        assert!(!out.is_error, "{}", out.content);
        assert!(tool.run(json!({ "why": "no what" }), &ctx).await.is_error);
        assert!(tool.0.render().contains("- mocking the clock with sleep → flaky on CI"));
        let _ = fs::remove_dir_all(&tmp);
    }
}
