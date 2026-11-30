//! Checkpoints: the project's files as they were at each prompt, so that
//! `/rewind` can put them back, whatever changed them: the file tools, a
//! shell command or a subagent.
//!
//! They are kept in a git repository of sqwrt's own, beside the sessions,
//! with the project as its work tree. The project's own repository, its
//! index and its history are never touched. `.gitignore` says what belongs
//! to the project, so build output is neither saved nor put back; outside a
//! git repository nothing says so, and files are not saved.

use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use futures::future::BoxFuture;
use sqwrt_core::{Checkpoints, Restored};
use tokio::process::Command;

use crate::sessions::project_dir;
use crate::trust::project_root;

/// A first save hashes every file of the project; later ones only what changed.
const TIMEOUT: Duration = Duration::from_secs(30);

pub struct Shadow {
    git_dir: PathBuf,
    root: PathBuf,
    /// Saving cannot work here (no git, a project too large): not tried again.
    off: AtomicBool,
    /// A failure was told; the next ones are not, a prompt each would be noise.
    told: AtomicBool,
}

impl Shadow {
    /// For the repository `cwd` is in; None outside of one.
    pub fn for_dir(home: &Path, cwd: &Path) -> Option<Self> {
        let root = project_root(cwd);
        root.join(".git").exists().then(|| Self {
            git_dir: project_dir(home, root).join("checkpoints.git"),
            root: root.to_owned(),
            off: AtomicBool::new(false),
            told: AtomicBool::new(false),
        })
    }

    /// `git` on sqwrt's repository with the project as its work tree.
    async fn git(&self, args: &[&str]) -> Result<Output, String> {
        let mut cmd = Command::new("git");
        // Content goes in and out byte for byte, whatever the user's own
        // git is set up to do; LFS would fetch and store elsewhere.
        for setting in [
            "core.bare=false",
            "core.autocrlf=false",
            "core.fsmonitor=false",
            "advice.addEmbeddedRepo=false",
            "filter.lfs.clean=",
            "filter.lfs.smudge=",
            "filter.lfs.process=",
            "filter.lfs.required=false",
        ] {
            cmd.args(["-c", setting]);
        }
        cmd.args(args)
            .current_dir(&self.root)
            .env("GIT_DIR", &self.git_dir)
            .env("GIT_WORK_TREE", &self.root)
            .env("LC_ALL", "C")
            .env("GIT_TERMINAL_PROMPT", "0")
            .stdin(Stdio::null())
            .kill_on_drop(true);
        // What a hook or a rebase in progress would hand down.
        for inherited in ["GIT_INDEX_FILE", "GIT_OBJECT_DIRECTORY", "GIT_ALTERNATE_OBJECT_DIRECTORIES", "GIT_NAMESPACE", "GIT_PREFIX"] {
            cmd.env_remove(inherited);
        }
        match tokio::time::timeout(TIMEOUT, cmd.output()).await {
            Ok(Ok(out)) => Ok(out),
            Ok(Err(e)) => {
                self.off.store(true, Ordering::Relaxed);
                Err(format!("could not run git: {e}"))
            }
            Err(_) => {
                self.off.store(true, Ordering::Relaxed);
                // The killed git held it.
                let _ = std::fs::remove_file(self.git_dir.join("index.lock"));
                Err(format!("saving the project's files took more than {}s", TIMEOUT.as_secs()))
            }
        }
    }

    /// The same, as an error when git says no.
    async fn git_ok(&self, args: &[&str]) -> Result<String, String> {
        let out = self.git(args).await?;
        if out.status.success() {
            Ok(String::from_utf8_lossy(&out.stdout).into_owned())
        } else {
            Err(first_line(&out.stderr))
        }
    }

    /// The project's files as they are now, as a git tree.
    async fn snapshot(&self) -> Result<String, String> {
        if !self.git_dir.join("HEAD").exists() {
            std::fs::create_dir_all(&self.git_dir).map_err(|e| format!("{}: {e}", self.git_dir.display()))?;
            let init = Command::new("git").args(["init", "--quiet", "--bare"]).arg(&self.git_dir).stdin(Stdio::null()).output().await;
            match init {
                Ok(out) if out.status.success() => {}
                Ok(out) => return Err(first_line(&out.stderr)),
                Err(e) => {
                    self.off.store(true, Ordering::Relaxed);
                    return Err(format!("could not run git: {e}"));
                }
            }
        }
        // Exit 1: some files could not be read and were left out, which is
        // better than no checkpoint. Anything else is git itself failing.
        let add = self.git(&["add", "-A", "--ignore-errors", "."]).await?;
        if !matches!(add.status.code(), Some(0 | 1)) {
            return Err(first_line(&add.stderr));
        }
        Ok(self.git_ok(&["write-tree"]).await?.trim().to_owned())
    }

    async fn put_back(&self, saved: &str) -> Result<Restored, String> {
        // The index then matches the files, which lets git remove what was
        // added since, and what is there now is kept to undo this.
        let before = self.snapshot().await?;
        let changed: Vec<String> = self
            .git_ok(&["diff-tree", "-r", "--name-only", "--no-renames", "-z", saved, &before])
            .await?
            .split('\0')
            .filter(|p| !p.is_empty())
            .map(str::to_owned)
            .collect();
        if !changed.is_empty() {
            self.git_ok(&["read-tree", "--reset", "-u", saved]).await?;
        }
        Ok(Restored { before, changed })
    }
}

impl Shadow {
    /// What changed in the project's files since they were saved as
    /// `saved`, as a patch; empty when nothing did.
    pub async fn changed_since(&self, saved: &str) -> Result<String, String> {
        let now = self.snapshot().await?;
        self.git_ok(&["diff", "--no-color", "--no-ext-diff", "--no-renames", saved, &now]).await
    }
}

fn first_line(stderr: &[u8]) -> String {
    let text = String::from_utf8_lossy(stderr);
    text.lines().find(|l| !l.trim().is_empty()).unwrap_or("git failed").trim().to_owned()
}

impl Checkpoints for Shadow {
    fn save(&self) -> BoxFuture<'_, Result<Option<String>, String>> {
        Box::pin(async move {
            if self.off.load(Ordering::Relaxed) {
                return Ok(None);
            }
            match self.snapshot().await {
                Ok(tree) => Ok(Some(tree)),
                Err(_) if self.told.swap(true, Ordering::Relaxed) => Ok(None),
                Err(why) => Err(why),
            }
        })
    }

    fn restore<'a>(&'a self, saved: &'a str) -> BoxFuture<'a, Result<Restored, String>> {
        Box::pin(self.put_back(saved))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: PathBuf, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    #[tokio::test]
    async fn files_go_back_and_the_repository_is_left_alone() {
        let dir = std::env::temp_dir().join(format!("sqwrt-checkpoints-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (home, repo) = (dir.join("home"), dir.join("repo"));
        std::fs::create_dir_all(&repo).unwrap();
        assert!(Shadow::for_dir(&home, &repo).is_none(), "not a repository: nothing says what the project is");
        assert!(std::process::Command::new("git").args(["init", "--quiet"]).arg(&repo).status().unwrap().success());
        write(repo.join(".gitignore"), "target/\n");
        write(repo.join("src/a.rs"), "one\n");
        write(repo.join("src/gone.rs"), "to be deleted\n");
        write(repo.join("target/out"), "built\n");
        let real_index = std::fs::read(repo.join(".git/index")).ok();

        let shadow = Shadow::for_dir(&home, &repo.join("src")).unwrap();
        let saved = shadow.save().await.unwrap().unwrap();
        assert_eq!(shadow.changed_since(&saved).await.unwrap(), "", "nothing changed yet");
        assert_eq!(shadow.save().await.unwrap().unwrap(), saved, "nothing changed, the same files");

        // What a turn does: an edit, a deletion, a new file, a rebuild.
        write(repo.join("src/a.rs"), "two\n");
        std::fs::remove_file(repo.join("src/gone.rs")).unwrap();
        write(repo.join("src/new/b.rs"), "new\n");
        write(repo.join("target/out"), "rebuilt\n");
        let patch = shadow.changed_since(&saved).await.unwrap();
        assert!(patch.contains("--- a/src/a.rs\n+++ b/src/a.rs") && patch.contains("-one\n+two"), "{patch}");
        assert!(patch.contains("+++ b/src/new/b.rs") && patch.contains("--- a/src/gone.rs") && !patch.contains("target/out"), "{patch}");

        let done = shadow.restore(&saved).await.unwrap();
        assert_eq!(done.changed, ["src/a.rs", "src/gone.rs", "src/new/b.rs"]);
        assert_eq!(std::fs::read_to_string(repo.join("src/a.rs")).unwrap(), "one\n");
        assert_eq!(std::fs::read_to_string(repo.join("src/gone.rs")).unwrap(), "to be deleted\n");
        assert!(!repo.join("src/new").exists(), "what was added since is gone, with its folder");
        assert_eq!(std::fs::read_to_string(repo.join("target/out")).unwrap(), "rebuilt\n", "ignored files are not the project's");
        assert_eq!(std::fs::read(repo.join(".git/index")).ok(), real_index, "the project's own index is untouched");
        assert!(home.join("projects").read_dir().unwrap().count() == 1 && !repo.join(".git/checkpoints.git").exists());

        // And forward again: the rewind itself can be undone.
        let undone = shadow.restore(&done.before).await.unwrap();
        assert_eq!(undone.changed.len(), 3);
        assert_eq!(std::fs::read_to_string(repo.join("src/a.rs")).unwrap(), "two\n");
        assert!(!repo.join("src/gone.rs").exists() && repo.join("src/new/b.rs").exists());
        assert!(shadow.restore(&done.before).await.unwrap().changed.is_empty(), "already there: nothing to do");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Answers each request with the next scripted response.
    struct Scripted(std::sync::Mutex<std::collections::VecDeque<Vec<sqwrt_llm::StreamEvent>>>);

    impl sqwrt_llm::Provider for Scripted {
        fn name(&self) -> &str {
            "scripted"
        }

        fn stream(
            &self,
            _: sqwrt_llm::Request,
        ) -> futures::stream::BoxStream<'static, Result<sqwrt_llm::StreamEvent, sqwrt_llm::LlmError>> {
            let events = self.0.lock().unwrap().pop_front().unwrap_or_default();
            Box::pin(futures::stream::iter(events.into_iter().map(Ok)))
        }
    }

    #[tokio::test]
    async fn a_session_takes_back_what_a_command_did_to_the_files() {
        use sqwrt_llm::{StopReason, StreamEvent};
        use sqwrt_protocol::{EventKind, Mode, Op};

        let dir = std::env::temp_dir().join(format!("sqwrt-checkpoints-session-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (home, repo) = (dir.join("home"), dir.join("repo"));
        std::fs::create_dir_all(&repo).unwrap();
        assert!(std::process::Command::new("git").args(["init", "--quiet"]).arg(&repo).status().unwrap().success());
        write(repo.join("a.txt"), "one\n");

        let command = serde_json::json!({ "command": "echo two > a.txt; echo new > b.txt" });
        let script = vec![
            vec![
                StreamEvent::ToolUse { id: "c1".into(), name: "bash".into(), input: command },
                StreamEvent::Done { stop: StopReason::ToolUse },
            ],
            vec![StreamEvent::TextDelta("changed them".into()), StreamEvent::Done { stop: StopReason::EndTurn }],
        ];
        let agent = sqwrt_core::Agent {
            provider: std::sync::Arc::new(Scripted(std::sync::Mutex::new(script.into()))),
            model: "m".into(),
            resolver: None,
            tools: sqwrt_tools::ToolRegistry::builtins(),
            policy: sqwrt_core::Policy::default(),
            system: None,
            ctx: sqwrt_tools::ToolContext::new(&repo),
            max_tokens: 1024,
            effort: None,
            journal: None,
            mode: Mode::Bypass,
            context_window: None,
            hooks: None,
            approved: Default::default(),
            checkpoints: Some(std::sync::Arc::new(Shadow::for_dir(&home, &repo).unwrap())),
            vision: None,
            titles: false,
        };
        let (tx, mut events) = tokio::sync::mpsc::unbounded_channel();
        let session = agent.spawn(tx, None);
        let mut until = async |wanted: fn(&EventKind) -> bool| loop {
            let event = tokio::time::timeout(Duration::from_secs(20), events.recv()).await.expect("no event").unwrap();
            if wanted(&event.kind) {
                return event.kind;
            }
        };

        session.ops.send(Op::UserInput { text: "change them".into(), images: vec![] }).unwrap();
        until(|e| matches!(e, EventKind::TurnComplete)).await;
        assert_eq!(std::fs::read_to_string(repo.join("a.txt")).unwrap(), "two\n");
        assert!(repo.join("b.txt").exists());

        session.ops.send(Op::Rewind { checkpoint: 0, conversation: true, files: true }).unwrap();
        let EventKind::Rewound { files: Some(mut files), .. } = until(|e| matches!(e, EventKind::Rewound { .. } | EventKind::Error { .. })).await
        else {
            panic!("the rewind failed")
        };
        files.sort();
        assert_eq!(files, ["a.txt", "b.txt"]);
        assert_eq!(std::fs::read_to_string(repo.join("a.txt")).unwrap(), "one\n", "as it was before the prompt");
        assert!(!repo.join("b.txt").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
