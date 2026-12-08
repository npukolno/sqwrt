//! A git worktree of its own for a subagent that changes files, so several
//! can work at once without stepping on each other or on the user. It is
//! made inside the project, under `.sqwrt/worktrees/`, where the sandbox
//! lets commands write, and starts from the files as they are: the last
//! commit with the uncommitted changes to tracked files on top.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Where the worktrees go, from the repository's top.
const DIR: &str = ".sqwrt/worktrees";

pub struct Worktree {
    /// The repository it belongs to.
    repo: PathBuf,
    /// The worktree's top.
    pub root: PathBuf,
    /// Where in it the work happens: the same place in the tree the
    /// session works in.
    pub cwd: PathBuf,
    /// The commit it started from.
    pub base: String,
    pub branch: String,
}

async fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    let out = tokio::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(std::process::Stdio::null())
        .output()
        .await
        .map_err(|e| format!("git: {e}"))?;
    if !out.status.success() {
        return Err(format!("git {}: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim()));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

/// `find auth bug` → `find-auth-bug`, short enough for a branch.
fn slug(name: &str) -> String {
    let s: String = name.to_lowercase().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    let s = s.split('-').filter(|p| !p.is_empty()).take(5).collect::<Vec<_>>().join("-");
    if s.is_empty() { "task".into() } else { s }
}

impl Worktree {
    /// A new worktree for work named `name`, of the repository `cwd` is in.
    pub async fn create(cwd: &Path, name: &str) -> Result<Self, String> {
        let repo = PathBuf::from(git(cwd, &["rev-parse", "--show-toplevel"]).await.map_err(|_| "this folder is not in a git repository")?);
        let real = |p: &Path| p.canonicalize().ok().map(crate::platform::simplified);
        let inside = real(cwd).and_then(|c| Some(c.strip_prefix(real(&repo)?).ok()?.to_owned())).unwrap_or_default();
        // A commit of the working tree as it is, without touching it; none
        // when nothing tracked has changed.
        let changed = git(&repo, &["stash", "create"]).await?;
        let base = match changed {
            c if !c.is_empty() => c,
            _ => git(&repo, &["rev-parse", "HEAD"]).await.map_err(|_| "the repository has no commit to start a worktree from")?,
        };
        let dir = repo.join(DIR);
        std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        // The worktrees stay out of the project's own status and snapshots.
        let ignore = dir.join(".gitignore");
        if !ignore.exists() {
            std::fs::write(&ignore, "*\n").map_err(|e| format!("{}: {e}", ignore.display()))?;
        }
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.subsec_nanos());
        let name = format!("{}-{:05x}", slug(name), (nanos ^ std::process::id()) & 0xfffff);
        let root = dir.join(&name);
        let branch = format!("sqwrt/{name}");
        git(&repo, &["worktree", "add", "-q", "-b", &branch, &root.to_string_lossy(), &base]).await?;
        Ok(Self { cwd: root.join(inside), repo, root, base, branch })
    }

    /// What was changed in it against where it started, as `git diff --stat`
    /// tells it; the worktree is taken away again when that is nothing.
    pub async fn finish(self) -> Result<Option<String>, String> {
        git(&self.root, &["add", "-A"]).await?;
        let stat = git(&self.root, &["diff", "--cached", "--stat", &self.base]).await?;
        if !stat.is_empty() {
            return Ok(Some(stat));
        }
        git(&self.repo, &["worktree", "remove", "--force", &self.root.to_string_lossy()]).await?;
        git(&self.repo, &["branch", "-D", &self.branch]).await?;
        Ok(None)
    }

    /// The worktree as the session's folder names it.
    pub fn shown(&self, from: &Path) -> String {
        crate::platform::shown(self.root.strip_prefix(from).unwrap_or(&self.root))
    }

    /// The command that brings its changes into the folder it was made from.
    pub fn apply(&self, from: &Path) -> String {
        format!("git -C \"{}\" diff --cached --binary {} | git apply", self.shown(from), &self.base[..12.min(self.base.len())])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sh(dir: &Path, args: &[&str]) {
        let ok = std::process::Command::new("git").arg("-C").arg(dir).args(args).output().unwrap().status.success();
        assert!(ok, "git {args:?}");
    }

    #[tokio::test]
    async fn a_worktree_starts_from_the_files_as_they_are_and_goes_when_unused() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path();
        sh(repo, &["init", "-q"]);
        // The files are compared byte for byte, whatever the user's git does to line ends.
        sh(repo, &["config", "core.autocrlf", "false"]);
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::write(repo.join("src/a.txt"), "one\n").unwrap();
        sh(repo, &["add", "-A"]);
        sh(repo, &["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-qm", "init"]);
        std::fs::write(repo.join("src/a.txt"), "two\n").unwrap();

        let w = Worktree::create(&repo.join("src"), "Fix the A file!").await.unwrap();
        assert!(w.branch.starts_with("sqwrt/fix-the-a-file-"), "{}", w.branch);
        assert_eq!(std::fs::read_to_string(w.cwd.join("a.txt")).unwrap(), "two\n", "uncommitted changes come along");
        assert!(w.cwd.ends_with("src"));
        let status = std::process::Command::new("git").arg("-C").arg(repo).args(["status", "--porcelain"]).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&status.stdout).trim(), "M src/a.txt", "the worktree is not in the project's status");

        std::fs::write(w.cwd.join("b.txt"), "new\n").unwrap();
        let apply = w.apply(repo);
        let root = w.root.clone();
        let stat = w.finish().await.unwrap().unwrap();
        assert!(stat.contains("src/b.txt") && !stat.contains("a.txt"), "{stat}");
        assert!(root.exists(), "kept for its changes");
        let applied = std::process::Command::new("sh").arg("-c").arg(&apply).current_dir(repo).status().unwrap();
        assert!(applied.success() && repo.join("src/b.txt").exists(), "{apply}");

        let unused = Worktree::create(repo, "look").await.unwrap();
        let root = unused.root.clone();
        assert_eq!(unused.finish().await.unwrap(), None);
        assert!(!root.exists(), "nothing changed, nothing kept");
        let plain = tempfile::tempdir().unwrap();
        assert!(Worktree::create(plain.path(), "x").await.is_err(), "no repository, no worktree");
    }
}
