//! What differs between the systems sqwrt runs on: where programs are, which
//! shell runs a command, and how a command is stopped with what it started.
//!
//! On Windows commands go to Git Bash when it is installed, so the model's
//! bash works as it does elsewhere; without it they go to PowerShell, and
//! the model is told so. `bash` on the PATH is not taken blindly there:
//! `System32\bash.exe` is WSL's launcher, a different machine.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// Names a shell for commands; `SQWRT_SHELL` overrides the choice.
pub const SHELL_ENV: &str = "SQWRT_SHELL";

/// Python 3 as tests start it: `python3` is a Microsoft Store stub on Windows.
#[doc(hidden)]
pub const PYTHON: &str = if cfg!(windows) { "python" } else { "python3" };

/// What runs the commands of `bash`, hooks and `!command`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Shell {
    /// bash, or another POSIX shell: `-c SCRIPT`.
    Posix(PathBuf),
    /// Windows PowerShell or pwsh: `-NoProfile -NonInteractive -Command SCRIPT`.
    PowerShell(PathBuf),
}

impl Shell {
    /// The shell of this machine, found once.
    pub fn get() -> &'static Shell {
        static SHELL: OnceLock<Shell> = OnceLock::new();
        SHELL.get_or_init(|| Self::find(std::env::var_os(SHELL_ENV).as_deref()))
    }

    fn find(chosen: Option<&OsStr>) -> Shell {
        if let Some(chosen) = chosen.filter(|c| !c.is_empty()) {
            let path = find_program(chosen).unwrap_or_else(|| PathBuf::from(chosen));
            return Self::of(path);
        }
        if cfg!(windows) {
            if let Some(bash) = git_bash() {
                return Shell::Posix(bash);
            }
            let ps = find_program("pwsh").or_else(|| find_program("powershell")).unwrap_or_else(|| "powershell".into());
            return Shell::PowerShell(ps);
        }
        Shell::Posix(find_program("bash").unwrap_or_else(|| "sh".into()))
    }

    fn of(path: PathBuf) -> Shell {
        let stem = path.file_stem().map(|s| s.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
        if matches!(stem.as_str(), "pwsh" | "powershell") { Shell::PowerShell(path) } else { Shell::Posix(path) }
    }

    pub fn program(&self) -> &Path {
        match self {
            Shell::Posix(p) | Shell::PowerShell(p) => p,
        }
    }

    pub fn is_posix(&self) -> bool {
        matches!(self, Shell::Posix(_))
    }

    /// The arguments that run `script`.
    pub fn args<'a>(&self, script: &'a str) -> Vec<&'a str> {
        match self {
            Shell::Posix(_) => vec!["-c", script],
            Shell::PowerShell(_) => vec!["-NoProfile", "-NonInteractive", "-Command", script],
        }
    }

    /// A command that runs `script`.
    pub fn command(&self, script: &str) -> tokio::process::Command {
        let mut cmd = tokio::process::Command::new(self.program());
        cmd.args(self.args(script));
        cmd
    }

    /// The same, for code that does not run on tokio.
    pub fn std_command(&self, script: &str) -> std::process::Command {
        let mut cmd = std::process::Command::new(self.program());
        cmd.args(self.args(script));
        cmd
    }
}

/// Git for Windows' bash: beside the `git` on the PATH, else where its
/// installer puts it. A `bash` on the PATH counts only when it is not WSL's.
fn git_bash() -> Option<PathBuf> {
    // git.exe is in <root>\cmd, <root>\bin or <root>\mingw64\bin.
    let from_git = find_program("git").and_then(|git| {
        git.ancestors().skip(1).take(3).map(|root| root.join("bin").join("bash.exe")).find(|b| b.is_file())
    });
    let installed = || {
        ["ProgramFiles", "ProgramW6432", "ProgramFiles(x86)", "LOCALAPPDATA"]
            .iter()
            .filter_map(std::env::var_os)
            .flat_map(|base| {
                let base = PathBuf::from(base);
                [base.join("Git").join("bin").join("bash.exe"), base.join("Programs").join("Git").join("bin").join("bash.exe")]
            })
            .find(|b| b.is_file())
    };
    let on_path = || {
        find_program("bash").filter(|b| {
            let s = b.to_string_lossy().to_ascii_lowercase();
            !s.contains("\\system32\\") && !s.contains("\\windowsapps\\")
        })
    };
    from_git.or_else(installed).or_else(on_path)
}

/// Where `program` is on the PATH. On Windows a name without an extension
/// is tried with each of `PATHEXT`, so `npx` finds `npx.cmd`; elsewhere
/// only executable files count. A path with a directory is taken as it is.
pub fn find_program(program: impl AsRef<OsStr>) -> Option<PathBuf> {
    let program = Path::new(program.as_ref());
    if program.components().count() > 1 {
        return runnable(program).then(|| program.to_path_buf());
    }
    let paths = std::env::var_os("PATH")?;
    std::env::split_paths(&paths).find_map(|dir| candidates(&dir.join(program)).into_iter().find(|p| runnable(p)))
}

fn candidates(path: &Path) -> Vec<PathBuf> {
    if !cfg!(windows) || path.extension().is_some() {
        return vec![path.to_path_buf()];
    }
    let exts = std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".into());
    exts.split(';').filter(|e| !e.is_empty()).map(|e| path.with_extension(e.trim_start_matches('.'))).collect()
}

fn runnable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    path.is_file()
}

/// `program` as a command can start it: on Windows the file `PATHEXT`
/// finds (`npx.cmd`), which `Command` would not look for by itself.
pub fn resolve(program: impl AsRef<OsStr>) -> std::ffi::OsString {
    let program = program.as_ref();
    if cfg!(windows) { find_program(program).map_or_else(|| program.to_owned(), PathBuf::into_os_string) } else { program.to_owned() }
}

/// `path` as the model and the user are shown it: on Windows with forward
/// slashes, which every Windows program and Git Bash take too, and without
/// the `\\?\` that `canonicalize` puts in front. Elsewhere as it is.
pub fn shown(path: &Path) -> String {
    let text = path.display().to_string();
    if cfg!(windows) { plain(&text).replace('\\', "/") } else { text }
}

/// `path` without the `\\?\` of a Windows verbatim path, which git and most
/// programs do not understand. A UNC share keeps its `\\server`.
pub fn simplified(path: PathBuf) -> PathBuf {
    let text = path.to_string_lossy();
    match plain(&text) {
        p if p.len() != text.len() => PathBuf::from(p.into_owned()),
        _ => path,
    }
}

fn plain(text: &str) -> std::borrow::Cow<'_, str> {
    if let Some(unc) = text.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{unc}").into()
    } else {
        text.strip_prefix(r"\\?\").unwrap_or(text).into()
    }
}

/// The user's home folder: `HOME`, else on Windows `USERPROFILE`.
pub fn home() -> Option<PathBuf> {
    let var = |v| std::env::var_os(v).filter(|h| !h.is_empty()).map(PathBuf::from);
    var("HOME").or_else(|| if cfg!(windows) { var("USERPROFILE") } else { None })
}

/// Stop the process `pid` and everything it started. On Unix `pid` leads a
/// process group of its own; on Windows the tree is followed by `taskkill`.
pub fn kill_tree(pid: u32) {
    #[cfg(unix)]
    // 0 and 1 would address our own group and every process there is.
    if let Some(pgid) = i32::try_from(pid).ok().filter(|p| *p > 1) {
        // SAFETY: kill(2) takes plain integers and touches no memory of ours.
        unsafe {
            libc::kill(-pgid, libc::SIGKILL);
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let _ = std::process::Command::new("taskkill")
            .args(["/T", "/F", "/PID", &pid.to_string()])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .status();
    }
    #[cfg(not(any(unix, windows)))]
    let _ = pid;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_chosen_shell_is_told_by_its_name() {
        assert!(matches!(Shell::of("C:/x/pwsh.exe".into()), Shell::PowerShell(_)));
        assert!(matches!(Shell::of("powershell".into()), Shell::PowerShell(_)));
        assert!(matches!(Shell::of("/usr/bin/zsh".into()), Shell::Posix(_)));
        assert_eq!(Shell::Posix("sh".into()).args("ls"), ["-c", "ls"]);
    }

    #[test]
    fn the_shell_runs_a_command() {
        let shell = Shell::get();
        let script = if shell.is_posix() { "echo hi" } else { "Write-Output hi" };
        let out = shell.std_command(script).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "hi");
    }

    #[test]
    fn verbatim_paths_lose_their_prefix() {
        assert_eq!(plain(r"\\?\C:\Users\me"), r"C:\Users\me");
        assert_eq!(plain(r"\\?\UNC\server\share"), r"\\server\share");
        assert_eq!(plain("/home/me"), "/home/me");
        if cfg!(windows) {
            assert_eq!(shown(Path::new(r"\\?\C:\work\src\main.rs")), "C:/work/src/main.rs");
        } else {
            assert_eq!(shown(Path::new("src/main.rs")), "src/main.rs");
        }
    }

    #[test]
    fn programs_are_found_on_the_path() {
        assert!(find_program("git").is_some());
        assert!(find_program("surely-no-such-program-here").is_none());
    }
}
