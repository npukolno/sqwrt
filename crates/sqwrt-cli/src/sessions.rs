//! Saved sessions, Claude Code style: one JSONL file per session under
//! `$SQWRT_HOME/projects/<launch dir>/`, so every directory has its own list.
//! A line is written as each message joins the conversation; the file only
//! appears once there is something to keep. Pictures are kept apart, as
//! files in `images/` named by their content: a line only names the file,
//! so a session with screenshots stays quick to list and to read.

use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqwrt_core::Journal;
use sqwrt_llm::{ContentBlock, Message, Role};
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
                let mut named = None;
                let history: Vec<Message> = records(&path).ok()?.into_iter().filter_map(|r| match r {
                    Record::Message { message, .. } => Some(message),
                    Record::Title { title, .. } => {
                        named = Some(title);
                        None
                    }
                    Record::Compact { .. } | Record::Rewind { .. } => None,
                }).collect();
                let mut prompts = history.iter().filter_map(prompt);
                let first = prompts.next()?.lines().next().unwrap_or_default().trim().to_owned();
                Some(Summary { id, title: named.unwrap_or(first), prompts: 1 + prompts.count(), modified })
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
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

impl Sessions {
    fn append(&self, session: SessionId, record: &Record) -> Result<()> {
        fs::create_dir_all(&self.dir)?;
        let mut line = serde_json::to_string(record)?;
        line.push('\n');
        let path = self.path(session);
        // A crash can leave a torn last line; start on a fresh one so this
        // record is not glued to it.
        let torn = fs::read(&path).ok().is_some_and(|b| b.last().is_some_and(|c| *c != b'\n'));
        if torn {
            line.insert(0, '\n');
        }
        let mut f = OpenOptions::new().create(true).append(true).open(&path)?;
        f.write_all(line.as_bytes())?;
        Ok(())
    }
}

/// The records of a session file; a torn last line (a crash mid-write) is skipped.
fn records(path: &Path) -> Result<Vec<Record>> {
    let f = fs::File::open(path).with_context(|| format!("no session at {}", path.display()))?;
    Ok(BufReader::new(f).lines().map_while(Result::ok).filter_map(|l| serde_json::from_str::<Record>(&l).ok()).collect())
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
            Record::Title { .. } => {}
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
        let _ = fs::remove_dir_all(&home);
        assert_eq!(encode(Path::new("/home/me/my project")), "-home-me-my-project");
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
