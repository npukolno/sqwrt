//! Substrate: shell commands run confined by Landlock. sqwrt re-runs itself
//! as `sqwrt __sandbox --write DIR… [--keep PATH…] [--no-net] -- cmd…`,
//! which restricts itself before any thread starts and then becomes the
//! command. Reading stays free; writing is limited to the project (and its
//! git folder, wherever that is), temp folders and what the user's tools
//! keep under the home folder, short of the places a write there would run
//! something later (`--keep`); outgoing TCP can be cut off on kernels that
//! support it (Landlock ABI 4).
//!
//! MCP servers started as commands run the same way and are also kept from
//! reading where credentials live (`--hide PATH…`): other people's code
//! has no business there. They keep the network, which most need.
//!
//! Settings, in `$SQWRT_HOME/settings.json` only, so a repository cannot
//! loosen its own sandbox:
//!
//! ```json
//! { "sandbox": { "enabled": true, "network": true, "writable": ["~/notes"],
//!                "mcp": { "enabled": true, "hidden": ["~/keys"], "unconfined": ["browser"] } } }
//! ```

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use sqwrt_mcp::Confine;
use sqwrt_tools::Sandbox;

/// The hidden subcommand.
pub const ARG: &str = "__sandbox";

/// Under the home folder, where logins, keys and tokens are kept: what an
/// MCP server may not read.
const SECRETS: &[&str] = &[
    ".ssh",
    ".gnupg",
    ".password-store",
    ".local/share/keyrings",
    ".netrc",
    ".git-credentials",
    ".config/git/credentials",
    ".config/gh",
    ".config/hub",
    ".config/op",
    ".aws",
    ".azure",
    ".config/gcloud",
    ".kube",
    ".docker/config.json",
    ".pypirc",
    // Other agents' logins.
    ".claude/.credentials.json",
    ".codex/auth.json",
    ".gemini",
    ".local/share/opencode/auth.json",
    // Browsers: cookies and saved passwords.
    ".mozilla",
    ".config/google-chrome",
    ".config/chromium",
    ".config/BraveSoftware",
    ".config/microsoft-edge",
    ".config/vivaldi",
    // What was typed, tokens and all.
    ".bash_history",
    ".zsh_history",
    ".local/share/fish/fish_history",
];

#[derive(Deserialize)]
#[serde(default)]
struct Settings {
    enabled: bool,
    network: bool,
    writable: Vec<String>,
    mcp: Servers,
}

impl Default for Settings {
    fn default() -> Self {
        Self { enabled: true, network: true, writable: Vec::new(), mcp: Servers::default() }
    }
}

#[derive(Deserialize)]
#[serde(default)]
struct Servers {
    enabled: bool,
    /// More to keep from them, besides [`SECRETS`] and sqwrt's own folder.
    hidden: Vec<String>,
    /// Servers, by name, that run as they always did.
    unconfined: Vec<String>,
}

impl Default for Servers {
    fn default() -> Self {
        Self { enabled: true, hidden: Vec::new(), unconfined: Vec::new() }
    }
}

#[derive(Deserialize, Default)]
struct File {
    #[serde(default)]
    sandbox: Settings,
    #[serde(default)]
    lsp: Lsp,
}

#[derive(Deserialize)]
#[serde(default)]
struct Lsp {
    enabled: bool,
}

impl Default for Lsp {
    fn default() -> Self {
        Self { enabled: true }
    }
}

/// Whether language servers check what the agent writes:
/// `{"lsp": {"enabled": false}}` in settings.json turns them off.
pub fn lsp(home: &Path) -> bool {
    std::fs::read_to_string(home.join("settings.json"))
        .ok()
        .and_then(|t| serde_json::from_str::<File>(&t).ok())
        .is_none_or(|f| f.lsp.enabled)
}

/// Why there is no sandbox, when there is none.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Off {
    Disabled,
    Unsupported(String),
}

fn settings(home: &Path) -> Settings {
    std::fs::read_to_string(home.join("settings.json"))
        .ok()
        .and_then(|t| serde_json::from_str::<File>(&t).ok())
        .unwrap_or_default()
        .sandbox
}

/// `~/x` under the user's home folder.
fn tilde(path: &str) -> PathBuf {
    match (path.strip_prefix("~/"), sqwrt_tools::platform::home()) {
        (Some(rest), Some(home)) => home.join(rest),
        _ => PathBuf::from(path),
    }
}

/// How MCP servers are confined, given the sandbox `bash` runs in: there
/// is none for them without one for it.
pub fn servers(home: &Path, sandbox: &Sandbox) -> Option<Confine> {
    let Servers { enabled, hidden, unconfined } = settings(home).mcp;
    if !enabled {
        return None;
    }
    let secrets = SECRETS.iter().map(|s| tilde(&format!("~/{s}")));
    let hide = secrets.chain([home.to_owned()]).chain(hidden.iter().map(|h| tilde(h)));
    // Most servers need the network to start or to be of any use.
    let mut prefix: Vec<OsString> = sandbox.prefix.iter().filter(|a| *a != "--no-net").cloned().collect();
    // One that is not there yet is still named: nothing lets it be read
    // once the folder around it is opened entry by entry.
    for h in hide {
        prefix.push("--hide".into());
        prefix.push(h.into());
    }
    let sandbox = Sandbox { prefix, network: true, ..sandbox.clone() };
    Some(Confine { sandbox: std::sync::Arc::new(sandbox), except: unconfined })
}

/// The sandbox for commands run from `cwd`, after checking that this
/// kernel can enforce it.
pub fn setup(home: &Path, cwd: &Path) -> Result<Sandbox, Off> {
    let settings = settings(home);
    if !settings.enabled {
        return Err(Off::Disabled);
    }
    if cfg!(not(target_os = "linux")) {
        return Err(Off::Unsupported(format!("there is no sandbox on {} yet", std::env::consts::OS)));
    }
    let program = std::env::current_exe().map_err(|e| Off::Unsupported(e.to_string()))?;
    let root = cwd.ancestors().find(|d| d.join(".git").exists()).unwrap_or(cwd);
    let mut writable = writable(root, &settings.writable);
    // A linked worktree or a submodule keeps its git folder elsewhere:
    // without it `git commit` cannot take its lock.
    if let Some(git) = git_dir(root).filter(|g| !g.starts_with(root) && !writable.contains(g)) {
        writable.push(git);
    }
    let mut prefix: Vec<OsString> = vec![ARG.into()];
    for d in &writable {
        prefix.push("--write".into());
        prefix.push(d.into());
    }
    for k in kept(home) {
        prefix.push("--keep".into());
        prefix.push(k.into());
    }
    if !settings.network {
        prefix.push("--no-net".into());
    }
    let sandbox = Sandbox { program, prefix, writable, network: settings.network };
    probe(&sandbox)?;
    Ok(sandbox)
}

/// What the user's tools keep under the home folder, and which programs
/// use each: a folder is made when one of them is installed, so that a
/// first run (the first `npm install`) can write there. One that names no
/// program counts when it is there.
const TOOL_DIRS: &[(&str, &[&str])] = &[
    (".cache", &[]),
    (".config", &[]),
    (".local/share", &[]),
    (".local/state", &[]),
    (".local/lib", &[]),
    (".cargo", &["cargo"]),
    (".rustup", &["rustup"]),
    (".npm", &["npm"]),
    (".config/configstore", &["npm"]),
    (".bun", &["bun"]),
    (".yarn", &["yarn"]),
    (".pnpm-store", &["pnpm"]),
    (".local/share/pnpm", &["pnpm"]),
    (".deno", &["deno"]),
    (".local/share/uv", &["uv"]),
    (".local/share/pipx", &["pipx"]),
    (".local/share/pypoetry", &["poetry"]),
    (".local/share/virtualenvs", &["pipenv"]),
    (".local/share/mise", &["mise"]),
    (".local/share/fnm", &["fnm"]),
    (".nvm", &[]),
    (".volta", &["volta"]),
    (".pyenv", &["pyenv"]),
    (".rbenv", &["rbenv"]),
    (".gem", &["gem"]),
    (".bundle", &["bundle"]),
    (".config/composer", &["composer"]),
    ("go", &["go"]),
    (".gradle", &["gradle", "java"]),
    (".m2", &["mvn"]),
    (".sbt", &["sbt"]),
    (".ivy2", &["sbt"]),
    (".nuget", &["dotnet"]),
    (".dotnet", &["dotnet"]),
    (".cabal", &["cabal"]),
    (".stack", &["stack"]),
    (".ghcup", &["ghcup"]),
    (".julia", &["julia"]),
    (".mix", &["mix"]),
    (".hex", &["mix"]),
    (".terraform.d", &["terraform"]),
    (".docker", &["docker"]),
    (".android", &[]),
    (".ssh/known_hosts", &[]),
];

/// Under the folders opened for tools, what stays as it is: where a write
/// would run something later (autostart, user services, the environment,
/// git's and fish's config), where logins are kept, and sqwrt's own folder,
/// whose settings could loosen this very sandbox.
const KEPT: &[&str] = &[
    ".config/autostart",
    ".config/systemd",
    ".config/environment.d",
    ".config/git",
    ".config/fish",
    ".config/gh",
    ".config/hub",
    ".config/op",
    ".config/gcloud",
    ".local/share/systemd",
    ".local/share/applications",
    ".local/share/keyrings",
    ".local/share/fish",
    ".local/share/opencode/auth.json",
    ".docker/config.json",
];

/// The paths [`KEPT`] names, and sqwrt's folder, `home`.
fn kept(home: &Path) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = KEPT.iter().map(|k| tilde(&format!("~/{k}"))).collect();
    out.push(home.canonicalize().unwrap_or_else(|_| home.to_owned()));
    out
}

/// The git folder of the repository at `root`, also when `.git` there is
/// only a file that points elsewhere.
fn git_dir(root: &Path) -> Option<PathBuf> {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["rev-parse", "--git-common-dir"])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()
        .filter(|o| o.status.success())?;
    let dir = root.join(String::from_utf8_lossy(&out.stdout).trim());
    dir.canonicalize().ok()
}

/// Folders commands may write to: the project, temp folders, `/dev` for
/// `/dev/null` and terminals, the user's runtime folder, what the user's
/// tools keep at home ([`TOOL_DIRS`]), and the user's own.
fn writable(root: &Path, extra: &[String]) -> Vec<PathBuf> {
    let home = sqwrt_tools::platform::home();
    let mut dirs = vec![root.to_owned(), PathBuf::from("/tmp"), PathBuf::from("/var/tmp"), PathBuf::from("/dev")];
    for var in ["TMPDIR", "XDG_RUNTIME_DIR"] {
        dirs.extend(std::env::var_os(var).map(PathBuf::from));
    }
    if let Some(h) = &home {
        for (d, programs) in TOOL_DIRS {
            let dir = h.join(d);
            if !dir.exists() && programs.iter().any(|p| sqwrt_tools::platform::find_program(p).is_some()) {
                let _ = std::fs::create_dir_all(&dir);
            }
            dirs.push(dir);
        }
    }
    dirs.extend(extra.iter().map(|e| tilde(e)));
    let mut out: Vec<PathBuf> = Vec::new();
    // A file (known_hosts) can be opened for writing as well as a folder.
    for d in dirs.into_iter().filter(|d| d.exists()) {
        let d = d.canonicalize().unwrap_or(d);
        if !out.contains(&d) {
            out.push(d);
        }
    }
    out
}

/// Run `true` in the sandbox: it only exits 0 when the restriction took.
fn probe(sandbox: &Sandbox) -> Result<(), Off> {
    let mut args = sandbox.prefix.clone();
    args.insert(1, "--require".into());
    let out = std::process::Command::new(&sandbox.program)
        .args(&args)
        .args(["--", "true"])
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| Off::Unsupported(e.to_string()))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(Off::Unsupported(String::from_utf8_lossy(&out.stderr).trim().to_owned()))
    }
}

/// `sqwrt __sandbox …`: confine this process, then turn into the command.
/// Called before anything else in `main`, while it is single-threaded.
pub fn enter(args: Vec<OsString>) -> ! {
    let mut write = Vec::new();
    let mut hide = Vec::new();
    let mut keep = Vec::new();
    let mut network = true;
    let mut require = false;
    let mut it = args.into_iter();
    let mut argv = Vec::new();
    while let Some(a) = it.next() {
        match a.to_str() {
            Some("--write") => write.extend(it.next().map(PathBuf::from)),
            Some("--hide") => hide.extend(it.next().map(PathBuf::from)),
            Some("--keep") => keep.extend(it.next().map(PathBuf::from)),
            Some("--no-net") => network = false,
            Some("--require") => require = true,
            Some("--") => {
                argv.extend(it.by_ref());
                break;
            }
            _ => fail(&format!("unexpected argument {a:?}")),
        }
    }
    let Some(program) = argv.first().cloned() else { fail("no command") };
    match restrict(&write, &hide, &keep, network) {
        Ok(true) => {}
        // Best effort: an old kernel runs the command unconfined, unless
        // the caller is checking whether confinement works.
        Ok(false) if !require => {}
        Ok(false) => fail("Landlock is not available on this kernel"),
        Err(e) => fail(&e),
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let err = std::process::Command::new(program).args(&argv[1..]).exec();
        fail(&format!("could not run {:?}: {err}", argv[0]))
    }
    #[cfg(not(unix))]
    match std::process::Command::new(program).args(&argv[1..]).status() {
        Ok(status) => std::process::exit(status.code().unwrap_or(1)),
        Err(err) => fail(&format!("could not run {:?}: {err}", argv[0])),
    }
}

fn fail(msg: &str) -> ! {
    eprintln!("sqwrt sandbox: {msg}");
    std::process::exit(126)
}

/// `dir` without what is hidden, into `out`. Landlock only allows, so a
/// folder is left out by allowing everything around it, entry by entry.
/// The folders opened up this way can be passed through, but not listed
/// or added to.
#[cfg(target_os = "linux")]
fn around(dir: &Path, hide: &[PathBuf], out: &mut Vec<PathBuf>) {
    if hide.iter().any(|h| dir.starts_with(h)) {
        return;
    }
    if !hide.iter().any(|h| h.starts_with(dir)) {
        out.push(dir.to_owned());
        return;
    }
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        // A link is not followed: allowing it would allow what it points
        // at, which is allowed where it really is or not at all.
        if entry.file_type().is_ok_and(|t| !t.is_symlink()) {
            around(&entry.path(), hide, out);
        }
    }
}

/// The path the kernel will see, links resolved as far as the path
/// exists: the rest is kept, so that what appears there later is hidden too.
#[cfg(target_os = "linux")]
fn real(path: &Path) -> Option<PathBuf> {
    let mut missing = Vec::new();
    let mut at = path;
    loop {
        if let Ok(found) = at.canonicalize() {
            return Some(missing.iter().rev().fold(found, |p, name| p.join(name)));
        }
        missing.push(at.file_name()?);
        at = at.parent()?;
    }
}

/// Whether the restriction is in force. What is kept can be read, not
/// written, also when it lies in a folder that is written.
#[cfg(target_os = "linux")]
fn restrict(write: &[PathBuf], hide: &[PathBuf], keep: &[PathBuf], network: bool) -> Result<bool, String> {
    use landlock::{
        ABI, Access, AccessFs, AccessNet, Ruleset, RulesetAttr, RulesetCreatedAttr, RulesetStatus, path_beneath_rules,
    };
    let abi = ABI::V5;
    let hide: Vec<PathBuf> = hide.iter().filter_map(|h| real(h)).collect();
    let untouched: Vec<PathBuf> = hide.iter().cloned().chain(keep.iter().filter_map(|k| real(k))).collect();
    let (mut read, mut written) = (Vec::new(), Vec::new());
    around(Path::new("/"), &hide, &mut read);
    write.iter().filter_map(|w| w.canonicalize().ok()).for_each(|w| around(&w, &untouched, &mut written));
    let mut ruleset = Ruleset::default().handle_access(AccessFs::from_all(abi)).map_err(|e| e.to_string())?;
    // Only connecting out is cut: a test may still start a server, but
    // Landlock cannot tell localhost apart, so talking to it fails too.
    if !network {
        ruleset = ruleset.handle_access(AccessNet::ConnectTcp).map_err(|e| e.to_string())?;
    }
    let status = ruleset
        .create()
        .and_then(|r| r.add_rules(path_beneath_rules(read, AccessFs::from_read(abi))))
        .and_then(|r| r.add_rules(path_beneath_rules(written, AccessFs::from_all(abi))))
        .and_then(|r| r.restrict_self())
        .map_err(|e| e.to_string())?;
    Ok(status.ruleset != RulesetStatus::NotEnforced)
}

#[cfg(not(target_os = "linux"))]
fn restrict(_write: &[PathBuf], _hide: &[PathBuf], _keep: &[PathBuf], _network: bool) -> Result<bool, String> {
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_linked_worktree_brings_the_git_folder_it_writes_to() {
        let base = std::env::temp_dir().join(format!("sqwrt-sandbox-git-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (repo, linked) = (base.join("repo"), base.join("linked"));
        std::fs::create_dir_all(&repo).unwrap();
        let git = |dir: &Path, args: &[&str]| assert!(std::process::Command::new("git").arg("-C").arg(dir).args(args).output().unwrap().status.success());
        git(&repo, &["init", "-q"]);
        git(&repo, &["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "--allow-empty", "-m", "a"]);
        git(&repo, &["worktree", "add", "-q", linked.to_str().unwrap()]);
        let common = repo.join(".git").canonicalize().unwrap();
        assert_eq!(git_dir(&linked), Some(common.clone()), "the linked worktree commits into the first one's folder");
        assert_eq!(git_dir(&repo), Some(common));
        assert_eq!(git_dir(&base), None, "not a repository");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn what_could_run_later_and_sqwrts_own_folder_are_kept() {
        let home = std::env::temp_dir();
        let kept = kept(&home);
        assert!(kept.contains(&home.canonicalize().unwrap()), "settings that loosen the sandbox");
        for k in [".config/autostart", ".config/systemd", ".config/git", ".local/share/systemd", ".docker/config.json"] {
            assert!(kept.iter().any(|p| p.ends_with(k)), "{k}");
        }
        // Every kept place lies in a folder opened for tools, or it would need no keeping.
        assert!(KEPT.iter().all(|k| TOOL_DIRS.iter().any(|(d, _)| k.starts_with(d))));
    }

    #[test]
    fn writable_dirs_exist_and_are_unique() {
        let root = std::env::temp_dir();
        let dirs = writable(&root, &["/tmp".into(), "/definitely/not/here".into()]);
        assert!(dirs.iter().all(|d| d.is_dir()));
        let mut sorted = dirs.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(sorted.len(), dirs.len());
        assert!(!dirs.iter().any(|d| d.ends_with("here")));
    }

    #[cfg(unix)]
    #[test]
    fn servers_are_kept_from_secrets_and_keep_the_network() {
        let home = std::env::temp_dir().join(format!("sqwrt-sandbox-servers-{}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap();
        let bash = Sandbox {
            program: "sqwrt".into(),
            prefix: vec![ARG.into(), "--write".into(), "/tmp".into(), "--no-net".into()],
            writable: vec!["/tmp".into()],
            network: false,
        };
        let Confine { sandbox, except } = servers(&home, &bash).expect("on unless turned off");
        let args: Vec<&str> = sandbox.prefix.iter().filter_map(|a| a.to_str()).collect();
        assert_eq!(args[..3], [ARG, "--write", "/tmp"], "writes go where bash's do");
        assert!(sandbox.network && !args.contains(&"--no-net"));
        let hidden: Vec<&str> = args[3..].chunks(2).map(|pair| (assert_eq!(pair[0], "--hide"), pair[1]).1).collect();
        let user = std::env::var("HOME").unwrap();
        assert!(hidden.contains(&format!("{user}/.ssh").as_str()) && hidden.contains(&home.to_str().unwrap()), "{hidden:?}");
        assert!(except.is_empty());

        let settings = r#"{ "sandbox": { "mcp": { "hidden": ["~/keys", "/srv/vault"], "unconfined": ["browser"] } } }"#;
        std::fs::write(home.join("settings.json"), settings).unwrap();
        let Confine { sandbox, except } = servers(&home, &bash).unwrap();
        let args: Vec<&str> = sandbox.prefix.iter().filter_map(|a| a.to_str()).collect();
        assert!(args.contains(&format!("{user}/keys").as_str()) && args.contains(&"/srv/vault") && except == ["browser"]);

        std::fs::write(home.join("settings.json"), r#"{ "sandbox": { "mcp": { "enabled": false } } }"#).unwrap();
        assert!(servers(&home, &bash).is_none());
        let _ = std::fs::remove_dir_all(&home);
    }
}
