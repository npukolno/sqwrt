//! What the agent knows before the first message: instruction files from the
//! project and the user, and remembered facts.
//!
//! - Instructions: `AGENTS.md`, `SQWRT.md` or `CLAUDE.md` in the launch
//!   directory and every parent up to the repository root (or `/`), plus
//!   `$SQWRT_HOME/SQWRT.md` for every project. Read-only for sqwrt.
//! - Memory: bullet lists sqwrt owns, kept out of the repository —
//!   `$SQWRT_HOME/memory.md` (everywhere) and
//!   `$SQWRT_HOME/projects/<launch dir>/memory.md` (this folder).

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::Result;
use futures::future::BoxFuture;
use serde_json::{Value, json};
use sqwrt_tools::{Risk, Tool, ToolContext, ToolOutput};

use crate::sessions::project_dir;

const INSTRUCTION_NAMES: [&str; 3] = ["AGENTS.md", "SQWRT.md", "CLAUDE.md"];
/// Per file, so one huge file cannot crowd out the conversation.
const MAX_FILE_BYTES: usize = 40_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    /// This launch directory.
    Project,
    /// Every project.
    Global,
}

impl Scope {
    pub fn name(self) -> &'static str {
        match self {
            Scope::Project => "project",
            Scope::Global => "global",
        }
    }
}

/// Where instructions and memory live for one launch directory.
#[derive(Debug, Clone)]
pub struct Context {
    home: PathBuf,
    cwd: PathBuf,
}

impl Context {
    pub fn new(home: &Path, cwd: &Path) -> Self {
        Self { home: home.to_owned(), cwd: cwd.to_owned() }
    }

    /// Instruction files, outermost first, so nearer ones read last and win.
    pub fn instruction_files(&self) -> Vec<PathBuf> {
        let mut dirs = Vec::new();
        for dir in self.cwd.ancestors() {
            dirs.push(dir.to_owned());
            if dir.join(".git").exists() {
                break;
            }
        }
        let mut files: Vec<PathBuf> = vec![self.home.join("SQWRT.md")];
        // One file per directory: the first of the known names that exists.
        files.extend(
            dirs.iter().rev().filter_map(|d| INSTRUCTION_NAMES.iter().map(|n| d.join(n)).find(|p| p.is_file())),
        );
        files.retain(|p| p.is_file());
        files
    }

    pub fn memory_file(&self, scope: Scope) -> PathBuf {
        match scope {
            Scope::Global => self.home.join("memory.md"),
            Scope::Project => project_dir(&self.home, &self.cwd).join("memory.md"),
        }
    }

    /// Remembered facts, one per bullet.
    pub fn memories(&self, scope: Scope) -> Vec<String> {
        fs::read_to_string(self.memory_file(scope))
            .unwrap_or_default()
            .lines()
            .filter_map(|l| l.strip_prefix("- "))
            .map(|l| l.trim().to_owned())
            .filter(|l| !l.is_empty())
            .collect()
    }

    pub fn remember(&self, scope: Scope, fact: &str) -> Result<()> {
        let fact = fact.split_whitespace().collect::<Vec<_>>().join(" ");
        anyhow::ensure!(!fact.is_empty(), "nothing to remember");
        if self.memories(scope).contains(&fact) {
            return Ok(());
        }
        let path = self.memory_file(scope);
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        let mut f = fs::OpenOptions::new().create(true).append(true).open(path)?;
        writeln!(f, "- {fact}")?;
        Ok(())
    }

    pub fn forget(&self, scope: Scope, fact: &str) -> Result<()> {
        let kept: Vec<String> = self.memories(scope).into_iter().filter(|m| m != fact).map(|m| format!("- {m}\n")).collect();
        fs::write(self.memory_file(scope), kept.concat())?;
        Ok(())
    }

    /// The part of the system prompt that carries all of this.
    pub fn render(&self) -> String {
        let mut out = String::new();
        for path in self.instruction_files() {
            let Ok(mut text) = fs::read_to_string(&path) else { continue };
            if text.len() > MAX_FILE_BYTES {
                let mut cut = MAX_FILE_BYTES;
                while !text.is_char_boundary(cut) {
                    cut -= 1;
                }
                text.truncate(cut);
                text.push_str("\n… [truncated]");
            }
            out.push_str(&format!("\n\n# Instructions from {}\n\n{}", path.display(), text.trim()));
        }
        let mut memory = String::new();
        for scope in [Scope::Global, Scope::Project] {
            for m in self.memories(scope) {
                memory.push_str(&format!("\n- ({}) {m}", scope.name()));
            }
        }
        if !memory.is_empty() {
            out.push_str("\n\n# Memory\n\nFacts remembered from earlier sessions:");
            out.push_str(&memory);
        }
        out
    }
}

/// Lets the agent keep a fact for later sessions.
pub struct Remember(pub Arc<Context>);

impl Tool for Remember {
    fn name(&self) -> &str {
        "remember"
    }

    fn description(&self) -> &str {
        "Save a short fact for future sessions: a user preference, a project convention, a command \
         that works, a decision and why. One self-contained sentence. Use scope `global` for things \
         about the user that hold everywhere, `project` (default) for this project. Do not save what \
         the code or git history already says, or anything secret."
    }

    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "fact": { "type": "string" },
                "scope": { "type": "string", "enum": ["project", "global"] }
            },
            "required": ["fact"]
        })
    }

    /// It only writes sqwrt's own memory file, never the project.
    fn risk(&self) -> Risk {
        Risk::ReadOnly
    }

    fn run<'a>(&'a self, input: Value, _ctx: &'a ToolContext) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            let Some(fact) = input.get("fact").and_then(Value::as_str) else {
                return ToolOutput::err("missing `fact`");
            };
            let scope = match input.get("scope").and_then(Value::as_str) {
                Some("global") => Scope::Global,
                _ => Scope::Project,
            };
            match self.0.remember(scope, fact) {
                Ok(()) => ToolOutput::ok(format!("remembered ({})", scope.name())),
                Err(e) => ToolOutput::err(format!("{e:#}")),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instructions_walk_up_to_the_repo_and_memory_round_trips() {
        let tmp = std::env::temp_dir().join(format!("sqwrt-context-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let (home, repo) = (tmp.join("home"), tmp.join("outside/repo"));
        let cwd = repo.join("crates/app");
        fs::create_dir_all(&cwd).unwrap();
        fs::create_dir_all(repo.join(".git")).unwrap();
        fs::create_dir_all(&home).unwrap();
        fs::write(tmp.join("outside/AGENTS.md"), "beyond the repo").unwrap();
        fs::write(repo.join("AGENTS.md"), "use cargo nextest").unwrap();
        fs::write(repo.join("CLAUDE.md"), "shadowed by AGENTS.md").unwrap();
        fs::write(cwd.join("CLAUDE.md"), "app specific").unwrap();
        fs::write(home.join("SQWRT.md"), "answer in Russian").unwrap();

        let ctx = Context::new(&home, &cwd);
        assert_eq!(ctx.instruction_files(), [home.join("SQWRT.md"), repo.join("AGENTS.md"), cwd.join("CLAUDE.md")]);

        ctx.remember(Scope::Project, "tests  need\nDOCKER=1").unwrap();
        ctx.remember(Scope::Project, "tests need DOCKER=1").unwrap();
        ctx.remember(Scope::Global, "prefers short answers").unwrap();
        assert_eq!(ctx.memories(Scope::Project), ["tests need DOCKER=1"]);

        let text = ctx.render();
        assert!(text.contains("use cargo nextest") && text.contains("app specific") && text.contains("answer in Russian"));
        assert!(!text.contains("beyond the repo") && !text.contains("shadowed"));
        assert!(text.contains("- (global) prefers short answers") && text.contains("- (project) tests need DOCKER=1"));

        ctx.forget(Scope::Project, "tests need DOCKER=1").unwrap();
        assert!(ctx.memories(Scope::Project).is_empty());
        let _ = fs::remove_dir_all(&tmp);
    }
}
