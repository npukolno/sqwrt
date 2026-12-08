//! Saved sessions, Claude Code style: one JSONL file per session under
//! `$SQWRT_HOME/projects/<launch dir>/`, so every directory has its own list.
//! A line is written as each message joins the conversation; the file only
//! appears once there is something to keep. Pictures are kept apart, as
//! files in `images/` named by their content: a line only names the file,
//! so a session with screenshots stays quick to list and to read.

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqwrt_core::Journal;
use sqwrt_llm::{ContentBlock, Message, Role, Tokens};
use sqwrt_protocol::SessionId;

#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Record {
    Message { at: u64, message: Message },
    /// The history was compacted; it restarts with these messages.
    Compact { at: u64, messages: Vec<Message> },
    /// The conversation went back; only its first `len` messages remain.
    Rewind { at: u64, len: usize },
    /// The model named the conversation; the latest name holds.
    Title { at: u64, title: String },
    /// A response cost this, on this model (`provider/model`).
    Spent { at: u64, model: String, tokens: Tokens },
}

/// The sessions of one launch directory.
#[derive(Clone)]
pub struct Sessions {
    dir: PathBuf,
}

/// What the resume list shows for a session.
pub struct Summary {
    pub id: SessionId,
    /// The name the model gave it, else the first thing the user asked.
    pub title: String,
    /// Prompts the user typed.
    pub prompts: usize,
    /// What its answers cost, as far as they were written down.
    pub spent: Tokens,
    pub modified: SystemTime,
}

impl Sessions {
    pub fn for_dir(home: &Path, cwd: &Path) -> Self {
        Self { dir: project_dir(home, cwd) }
    }

    fn path(&self, id: SessionId) -> PathBuf {
        self.dir.join(format!("{id}.jsonl"))
    }

    /// Newest first.
    pub fn list(&self) -> Vec<Summary> {
        let Ok(entries) = fs::read_dir(&self.dir) else { return Vec::new() };
        let mut out: Vec<Summary> = entries
            .flatten()
            .filter_map(|e| {
                let path = e.path();
                let id = path.file_stem()?.to_str()?.parse().ok().map(SessionId)?;
                let modified = e.metadata().ok()?.modified().ok()?;
                // Titles and counts come from everything ever typed, compacted or not.
                let (mut named, mut first, mut prompts, mut spent) = (None, None, 0, Tokens::default());
                for line in lines(&path).ok()? {
                    match line.kind.as_str() {
                        "title" => named = line.title.or(named),
                        "spent" => spent += line.tokens.unwrap_or_default(),
                        "message" if line.message.as_ref().is_some_and(Said::typed) => {
                            prompts += 1;
                            first = first.or_else(|| line.message?.content.into_iter().next()?.text);
                        }
                        _ => {}
                    }
                }
                let first = first?.lines().next().unwrap_or_default().trim().to_owned();
                Some(Summary { id, title: named.unwrap_or(first), prompts, spent, modified })
            })
            .collect();
        out.sort_by_key(|s| std::cmp::Reverse(s.modified));
        out
    }

    pub fn load(&self, id: SessionId) -> Result<Vec<Message>> {
        let mut messages = read(&self.path(id))?;
        for block in messages.iter_mut().flat_map(|m| &mut m.content) {
            let ContentBlock::Image(image) = block else { continue };
            let Some(name) = image.data.strip_prefix(IN_FILE) else { continue };
            // A plain name only: the line must not point anywhere else.
            let bytes = Some(name).filter(|n| Path::new(n).file_name().is_some_and(|f| f == *n)).and_then(|n| fs::read(self.images().join(n)).ok());
            match bytes {
                Some(bytes) => image.data = STANDARD.encode(bytes),
                None => *block = ContentBlock::Text { text: "[a picture was here; its file is gone]".into() },
            }
        }
        Ok(messages)
    }

    /// The name the model gave a session, when it gave one.
    pub fn title(&self, id: SessionId) -> Option<String> {
        records(&self.path(id)).ok()?.into_iter().rev().find_map(|r| match r {
            Record::Title { title, .. } => Some(title),
            _ => None,
        })
    }

    fn images(&self) -> PathBuf {
        self.dir.join("images")
    }

    /// `message` as it is written down: its pictures moved out to files.
    /// One that cannot be stays in the line, as before.
    fn written(&self, message: &Message) -> Message {
        let mut message = message.clone();
        for block in &mut message.content {
            if let ContentBlock::Image(image) = block
                && let Some(name) = self.keep(image)
            {
                image.data = format!("{IN_FILE}{name}");
            }
        }
        message
    }

    /// Save a picture under the name of its content; the name.
    fn keep(&self, image: &sqwrt_llm::Image) -> Option<String> {
        let bytes = STANDARD.decode(&image.data).ok()?;
        let kind = image.media_type.rsplit('/').next().filter(|k| k.chars().all(|c| c.is_ascii_alphanumeric()))?;
        let name = format!("{:.32}.{kind}", format!("{:x}", Sha256::digest(&bytes)));
        let path = self.images().join(&name);
        if !path.exists() {
            fs::create_dir_all(self.images()).ok()?;
            fs::write(&path, bytes).ok()?;
        }
        Some(name)
    }
}

/// Where a picture's data says it is in a file of this name instead.
/// Base64 has no colon, so it cannot be mistaken for data.
const IN_FILE: &str = "file:";

impl Journal for Sessions {
    fn record(&self, session: SessionId, message: &Message) {
        // Losing the transcript must never break the session itself.
        let _ = self.append(session, &Record::Message { at: now(), message: self.written(message) });
    }

    fn compacted(&self, session: SessionId, history: &[Message]) {
        let _ = self.append(session, &Record::Compact { at: now(), messages: history.iter().map(|m| self.written(m)).collect() });
    }

    fn rewound(&self, session: SessionId, len: usize) {
        let _ = self.append(session, &Record::Rewind { at: now(), len });
    }

    fn titled(&self, session: SessionId, title: &str) {
        let _ = self.append(session, &Record::Title { at: now(), title: title.to_owned() });
    }

    fn spent(&self, session: SessionId, model: &str, tokens: Tokens) {
        // A session that has said nothing yet is not a file yet either.
        if self.path(session).exists() {
            let _ = self.append(session, &Record::Spent { at: now(), model: model.to_owned(), tokens });
        }
    }
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

impl Sessions {
    fn append(&self, session: SessionId, record: &Record) -> Result<()> {
        fs::create_dir_all(&self.dir)?;
        let mut line = serde_json::to_string(record)?;
        line.push('\n');
        let mut f = OpenOptions::new().create(true).read(true).append(true).open(self.path(session))?;
        // A crash can leave a torn last line; start on a fresh one so this
        // record is not glued to it. Only the last byte tells, so only it is read.
        let mut last = [0];
        if f.seek(SeekFrom::End(-1)).is_ok() && f.read_exact(&mut last).is_ok() && last[0] != b'\n' {
            line.insert(0, '\n');
        }
        f.write_all(line.as_bytes())?;
        Ok(())
    }
}

/// The records of a session file; a torn last line (a crash mid-write) is skipped.
fn records(path: &Path) -> Result<Vec<Record>> {
    let f = fs::File::open(path).with_context(|| format!("no session at {}", path.display()))?;
    Ok(BufReader::new(f).lines().map_while(Result::ok).filter_map(|l| serde_json::from_str::<Record>(&l).ok()).collect())
}

/// The lines of a session file, read light; a torn one is skipped.
fn lines(path: &Path) -> std::io::Result<impl Iterator<Item = Line>> {
    let f = fs::File::open(path)?;
    Ok(BufReader::new(f).lines().map_while(Result::ok).filter_map(|l| serde_json::from_str(&l).ok()))
}

/// The conversation as the model last saw it: after the latest compaction,
/// without what a rewind took back.
fn read(path: &Path) -> Result<Vec<Message>> {
    let mut out = Vec::new();
    for r in records(path)? {
        match r {
            Record::Message { message, .. } => out.push(message),
            Record::Compact { messages, .. } => out = messages,
            Record::Rewind { len, .. } => out.truncate(len),
            Record::Title { .. } | Record::Spent { .. } => {}
        }
    }
    Ok(out)
}

/// Text the user typed, as opposed to tool results sent back as the user.
pub fn prompt(m: &Message) -> Option<&str> {
    match (m.role, m.content.as_slice()) {
        (Role::User, [ContentBlock::Text { text }, rest @ ..]) if rest.iter().all(|b| matches!(b, ContentBlock::Image(_))) => Some(text),
        _ => None,
    }
}

/// Where sqwrt keeps what belongs to one launch directory.
pub fn project_dir(home: &Path, cwd: &Path) -> PathBuf {
    home.join("projects").join(encode(cwd))
}

/// `/home/me/my project` → `-home-me-my-project`, like Claude Code.
fn encode(cwd: &Path) -> String {
    cwd.to_string_lossy().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect()
}

/// What was done in every folder's sessions, for `/stats`: the prompts
/// typed on each day, and the folders they were typed in.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Activity {
    /// Prompts typed on each day, by local days since 1970.
    pub days: BTreeMap<i64, u32>,
    /// Today, counted the same way.
    pub today: i64,
    pub sessions: usize,
    /// The longest session, from its first line to its last, in seconds.
    pub longest: u64,
    /// Most prompts first.
    pub folders: Vec<Folder>,
    /// What the answers cost, model by model, the most used first.
    pub models: Vec<Spend>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Spend {
    /// `provider/model`.
    pub model: String,
    pub tokens: Tokens,
    /// In dollars, when the model has a price.
    pub usd: Option<f64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Folder {
    /// Where it is, with the home folder as `~`.
    pub path: String,
    pub sessions: usize,
    pub prompts: usize,
    /// Unix seconds of the last line written there.
    pub last: u64,
    pub spent: Tokens,
}

/// A line of a session, read for no more than what `/stats` and the resume
/// list show: what tools sent back and what a compaction kept are skipped.
#[derive(Deserialize)]
struct Line {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    at: u64,
    message: Option<Said>,
    model: Option<String>,
    tokens: Option<Tokens>,
    title: Option<String>,
}

#[derive(Deserialize)]
struct Said {
    role: Role,
    content: Vec<Block>,
}

#[derive(Deserialize)]
struct Block {
    #[serde(rename = "type")]
    kind: String,
    text: Option<String>,
}

impl Said {
    /// Typed by the user, as [`prompt`] tells it.
    fn typed(&self) -> bool {
        self.role == Role::User
            && self.content.first().is_some_and(|b| b.kind == "text")
            && self.content[1..].iter().all(|b| b.kind == "image")
    }
}

impl Activity {
    /// Every session under `home`, by the local calendar.
    pub fn read(home: &Path, cwd: &Path) -> Self {
        let now = now();
        Self::read_at(home, cwd, now, utc_offset(now))
    }

    /// As [`Activity::read`], at `now` and `offset` seconds east of UTC.
    pub fn read_at(home: &Path, cwd: &Path, now: u64, offset: i64) -> Self {
        let day = |at: u64| (at as i64 + offset).div_euclid(86_400);
        let mut out = Activity { today: day(now), ..Default::default() };
        let Ok(dirs) = fs::read_dir(home.join("projects")) else { return out };
        let here = encode(cwd);
        for dir in dirs.flatten() {
            let Ok(files) = fs::read_dir(dir.path()) else { continue };
            let mut folder = Folder { path: String::new(), sessions: 0, prompts: 0, last: 0, spent: Tokens::default() };
            for file in files.flatten() {
                let path = file.path();
                if path.extension().is_none_or(|e| e != "jsonl") {
                    continue;
                }
                let Ok(lines) = lines(&path) else { continue };
                let (mut first, mut last, mut prompts) = (u64::MAX, 0, 0);
                for line in lines {
                    if line.at > 0 {
                        (first, last) = (first.min(line.at), last.max(line.at));
                    }
                    if line.kind == "message" && line.message.is_some_and(|m| m.typed()) {
                        prompts += 1;
                        *out.days.entry(day(line.at)).or_default() += 1;
                    }
                    if let (Some(model), Some(tokens)) = (line.model, line.tokens) {
                        folder.spent += tokens;
                        match out.models.iter_mut().find(|s| s.model == model) {
                            Some(s) => s.tokens += tokens,
                            None => out.models.push(Spend { model, tokens, usd: None }),
                        }
                    }
                }
                if prompts == 0 {
                    continue;
                }
                out.sessions += 1;
                out.longest = out.longest.max(last.saturating_sub(first));
                folder.sessions += 1;
                folder.prompts += prompts;
                folder.last = folder.last.max(last);
            }
            if folder.sessions > 0 {
                let name = dir.file_name().to_string_lossy().into_owned();
                folder.path = if name == here { sqwrt_tools::platform::shown(cwd) } else { decode(&name) };
                folder.path = homed(&folder.path);
                out.folders.push(folder);
            }
        }
        out.folders.sort_by(|a, b| b.prompts.cmp(&a.prompts).then(b.last.cmp(&a.last)));
        out.models.sort_by_key(|s| std::cmp::Reverse(s.tokens.input + s.tokens.output));
        out
    }

    /// Put a price on each model's spend, from what `price` knows of it.
    pub fn priced(mut self, price: impl Fn(&str, &Tokens) -> Option<f64>) -> Self {
        for s in &mut self.models {
            s.usd = price(&s.model, &s.tokens);
        }
        self
    }

    pub fn spent(&self) -> Tokens {
        let mut all = Tokens::default();
        self.models.iter().for_each(|s| all += s.tokens);
        all
    }

    /// In dollars, of the models that have a price; None when none has.
    pub fn usd(&self) -> Option<f64> {
        self.models.iter().filter_map(|s| s.usd).reduce(|a, b| a + b)
    }

    pub fn prompts(&self) -> u32 {
        self.days.values().sum()
    }

    /// Days in a row with a prompt: the run that reaches today (or
    /// yesterday, today being young yet), and the longest run of all.
    pub fn streaks(&self) -> (u32, u32) {
        let (mut longest, mut run, mut prev) = (0, 0, None);
        for &d in self.days.keys() {
            run = if prev == Some(d - 1) { run + 1 } else { 1 };
            longest = longest.max(run);
            prev = Some(d);
        }
        let current = match prev {
            Some(d) if d >= self.today - 1 => run,
            _ => 0,
        };
        (current, longest)
    }

    /// The day with the most prompts, the latest of equals.
    pub fn busiest(&self) -> Option<(i64, u32)> {
        self.days.iter().max_by_key(|(d, n)| (**n, **d)).map(|(d, n)| (*d, *n))
    }
}

/// Seconds the local clock is ahead of UTC at `t`.
#[cfg(windows)]
fn utc_offset(t: u64) -> i64 {
    use windows_sys::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows_sys::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToFileTime, SystemTimeToTzSpecificLocalTime};
    // FILETIME counts 100 ns from 1601; Unix time seconds from 1970.
    let ticks = (t + 11_644_473_600) * 10_000_000;
    let utc_file = FILETIME { dwLowDateTime: ticks as u32, dwHighDateTime: (ticks >> 32) as u32 };
    // SAFETY: every pointer is to a local that outlives the call; the
    // structs are plain data the calls fill in.
    unsafe {
        let (mut utc, mut local): (SYSTEMTIME, SYSTEMTIME) = (std::mem::zeroed(), std::mem::zeroed());
        let mut local_file: FILETIME = std::mem::zeroed();
        if FileTimeToSystemTime(&utc_file, &mut utc) == 0
            || SystemTimeToTzSpecificLocalTime(std::ptr::null(), &utc, &mut local) == 0
            || SystemTimeToFileTime(&local, &mut local_file) == 0
        {
            return 0;
        }
        let local_ticks = (u64::from(local_file.dwHighDateTime) << 32) | u64::from(local_file.dwLowDateTime);
        (local_ticks as i64 - ticks as i64) / 10_000_000
    }
}

/// Seconds the local clock is ahead of UTC at `t`.
#[cfg(unix)]
fn utc_offset(t: u64) -> i64 {
    let t = t as libc::time_t;
    // SAFETY: `tm` is plain data that `localtime_r` fills in; both pointers
    // are to locals that outlive the call.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    if unsafe { libc::localtime_r(&t, &mut tm) }.is_null() { 0 } else { tm.tm_gmtoff }
}

/// The folder a projects directory is named after. Its name lost which
/// dashes were slashes, spaces or dots, so the folders that are there
/// decide: the longest run of parts that names one is taken. What is not
/// there is guessed to be slashes.
fn decode(name: &str) -> String {
    // `C:/work` was written `C--work`: the drive, then the folders.
    let drive = name.split_once("--").filter(|(d, _)| cfg!(windows) && d.len() == 1 && d.as_bytes()[0].is_ascii_alphabetic());
    let (mut at, rest) = match drive {
        Some((d, rest)) => (PathBuf::from(format!("{d}:/")), rest),
        None => (PathBuf::from("/"), name),
    };
    let parts: Vec<&str> = rest.trim_start_matches('-').split('-').collect();
    let mut i = 0;
    while i < parts.len() {
        let found = (i + 1..=parts.len()).rev().find_map(|j| {
            ["-", "_", ".", " "].iter().map(|sep| parts[i..j].join(sep)).find(|name| at.join(name).is_dir()).map(|name| (j, name))
        });
        let (j, name) = found.unwrap_or((i + 1, parts[i].to_owned()));
        at.push(name);
        i = j;
    }
    sqwrt_tools::platform::shown(&at)
}

/// `path` with the user's home folder written `~`.
fn homed(path: &str) -> String {
    match sqwrt_tools::platform::home().map(|h| sqwrt_tools::platform::shown(&h)) {
        Some(h) if !h.is_empty() && path.starts_with(&h) && path[h.len()..].starts_with('/') => format!("~{}", &path[h.len()..]),
        _ => path.to_owned(),
    }
}

/// `42s ago`, `5m ago`, `3h ago`, `2d ago`.
pub fn ago(t: SystemTime) -> String {
    age(SystemTime::now().duration_since(t).map_or(0, |d| d.as_secs()))
}

/// [`ago`] for an age in seconds.
pub fn age(s: u64) -> String {
    match s {
        0..60 => "just now".into(),
        60..3600 => format!("{}m ago", s / 60),
        3600..86400 => format!("{}h ago", s / 3600),
        _ => format!("{}d ago", s / 86400),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_lists_and_loads_per_directory() {
        let home = std::env::temp_dir().join(format!("sqwrt-sessions-test-{}", std::process::id()));
        let here = Sessions::for_dir(&home, Path::new("/work/app"));
        let elsewhere = Sessions::for_dir(&home, Path::new("/work/other"));
        assert!(here.list().is_empty(), "nothing is written before the first message");

        let id = SessionId::new();
        here.record(id, &Message::user_text("fix the login bug\nit 500s"));
        here.record(id, &Message { role: Role::Assistant, content: vec![ContentBlock::Text { text: "on it".into() }] });
        here.record(
            id,
            &Message {
                role: Role::User,
                content: vec![ContentBlock::ToolResult { tool_use_id: "c".into(), content: "ok".into(), is_error: false }],
            },
        );
        here.record(id, &Message::user_text("thanks"));

        let list = here.list();
        assert_eq!(list.len(), 1);
        assert_eq!((list[0].id, list[0].title.as_str(), list[0].prompts), (id, "fix the login bug", 2));
        assert!(elsewhere.list().is_empty());
        assert_eq!(here.load(id).unwrap().len(), 4);

        // A torn line from a crash does not lose the rest.
        let mut f = OpenOptions::new().append(true).open(here.path(id)).unwrap();
        f.write_all(b"{\"type\":\"mess").unwrap();
        assert_eq!(here.load(id).unwrap().len(), 4);

        // After compaction a resume starts from the summary; the list still
        // shows the first prompt.
        here.compacted(id, &[Message::user_text("summary")]);
        here.record(id, &Message::user_text("next"));
        assert_eq!(here.load(id).unwrap(), [Message::user_text("summary"), Message::user_text("next")]);
        assert_eq!((here.list()[0].title.as_str(), here.list()[0].prompts), ("fix the login bug", 3));

        // A rewind takes back what came after it; what is said next follows on.
        here.rewound(id, 1);
        here.record(id, &Message::user_text("instead"));
        assert_eq!(here.load(id).unwrap(), [Message::user_text("summary"), Message::user_text("instead")]);

        // Once the model named it, the list shows the name; a later name replaces it.
        assert_eq!(here.title(id), None);
        here.titled(id, "Login returns 500");
        assert_eq!((here.list()[0].title.as_str(), here.list()[0].prompts), ("Login returns 500", 4));
        here.titled(id, "Login bug");
        assert_eq!((here.title(id).as_deref(), here.list()[0].title.as_str()), (Some("Login bug"), "Login bug"));
        assert_eq!(here.load(id).unwrap().len(), 2, "a name is no part of the conversation");
        here.spent(id, "or/gpt", Tokens { input: 10, output: 2, ..Default::default() });
        here.spent(id, "or/gpt", Tokens { input: 5, output: 1, ..Default::default() });
        assert_eq!((here.list()[0].spent.input, here.list()[0].spent.output), (15, 3));
        assert_eq!(here.load(id).unwrap().len(), 2, "nor is what it cost");
        let unsaid = SessionId::new();
        here.spent(unsaid, "or/gpt", Tokens::default());
        assert!(!here.path(unsaid).exists(), "a cost alone makes no session");
        let _ = fs::remove_dir_all(&home);
        assert_eq!(encode(Path::new("/home/me/my project")), "-home-me-my-project");
    }

    #[test]
    fn activity_counts_prompts_by_local_day_over_every_folder() {
        let home = std::env::temp_dir().join(format!("sqwrt-activity-{}", std::process::id()));
        let _ = fs::remove_dir_all(&home);
        let project = home.join("work/my-app");
        fs::create_dir_all(&project).unwrap();
        let line = |at: u64, message: &Message| serde_json::to_string(&Record::Message { at, message: message.clone() }).unwrap();
        let write = |cwd: &Path, id: SessionId, lines: &[String]| {
            let dir = project_dir(&home, cwd);
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join(format!("{id}.jsonl")), lines.join("\n") + "\n").unwrap();
        };
        let day = 86_400;
        let today = 20_000 * day;
        let tool = Message {
            role: Role::User,
            content: vec![ContentBlock::ToolResult { tool_use_id: "c".into(), content: "ok".into(), is_error: false }],
        };
        let reply = Message { role: Role::Assistant, content: vec![ContentBlock::Text { text: "done".into() }] };
        // Three days in a row up to yesterday, in a folder elsewhere.
        write(&project, SessionId::new(), &[
            line(today - 3 * day, &Message::user_text("a")),
            line(today - 3 * day + 60, &reply),
            line(today - 3 * day + 120, &tool),
            line(today - 2 * day, &Message::user_text("b")),
            line(today - day, &Message::user_text("c")),
            "{\"type\":\"mess".into(),
        ]);
        // Late in the evening by UTC is the next day two hours east.
        let here = Path::new("/nowhere/here");
        let spent = |at: u64, model: &str, input, output| {
            let tokens = Tokens { input, output, ..Default::default() };
            serde_json::to_string(&Record::Spent { at, model: model.into(), tokens }).unwrap()
        };
        write(here, SessionId::new(), &[
            line(today - day + 23 * 3600, &Message::user_text("d")),
            spent(today - day + 23 * 3600 + 5, "or/gpt", 1000, 200),
            spent(today - day + 23 * 3600 + 9, "or/mini", 50, 10),
            line(today + 300, &reply),
            spent(today + 301, "or/gpt", 3000, 100),
        ]);
        write(here, SessionId::new(), &[line(today - 10 * day, &reply)]);

        let a = Activity::read_at(&home, here, today + 3600, 2 * 3600);
        assert_eq!(a.today, 20_000);
        assert_eq!(a.days.iter().map(|(d, n)| (d - a.today, *n)).collect::<Vec<_>>(), [(-3, 1), (-2, 1), (-1, 1), (0, 1)]);
        assert_eq!((a.prompts(), a.sessions, a.streaks()), (4, 2, (4, 4)), "a session without a prompt is none");
        assert_eq!(a.longest, 2 * day);
        let folders: Vec<_> = a.folders.iter().map(|f| (f.path.as_str(), f.sessions, f.prompts)).collect();
        assert_eq!(folders, [(homed(&sqwrt_tools::platform::shown(&project)).as_str(), 1, 3), ("/nowhere/here", 1, 1)], "the dash in my-app is found on disk");
        assert_eq!(a.busiest(), Some((20_000, 1)));
        let models: Vec<_> = a.models.iter().map(|s| (s.model.as_str(), s.tokens.input, s.tokens.output)).collect();
        assert_eq!(models, [("or/gpt", 4000, 300), ("or/mini", 50, 10)], "the most used first");
        assert_eq!(a.usd(), None);
        let a = a.priced(|m, t| (m == "or/gpt").then(|| t.input as f64 / 1000.0));
        assert_eq!((a.usd(), a.spent().input), (Some(4.0), 4050));
        assert_eq!(a.folders[1].spent.output, 310);

        let later = Activity::read_at(&home, here, today + 3 * day, 0);
        assert_eq!(later.streaks(), (0, 3), "a run that stopped before yesterday is over");
        assert_eq!(Activity::read_at(&home.join("none"), here, today, 0).sessions, 0);
        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn pictures_are_kept_as_files_beside_the_sessions() {
        let home = std::env::temp_dir().join(format!("sqwrt-sessions-images-{}", std::process::id()));
        let _ = fs::remove_dir_all(&home);
        let sessions = Sessions::for_dir(&home, Path::new("/work/app"));
        let id = SessionId::new();
        let image = sqwrt_llm::Image::from_bytes(&[0x89, b'P', b'N', b'G', 1, 2, 3, 4, 5, 6, 7, 8]).unwrap();
        let shown = Message::user("look", vec![image.clone()]);
        sessions.record(id, &shown);
        sessions.record(id, &shown);

        let line = fs::read_to_string(sessions.path(id)).unwrap();
        assert!(!line.contains(&image.data) && line.contains("file:"), "the line names the file: {line}");
        let files: Vec<_> = fs::read_dir(sessions.images()).unwrap().flatten().map(|e| e.path()).collect();
        assert_eq!(files.len(), 1, "the same picture is kept once");
        assert!(files[0].extension().is_some_and(|e| e == "png"));
        assert_eq!(sessions.load(id).unwrap(), [shown.clone(), shown], "and comes back whole");
        assert_eq!(sessions.list()[0].prompts, 2);

        fs::remove_file(&files[0]).unwrap();
        let loaded = sessions.load(id).unwrap();
        assert!(matches!(&loaded[0].content[1], ContentBlock::Text { text } if text.contains("its file is gone")));
        let _ = fs::remove_dir_all(&home);
    }
}
