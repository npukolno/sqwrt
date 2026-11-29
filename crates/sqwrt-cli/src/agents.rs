//! Subagent definitions: Markdown files whose frontmatter names the agent,
//! says when to use it and which tools it gets, and whose body is its
//! instructions. Same layout as Claude Code's `.claude/agents`, so those
//! work too. Two agents are built in.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use sqwrt_core::AgentDef;

use crate::skills::{frontmatter, split};

/// Told to every subagent.
pub const NOTE: &str = "\n\n# You are a subagent\n\nAnother agent gave you this task; you are not talking \
to the user. Work on your own with the tools you have and do not ask questions. When done, reply with a \
concise, complete report: what you found or changed, with file paths and line numbers. That reply is the only \
thing the other agent sees.";

fn builtin() -> Vec<AgentDef> {
    vec![
        AgentDef {
            name: "general-purpose".into(),
            description: "Multi-step work on its own: research, searching code, making changes. The default.".into(),
            prompt: String::new(),
            tools: None,
            model: None,
            source: "built-in",
        },
        AgentDef {
            name: "explore".into(),
            description: "Fast, read-only search of the codebase: find files, definitions and usages, explain how \
                          something works. Say how thorough to be."
                .into(),
            prompt: "Search efficiently: start with glob and grep, read only what answers the question, and stop \
                     when you can answer. You cannot change anything."
                .into(),
            tools: Some(vec!["read_file".into(), "grep".into(), "glob".into(), "web_fetch".into(), "web_search".into()]),
            model: None,
            source: "built-in",
        },
    ]
}

/// Agents visible from `cwd`: the built-ins, then files from
/// `~/.claude/agents`, `$SQWRT_HOME/agents`, the project's `.claude/agents`
/// and `.sqwrt/agents`, later ones replacing earlier ones by name.
pub fn discover(home: &Path, cwd: &Path) -> Vec<AgentDef> {
    discover_in(home, cwd, std::env::var_os("HOME").map(PathBuf::from))
}

fn discover_in(home: &Path, cwd: &Path, user_home: Option<PathBuf>) -> Vec<AgentDef> {
    let root = cwd.ancestors().find(|d| d.join(".git").exists()).unwrap_or(cwd);
    let mut places: Vec<(PathBuf, &'static str)> = Vec::new();
    if let Some(h) = &user_home {
        places.push((h.join(".claude/agents"), "claude"));
    }
    places.push((home.join("agents"), "user"));
    places.push((root.join(".claude/agents"), "claude"));
    places.push((root.join(".sqwrt/agents"), "project"));

    let mut found: BTreeMap<String, AgentDef> = BTreeMap::new();
    for (dir, source) in places {
        let Ok(entries) = fs::read_dir(&dir) else { continue };
        let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        paths.sort();
        for path in paths.into_iter().filter(|p| p.extension().is_some_and(|e| e == "md")) {
            let Ok(text) = fs::read_to_string(&path) else { continue };
            let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
            if let Some(def) = parse(&text, &stem, source) {
                found.insert(def.name.clone(), def);
            }
        }
    }
    let mut out: Vec<AgentDef> = builtin().into_iter().map(|b| found.remove(&b.name).unwrap_or(b)).collect();
    out.extend(found.into_values());
    out
}

fn parse(text: &str, stem: &str, source: &'static str) -> Option<AgentDef> {
    let (front, body) = split(text)?;
    let fields = frontmatter(front);
    let description = fields.get("description")?.clone();
    let tools = fields.get("tools").map(|t| tool_names(t)).filter(|t| !t.is_empty());
    // Claude's `sonnet`, `opus`, `inherit` mean nothing here; a
    // `provider/model` picks a model.
    let model = fields.get("model").filter(|m| m.contains('/')).cloned();
    Some(AgentDef {
        name: fields.get("name").cloned().unwrap_or_else(|| stem.to_owned()),
        description,
        prompt: body.trim().to_owned(),
        tools,
        model,
        source,
    })
}

/// A `tools:` list, Claude's tool names turned into sqwrt's.
fn tool_names(list: &str) -> Vec<String> {
    list.trim_matches(['[', ']'])
        .split(',')
        .map(|t| t.trim().trim_matches(['"', '\'']))
        .filter(|t| !t.is_empty())
        .filter_map(|t| {
            Some(match t {
                "Bash" => "bash",
                "Read" => "read_file",
                "Edit" | "MultiEdit" => "edit",
                "Write" => "write_file",
                "Grep" => "grep",
                "Glob" | "LS" => "glob",
                "WebFetch" => "web_fetch",
                "WebSearch" => "web_search",
                "TodoWrite" => "todo_write",
                "BashOutput" => "bash_output",
                "KillShell" | "KillBash" => "kill_shell",
                // Claude-only tools have nothing to map to.
                "TodoRead" | "NotebookEdit" | "NotebookRead" | "Task" => return None,
                other => other,
            })
        })
        .map(str::to_owned)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_agents_with_claude_tool_names() {
        let tmp = std::env::temp_dir().join(format!("sqwrt-agents-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let (home, repo) = (tmp.join("home"), tmp.join("repo"));
        fs::create_dir_all(repo.join(".git")).unwrap();
        fs::create_dir_all(repo.join(".claude/agents")).unwrap();
        fs::create_dir_all(repo.join(".sqwrt/agents")).unwrap();
        fs::write(
            repo.join(".claude/agents/reviewer.md"),
            "---\nname: reviewer\ndescription: Reviews diffs\ntools: Read, Grep, Bash, WebFetch\nmodel: sonnet\n---\n\nYou review code.\n",
        )
        .unwrap();
        fs::write(
            repo.join(".sqwrt/agents/explore.md"),
            "---\ndescription: My own explorer\nmodel: openrouter/fast\n---\nBe quick.\n",
        )
        .unwrap();
        fs::write(repo.join(".sqwrt/agents/notes.md"), "no frontmatter").unwrap();

        let found = discover_in(&home, &repo, None);
        let names: Vec<_> = found.iter().map(|d| (d.name.as_str(), d.source)).collect();
        assert_eq!(names, [("general-purpose", "built-in"), ("explore", "project"), ("reviewer", "claude")]);
        assert_eq!(found[1].model.as_deref(), Some("openrouter/fast"));
        assert_eq!(found[1].prompt, "Be quick.");
        assert_eq!(
            found[2].tools.as_deref(),
            Some(&["read_file".to_owned(), "grep".into(), "bash".into(), "web_fetch".into()][..])
        );
        assert_eq!(found[2].model, None);
        let _ = fs::remove_dir_all(&tmp);
    }
}
