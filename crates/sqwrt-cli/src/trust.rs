//! What the user agreed to run from a repository. A project's hooks and MCP
//! servers are code that came with the clone, and its subagents are
//! instructions that pick their own tools and model, so they stay off until
//! the user says yes, and changing them asks again: `$SQWRT_HOME/trust.json` keeps,
//! per project root, a fingerprint of what was trusted.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// What a project can ask to run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Hooks,
    Mcp,
    Agents,
}

#[derive(Default, Serialize, Deserialize)]
struct File {
    /// Project root → fingerprint of the hooks that were trusted.
    #[serde(default)]
    hooks: BTreeMap<String, String>,
    /// Project root → fingerprint of the `.mcp.json` that was trusted.
    #[serde(default)]
    mcp: BTreeMap<String, String>,
    /// Project root → fingerprint of the subagent files that were trusted.
    #[serde(default)]
    agents: BTreeMap<String, String>,
}

impl File {
    fn of(&mut self, kind: Kind) -> &mut BTreeMap<String, String> {
        match kind {
            Kind::Hooks => &mut self.hooks,
            Kind::Mcp => &mut self.mcp,
            Kind::Agents => &mut self.agents,
        }
    }
}

/// The trust given to one project.
pub struct Trust {
    path: PathBuf,
    root: String,
}

impl Trust {
    pub fn new(home: &Path, root: &Path) -> Self {
        Self { path: home.join("trust.json"), root: root.display().to_string() }
    }

    /// Did the user trust exactly this `content` for the project?
    pub fn holds(&self, kind: Kind, content: &str) -> bool {
        self.read().of(kind).get(&self.root).is_some_and(|print| *print == fingerprint(content))
    }

    /// Remember that the user trusts `content`, for as long as it stays the same.
    pub fn grant(&self, kind: Kind, content: &str) -> anyhow::Result<()> {
        let mut file = self.read();
        file.of(kind).insert(self.root.clone(), fingerprint(content));
        if let Some(home) = self.path.parent() {
            std::fs::create_dir_all(home)?;
        }
        std::fs::write(&self.path, serde_json::to_string_pretty(&file)?)?;
        Ok(())
    }

    fn read(&self) -> File {
        std::fs::read_to_string(&self.path).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
    }
}

/// The repository `cwd` is in, or `cwd` itself outside of one.
pub fn project_root(cwd: &Path) -> &Path {
    cwd.ancestors().find(|d| d.join(".git").exists()).unwrap_or(cwd)
}

/// SHA-256: whoever writes the repository must not be able to change what
/// was trusted and keep its fingerprint.
fn fingerprint(s: &str) -> String {
    format!("{:x}", Sha256::digest(s.as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trust_is_per_project_per_kind_and_ends_with_a_change() {
        let dir = std::env::temp_dir().join(format!("sqwrt-trust-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let trust = Trust::new(&dir.join("home"), Path::new("/work/app"));
        assert!(!trust.holds(Kind::Mcp, "servers"), "nothing is trusted to begin with");

        trust.grant(Kind::Mcp, "servers").unwrap();
        trust.grant(Kind::Hooks, "hooks").unwrap();
        assert!(trust.holds(Kind::Mcp, "servers") && trust.holds(Kind::Hooks, "hooks"), "one does not erase the other");
        assert!(!trust.holds(Kind::Mcp, "servers, changed") && !trust.holds(Kind::Hooks, "servers"));
        assert!(!trust.holds(Kind::Agents, "hooks"), "agents are trusted apart");
        assert!(!Trust::new(&dir.join("home"), Path::new("/work/other")).holds(Kind::Mcp, "servers"));

        // A file from before MCP servers needed trust still reads.
        std::fs::write(dir.join("home/trust.json"), r#"{ "hooks": { "/work/app": "0123456789abcdef" } }"#).unwrap();
        assert!(!trust.holds(Kind::Hooks, "hooks"), "an old fingerprint asks again");
        trust.grant(Kind::Mcp, "servers").unwrap();
        assert!(trust.holds(Kind::Mcp, "servers"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_root_is_the_repository() {
        let dir = std::env::temp_dir().join(format!("sqwrt-trust-root-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("repo/.git")).unwrap();
        std::fs::create_dir_all(dir.join("repo/src/deep")).unwrap();
        assert_eq!(project_root(&dir.join("repo/src/deep")), dir.join("repo"));
        assert_eq!(project_root(Path::new("/")), Path::new("/"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
