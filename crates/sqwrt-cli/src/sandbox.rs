//! Substrate: shell commands run confined by Landlock. sqwrt re-runs itself
//! as `sqwrt __sandbox --write DIR… [--no-net] -- cmd…`, which restricts
//! itself before any thread starts and then becomes the command. Reading
//! stays free; writing is limited to the project, temp folders and package
//! caches; TCP can be cut off on kernels that support it (Landlock ABI 4).
//!
//! Settings, in `$SQWRT_HOME/settings.json` only, so a repository cannot
//! loosen its own sandbox:
//!
//! ```json
//! { "sandbox": { "enabled": true, "network": true, "writable": ["~/notes"] } }
//! ```

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use sqwrt_tools::Sandbox;

/// The hidden subcommand.
pub const ARG: &str = "__sandbox";

#[derive(Deserialize)]
#[serde(default)]
struct Settings {
    enabled: bool,
    network: bool,
    writable: Vec<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Self { enabled: true, network: true, writable: Vec::new() }
    }
}

#[derive(Deserialize, Default)]
struct File {
    #[serde(default)]
    sandbox: Settings,
}

/// Why there is no sandbox, when there is none.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Off {
    Disabled,
    Unsupported(String),
}

/// The sandbox for commands run from `cwd`, after checking that this
/// kernel can enforce it.
pub fn setup(home: &Path, cwd: &Path) -> Result<Sandbox, Off> {
    let settings: Settings = std::fs::read_to_string(home.join("settings.json"))
        .ok()
        .and_then(|t| serde_json::from_str::<File>(&t).ok())
        .unwrap_or_default()
        .sandbox;
    if !settings.enabled {
        return Err(Off::Disabled);
    }
    let program = std::env::current_exe().map_err(|e| Off::Unsupported(e.to_string()))?;
    let root = cwd.ancestors().find(|d| d.join(".git").exists()).unwrap_or(cwd);
    let writable = writable(root, &settings.writable);
    let mut prefix: Vec<OsString> = vec![ARG.into()];
    for d in &writable {
        prefix.push("--write".into());
        prefix.push(d.into());
    }
    if !settings.network {
        prefix.push("--no-net".into());
    }
    let sandbox = Sandbox { program, prefix, writable, network: settings.network };
    probe(&sandbox)?;
    Ok(sandbox)
}

/// Folders commands may write to: the project, temp folders, `/dev` for
/// `/dev/null` and terminals, the usual package caches, and the user's own.
fn writable(root: &Path, extra: &[String]) -> Vec<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let mut dirs = vec![root.to_owned(), PathBuf::from("/tmp"), PathBuf::from("/var/tmp"), PathBuf::from("/dev")];
    if let Some(t) = std::env::var_os("TMPDIR") {
        dirs.push(t.into());
    }
    if let Some(h) = &home {
        for d in [".cache", ".cargo", ".rustup", ".npm", ".bun", ".yarn", ".pnpm-store", "go", ".gradle", ".m2"] {
            dirs.push(h.join(d));
        }
    }
    for e in extra {
        let p = match (e.strip_prefix("~/"), &home) {
            (Some(rest), Some(h)) => h.join(rest),
            _ => PathBuf::from(e),
        };
        dirs.push(p);
    }
    let mut out: Vec<PathBuf> = Vec::new();
    for d in dirs.into_iter().filter(|d| d.is_dir()) {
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
    let mut network = true;
    let mut require = false;
    let mut it = args.into_iter();
    let mut argv = Vec::new();
    while let Some(a) = it.next() {
        match a.to_str() {
            Some("--write") => write.extend(it.next().map(PathBuf::from)),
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
    match restrict(&write, network) {
        Ok(true) => {}
        // Best effort: an old kernel runs the command unconfined, unless
        // the caller is checking whether confinement works.
        Ok(false) if !require => {}
        Ok(false) => fail("Landlock is not available on this kernel"),
        Err(e) => fail(&e),
    }
    use std::os::unix::process::CommandExt;
    let err = std::process::Command::new(program).args(&argv[1..]).exec();
    fail(&format!("could not run {:?}: {err}", argv[0]))
}

fn fail(msg: &str) -> ! {
    eprintln!("sqwrt sandbox: {msg}");
    std::process::exit(126)
}

/// Whether the restriction is in force.
#[cfg(target_os = "linux")]
fn restrict(write: &[PathBuf], network: bool) -> Result<bool, String> {
    use landlock::{
        ABI, Access, AccessFs, AccessNet, Ruleset, RulesetAttr, RulesetCreatedAttr, RulesetStatus, path_beneath_rules,
    };
    let abi = ABI::V5;
    let mut ruleset = Ruleset::default().handle_access(AccessFs::from_all(abi)).map_err(|e| e.to_string())?;
    if !network {
        ruleset = ruleset.handle_access(AccessNet::from_all(abi)).map_err(|e| e.to_string())?;
    }
    let status = ruleset
        .create()
        .and_then(|r| r.add_rules(path_beneath_rules(["/"], AccessFs::from_read(abi))))
        .and_then(|r| r.add_rules(path_beneath_rules(write, AccessFs::from_all(abi))))
        .and_then(|r| r.restrict_self())
        .map_err(|e| e.to_string())?;
    Ok(status.ruleset != RulesetStatus::NotEnforced)
}

#[cfg(not(target_os = "linux"))]
fn restrict(_write: &[PathBuf], _network: bool) -> Result<bool, String> {
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
