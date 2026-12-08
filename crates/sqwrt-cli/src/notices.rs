//! What line mode warns about before its first prompt and `sqwrt doctor`
//! checks: hooks and MCP files that do not read, and what a project brings
//! (hooks, `.mcp.json` servers, subagents) that waits for the user's trust.

use std::path::Path;

use crate::i18n::{t, tr};

#[derive(Debug, Default, Clone)]
pub struct Notices {
    pub hook_errors: Vec<String>,
    /// The project has hooks that are off until trusted.
    pub hooks_held: bool,
    pub mcp_errors: Vec<String>,
    /// The project has servers that are off until trusted.
    pub servers_held: bool,
    /// The project has subagents that are off until trusted.
    pub agents_held: bool,
}

/// One thing to tell: which part it is about, and what.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notice {
    /// `hooks`, `mcp` or `agents`.
    pub part: &'static str,
    /// In the user's language.
    pub text: String,
    /// A file that does not read, rather than something waiting for trust.
    pub broken: bool,
}

impl Notices {
    /// What the files say from `cwd`, read without starting anything.
    pub fn read(home: &Path, cwd: &Path) -> Self {
        let hooks = crate::hooks::HookRunner::load(home, cwd);
        let mcp = sqwrt_mcp::config::load(home, cwd, crate::agent::others().as_deref());
        let trust = crate::trust::Trust::new(home, crate::trust::project_root(cwd));
        Self {
            hook_errors: hooks.errors(),
            hooks_held: hooks.untrusted(),
            servers_held: mcp.waiting(|file| trust.holds(crate::trust::Kind::Mcp, file)) > 0,
            mcp_errors: mcp.errors,
            agents_held: crate::agents::Agents::load(home, cwd).untrusted(),
        }
    }

    /// Every notice, hooks first, then servers, then subagents.
    pub fn list(&self) -> Vec<Notice> {
        fn broken(part: &'static str, errors: &[String]) -> Vec<Notice> {
            errors.iter().map(|e| Notice { part, text: tr(e).into_owned(), broken: true }).collect()
        }
        let held = |part, on: bool, text: &str| on.then(|| Notice { part, text: text.to_owned(), broken: false });
        let mut out = broken("hooks", &self.hook_errors);
        out.extend(held("hooks", self.hooks_held, t!("this project's hooks are off until you trust them — review them with /hooks in the TUI")));
        out.extend(broken("mcp", &self.mcp_errors));
        out.extend(held("mcp", self.servers_held, t!("this project's servers are off until you trust them — review them with /mcp in the TUI")));
        out.extend(held("agents", self.agents_held, t!("this project's subagents are off until you trust them — review them with /agents in the TUI")));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_project_s_servers_wait_and_a_broken_file_is_told() {
        let base = std::env::temp_dir().join(format!("sqwrt-notices-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (home, repo) = (base.join("home"), base.join("repo"));
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(repo.join(".mcp.json"), r#"{ "mcpServers": { "x": { "command": "x" } } }"#).unwrap();
        std::fs::write(home.join("mcp.json"), "{ nope").unwrap();
        let notices = Notices::read(&home, &repo);
        assert!(notices.servers_held && !notices.hooks_held && !notices.agents_held, "{notices:?}");
        let list = notices.list();
        let parts: Vec<(&str, bool)> = list.iter().map(|n| (n.part, n.broken)).collect();
        assert_eq!(parts, [("mcp", true), ("mcp", false)], "{list:?}");
        assert!(list[1].text.contains("/mcp"));

        crate::trust::Trust::new(&home, &repo).grant(crate::trust::Kind::Mcp, &std::fs::read_to_string(repo.join(".mcp.json")).unwrap()).unwrap();
        assert!(!Notices::read(&home, &repo).servers_held, "trusted, nothing waits");
        let _ = std::fs::remove_dir_all(&base);
    }
}
