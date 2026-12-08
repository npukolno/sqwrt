//! The permission rules the user saved, as the sessions of one project
//! hold them: read from the settings once, shared by every session and
//! subagent, and read again when a frontend changes them, so a rule saved
//! from one approval applies to every running session's next call.
//!
//! Only the user's settings hold rules: a repository cannot allow its own
//! commands.

use std::path::{Path, PathBuf};
use sqwrt_core::{List, SharedRules};

use crate::settings;

#[derive(Clone)]
pub struct Saved {
    home: PathBuf,
    root: PathBuf,
    rules: SharedRules,
}

impl Saved {
    /// The rules for the project `cwd` is in. A broken file was refused at
    /// the start; one broken since keeps what it said before.
    pub fn load(home: &Path, cwd: &Path) -> Self {
        let saved = Self { home: home.to_owned(), root: crate::trust::project_root(cwd).to_owned(), rules: SharedRules::default() };
        let _ = saved.reload();
        saved
    }

    /// The rules the sessions' policies hold.
    pub fn shared(&self) -> SharedRules {
        self.rules.clone()
    }

    /// The project's root, under which its own rules are kept.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Read the settings again, after something changed them; the rules
    /// stay as they were when they cannot be read.
    pub fn reload(&self) -> Result<(), String> {
        let settings = settings::load(&self.home).map_err(|e| e.to_string())?;
        let rules = settings::rules(&settings, &self.root)?;
        *self.rules.write().unwrap_or_else(|e| e.into_inner()) = rules;
        Ok(())
    }

    /// Keep `rules` in the project's allow list, as "always" on an approval
    /// does, and apply them at once.
    pub fn allow(&self, rules: &[String]) -> anyhow::Result<()> {
        if rules.is_empty() {
            return Ok(());
        }
        settings::add_rules(&self.home, Some(&self.root), List::Allow, rules)?;
        self.reload().map_err(anyhow::Error::msg)
    }

    /// Rules for tests, kept nowhere.
    #[cfg(test)]
    pub fn none() -> Self {
        let nowhere = std::env::temp_dir().join("sqwrt-no-settings");
        Self { home: nowhere.clone(), root: nowhere, rules: SharedRules::default() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rules_saved_from_one_handle_reach_every_session_of_the_project() {
        let dir = std::env::temp_dir().join(format!("sqwrt-permissions-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (home, app) = (dir.join("home"), dir.join("app"));
        std::fs::create_dir_all(app.join(".git")).unwrap();
        std::fs::create_dir_all(app.join("src")).unwrap();
        let saved = Saved::load(&home, &app.join("src"));
        assert_eq!(saved.root(), app, "kept for the repository, not the folder");
        let held = saved.shared();
        saved.allow(&["bash(npm test *)".into()]).unwrap();
        assert_eq!(held.read().unwrap().allow[0].text(), "bash(npm test *)");
        assert!(Saved::load(&home, &dir.join("elsewhere")).shared().read().unwrap().is_empty(), "the project's own");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
