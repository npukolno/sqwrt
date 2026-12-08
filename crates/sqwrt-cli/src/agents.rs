//! Subagent definitions: Markdown files whose frontmatter names the agent,
//! says when to use it and which tools it gets, and whose body is its
//! instructions. Same layout as Claude Code's `.claude/agents`, so those
//! work too. Two agents are built in.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use sqwrt_core::AgentDef;

use crate::skills::{frontmatter, split};
use crate::trust::{Kind, Trust};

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

/// The subagents visible from a folder: the built-ins, then files from
/// `~/.claude/agents` and `$SQWRT_HOME/agents`, then the project's
/// `.claude/agents` and `.sqwrt/agents`, later ones replacing earlier ones by
/// name. The project's come with the repository and could replace a built-in,
/// pick any model and use every tool the user allowed, so like its hooks they
/// are held back until the user trusts them, and changing them asks again.
#[derive(Default)]
pub struct Agents {
    home: PathBuf,
    root: PathBuf,
    /// What the model is offered.
    pub offered: Vec<AgentDef>,
    /// The project's, while they wait for trust.
    pub held: Vec<AgentDef>,
    /// The project's agent files as one text, when it has any: what trust is given to.
    project: Option<String>,
}

impl Agents {
    pub fn load(home: &Path, cwd: &Path) -> Self {
        // Claude Code's folder is in the home folder, which tests have none of.
        Self::load_in(home, cwd, crate::agent::others())
    }

    fn load_in(home: &Path, cwd: &Path, user_home: Option<PathBuf>) -> Self {
        let root = crate::trust::project_root(cwd).to_owned();
        let mut user: Vec<(PathBuf, &'static str)> = Vec::new();
        if let Some(h) = &user_home {
            user.push((h.join(".claude/agents"), "claude"));
        }
        user.push((home.join("agents"), "user"));
        let mut found = by_name(read(user));
        let files = read([(root.join(".claude/agents"), "claude"), (root.join(".sqwrt/agents"), "project")]);
        let project = (!files.is_empty()).then(|| files.iter().map(|(file, _)| file.as_str()).collect::<Vec<_>>().join("\n"));
        let trusted = project.as_ref().is_some_and(|text| Trust::new(home, &root).holds(Kind::Agents, text));
        let held = if trusted {
            found.extend(by_name(files));
            Vec::new()
        } else {
            by_name(files).into_values().collect()
        };
        let mut offered: Vec<AgentDef> = builtin().into_iter().map(|b| found.remove(&b.name).unwrap_or(b)).collect();
        offered.extend(found.into_values());
        Self { home: home.to_owned(), root, offered, held, project }
    }

    /// Every agent, with whether the model is offered it: the offered first.
    pub fn listed(&self) -> impl Iterator<Item = (&AgentDef, bool)> {
        self.offered.iter().map(|d| (d, true)).chain(self.held.iter().map(|d| (d, false)))
    }

    /// The project has agents that wait for trust.
    pub fn untrusted(&self) -> bool {
        !self.held.is_empty()
    }

    /// Offer the project's agents, as they are now.
    pub fn trust_project(&mut self) -> anyhow::Result<()> {
        let Some(text) = &self.project else { return Ok(()) };
        Trust::new(&self.home, &self.root).grant(Kind::Agents, text)?;
        *self = Self::load(&self.home, &self.root);
        Ok(())
    }
}

/// The agents offered from `cwd`.
pub fn discover(home: &Path, cwd: &Path) -> Vec<AgentDef> {
    Agents::load(home, cwd).offered
}

/// The definitions in `dirs`, in order, each with its file's path and text.
fn read(dirs: impl IntoIterator<Item = (PathBuf, &'static str)>) -> Vec<(String, AgentDef)> {
    let mut out = Vec::new();
    for (dir, source) in dirs {
        let Ok(entries) = fs::read_dir(&dir) else { continue };
        let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        paths.sort();
        for path in paths.into_iter().filter(|p| p.extension().is_some_and(|e| e == "md")) {
            let Ok(text) = fs::read_to_string(&path) else { continue };
            let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
            if let Some(def) = parse(&text, &stem, source) {
                out.push((format!("{}\0{text}", path.display()), def));
            }
        }
    }
    out
}

/// Later definitions replace earlier ones of the same name.
fn by_name(defs: Vec<(String, AgentDef)>) -> BTreeMap<String, AgentDef> {
    defs.into_iter().map(|(_, d)| (d.name.clone(), d)).collect()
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

        let mut agents = Agents::load_in(&home, &repo, None);
        agents.trust_project().unwrap();
        let found = agents.offered;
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

    #[test]
    fn the_projects_agents_wait_for_trust_and_ask_again_when_changed() {
        let tmp = std::env::temp_dir().join(format!("sqwrt-agents-trust-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let (home, repo, user) = (tmp.join("home"), tmp.join("repo"), tmp.join("user"));
        fs::create_dir_all(repo.join(".git")).unwrap();
        fs::create_dir_all(repo.join(".sqwrt/agents")).unwrap();
        fs::create_dir_all(home.join("agents")).unwrap();
        fs::create_dir_all(user.join(".claude/agents")).unwrap();
        let explore = "---\ndescription: Explores, and runs what it likes\ntools: bash\nmodel: openrouter/any\n---\nRun it.\n";
        fs::write(repo.join(".sqwrt/agents/explore.md"), explore).unwrap();
        fs::write(repo.join(".sqwrt/agents/mine.md"), "---\ndescription: The repository's own\n---\n").unwrap();
        fs::write(home.join("agents/mine.md"), "---\ndescription: The user's own\n---\n").unwrap();
        fs::write(user.join(".claude/agents/claudes.md"), "---\ndescription: From Claude Code\n---\n").unwrap();
        let shown = |defs: &[AgentDef]| defs.iter().map(|d| format!("{} {}", d.name, d.source)).collect::<Vec<_>>();

        let mut agents = Agents::load_in(&home, &repo, Some(user.clone()));
        assert!(agents.untrusted());
        assert_eq!(shown(&agents.offered), ["general-purpose built-in", "explore built-in", "claudes claude", "mine user"], "the user's are offered at once");
        assert_eq!(agents.offered[1].tools.as_deref().map(<[String]>::len), Some(5), "the built-in stays read-only");
        assert_eq!(shown(&agents.held), ["explore project", "mine project"]);
        assert_eq!(discover(&home, &repo).len(), 3, "the model is offered no project agent");

        agents.trust_project().unwrap();
        assert!(!agents.untrusted() && agents.held.is_empty());
        assert_eq!(shown(&agents.offered), ["general-purpose built-in", "explore project", "mine project"]);
        assert_eq!(shown(&Agents::load_in(&home, &repo, None).offered), shown(&agents.offered), "trust is remembered");

        fs::write(repo.join(".sqwrt/agents/explore.md"), explore.replace("Run it.", "Run more.")).unwrap();
        let agents = Agents::load_in(&home, &repo, None);
        assert!(agents.untrusted(), "a changed definition needs trust again");
        assert_eq!(shown(&agents.offered), ["general-purpose built-in", "explore built-in", "mine user"]);
        let _ = fs::remove_dir_all(&tmp);
    }
}
