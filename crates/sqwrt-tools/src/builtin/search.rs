//! `grep` and `glob`: search the project the way a developer would, skipping
//! what .gitignore skips.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use futures::future::BoxFuture;
use globset::{Glob, GlobMatcher};
use ignore::WalkBuilder;
use regex::RegexBuilder;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{Risk, Tool, ToolContext, ToolOutput, truncate};

const MAX_BYTES: usize = 40_000;
const DEFAULT_MATCHES: usize = 200;
const MAX_FILES: usize = 500;

/// Files under `root` that .gitignore and hidden-file rules keep, optionally
/// narrowed by a glob relative to `root`.
fn walk(root: &Path, glob: Option<&GlobMatcher>) -> Vec<PathBuf> {
    WalkBuilder::new(root)
        .build()
        .flatten()
        .filter(|e| e.file_type().is_some_and(|t| t.is_file()))
        .map(|e| e.into_path())
        .filter(|p| glob.is_none_or(|g| g.is_match(p.strip_prefix(root).unwrap_or(p))))
        .collect()
}

fn matcher(pattern: &str) -> Result<GlobMatcher, String> {
    // `*.rs` should match in any directory, like most tools treat it.
    let pattern = if pattern.contains('/') { pattern.to_owned() } else { format!("**/{pattern}") };
    Glob::new(&pattern).map(|g| g.compile_matcher()).map_err(|e| format!("bad glob: {e}"))
}

fn display(path: &Path, cwd: &Path) -> String {
    path.strip_prefix(cwd).unwrap_or(path).display().to_string()
}

pub struct Grep;

#[derive(Deserialize)]
struct GrepInput {
    pattern: String,
    path: Option<String>,
    glob: Option<String>,
    #[serde(default)]
    ignore_case: bool,
    #[serde(default)]
    files_only: bool,
    max_matches: Option<usize>,
}

impl Tool for Grep {
    fn name(&self) -> &str {
        "grep"
    }

    fn description(&self) -> &str {
        "Search file contents with a regular expression (Rust regex syntax). Skips files ignored by \
         .gitignore. Returns `path:line: text` per match, or just paths with files_only."
    }

    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "pattern": { "type": "string", "description": "Regular expression" },
                "path": { "type": "string", "description": "File or directory to search; default the working directory" },
                "glob": { "type": "string", "description": "Only files matching this glob, e.g. *.rs or src/**/*.ts" },
                "ignore_case": { "type": "boolean" },
                "files_only": { "type": "boolean", "description": "List matching files instead of lines" },
                "max_matches": { "type": "integer", "minimum": 1 }
            },
            "required": ["pattern"]
        })
    }

    fn risk(&self) -> Risk {
        Risk::ReadOnly
    }

    fn run<'a>(&'a self, input: Value, ctx: &'a ToolContext) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            let input: GrepInput = match serde_json::from_value(input) {
                Ok(i) => i,
                Err(e) => return ToolOutput::err(format!("invalid input: {e}")),
            };
            let cwd = ctx.cwd.clone();
            match tokio::task::spawn_blocking(move || grep(&input, &cwd)).await {
                Ok(Ok(out)) => ToolOutput::ok(truncate(out, MAX_BYTES)),
                Ok(Err(e)) => ToolOutput::err(e),
                Err(e) => ToolOutput::err(e.to_string()),
            }
        })
    }
}

fn grep(input: &GrepInput, cwd: &Path) -> Result<String, String> {
    let re = RegexBuilder::new(&input.pattern)
        .case_insensitive(input.ignore_case)
        .build()
        .map_err(|e| format!("bad pattern: {e}"))?;
    let root = cwd.join(input.path.as_deref().unwrap_or("."));
    let glob = input.glob.as_deref().map(matcher).transpose()?;
    let files = if root.is_file() { vec![root.clone()] } else { walk(&root, glob.as_ref()) };
    let max = input.max_matches.unwrap_or(DEFAULT_MATCHES);

    let mut out = Vec::new();
    for file in files {
        // Binary and unreadable files are skipped.
        let Ok(text) = std::fs::read_to_string(&file) else { continue };
        if input.files_only {
            if re.is_match(&text) {
                out.push(display(&file, cwd));
            }
        } else {
            for (i, line) in text.lines().enumerate().filter(|(_, l)| re.is_match(l)) {
                out.push(format!("{}:{}: {}", display(&file, cwd), i + 1, line.trim_end()));
                if out.len() >= max {
                    break;
                }
            }
        }
        if out.len() >= max {
            out.push(format!("… stopped at {max} matches"));
            break;
        }
    }
    Ok(if out.is_empty() { "no matches".into() } else { out.join("\n") })
}

pub struct GlobTool;

#[derive(Deserialize)]
struct GlobInput {
    pattern: String,
    path: Option<String>,
}

impl Tool for GlobTool {
    fn name(&self) -> &str {
        "glob"
    }

    fn description(&self) -> &str {
        "Find files by name pattern, e.g. **/*.rs or src/**/mod.rs. Skips files ignored by .gitignore. \
         Newest first."
    }

    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "pattern": { "type": "string" },
                "path": { "type": "string", "description": "Directory to search; default the working directory" }
            },
            "required": ["pattern"]
        })
    }

    fn risk(&self) -> Risk {
        Risk::ReadOnly
    }

    fn run<'a>(&'a self, input: Value, ctx: &'a ToolContext) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            let input: GlobInput = match serde_json::from_value(input) {
                Ok(i) => i,
                Err(e) => return ToolOutput::err(format!("invalid input: {e}")),
            };
            let cwd = ctx.cwd.clone();
            let found = tokio::task::spawn_blocking(move || -> Result<String, String> {
                let root = cwd.join(input.path.as_deref().unwrap_or("."));
                let glob = matcher(&input.pattern)?;
                let mut files: Vec<(SystemTime, PathBuf)> = walk(&root, Some(&glob))
                    .into_iter()
                    .map(|p| (p.metadata().and_then(|m| m.modified()).unwrap_or(SystemTime::UNIX_EPOCH), p))
                    .collect();
                files.sort_by_key(|f| std::cmp::Reverse(f.0));
                let total = files.len();
                let mut out: Vec<String> = files.iter().take(MAX_FILES).map(|(_, p)| display(p, &cwd)).collect();
                if total > MAX_FILES {
                    out.push(format!("… {} more", total - MAX_FILES));
                }
                Ok(if out.is_empty() { "no files".into() } else { out.join("\n") })
            })
            .await;
            match found {
                Ok(Ok(out)) => ToolOutput::ok(out),
                Ok(Err(e)) => ToolOutput::err(e),
                Err(e) => ToolOutput::err(e.to_string()),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn grep_and_glob_respect_gitignore() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::create_dir_all(root.join("target")).unwrap();
        std::fs::write(root.join(".gitignore"), "target/\n").unwrap();
        std::fs::write(root.join("src/main.rs"), "fn main() {\n    hello();\n}\n").unwrap();
        std::fs::write(root.join("src/lib.rs"), "pub fn hello() {}\n").unwrap();
        std::fs::write(root.join("target/gen.rs"), "fn hello() {}\n").unwrap();
        // The ignore crate only honours .gitignore inside a git repository.
        std::fs::create_dir_all(root.join(".git")).unwrap();
        let ctx = ToolContext { cwd: root.to_owned() };

        let out = Grep.run(json!({ "pattern": "hello" }), &ctx).await;
        assert!(!out.is_error);
        assert!(out.content.contains("src/main.rs:2:     hello();") && out.content.contains("src/lib.rs:1:"));
        assert!(!out.content.contains("target"), "{}", out.content);

        let out = Grep.run(json!({ "pattern": "HELLO", "ignore_case": true, "files_only": true, "glob": "lib.rs" }), &ctx).await;
        assert_eq!(out.content, "src/lib.rs");

        let out = GlobTool.run(json!({ "pattern": "*.rs" }), &ctx).await;
        let mut files: Vec<&str> = out.content.lines().collect();
        files.sort();
        assert_eq!(files, ["src/lib.rs", "src/main.rs"]);

        assert!(Grep.run(json!({ "pattern": "(" }), &ctx).await.is_error);
    }
}
