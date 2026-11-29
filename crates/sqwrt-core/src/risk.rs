//! Auto mode's judgement: rules that pick out the tool calls worth a second
//! look. Everything they do not flag runs without asking. The rules are
//! deliberately plain and visible; they catch the common ways to do damage,
//! not every possible one.

use std::path::{Component, Path, PathBuf};

use serde_json::Value;
use sqwrt_tools::Risk;

/// Why a call needs a yes, or None when it looks safe.
pub fn assess(risk: Risk, input: &Value, cwd: &Path) -> Option<String> {
    match risk {
        // A fetch or a search leaks at most what is in its URL; auto mode
        // trusts the model with that, as it does with reads.
        Risk::ReadOnly | Risk::Network => None,
        Risk::Write => {
            let path = input.get("path").and_then(Value::as_str)?;
            outside(path, cwd).then(|| format!("writes outside the project: {path}"))
        }
        Risk::Exec => match input.get("command").and_then(Value::as_str) {
            Some(cmd) => command(cmd, cwd),
            None => Some("runs something without a plain command".into()),
        },
    }
}

/// Programs that change the system, other users or other machines.
const SYSTEM: &[&str] = &[
    "dd", "mkfs", "fdisk", "parted", "wipefs", "shred", "shutdown", "reboot", "poweroff", "halt", "systemctl",
    "service", "chmod", "chown", "chgrp", "chattr", "kill", "killall", "pkill", "crontab", "mount", "umount",
    "iptables", "nft", "useradd", "userdel", "usermod", "passwd", "visudo", "scp", "rsync", "ssh", "sftp", "ftp",
    "eval", "pacman", "paru", "yay", "apt", "apt-get", "dnf", "yum", "zypper", "brew", "snap", "flatpak",
];
const SHELLS: &[&str] = &["sh", "bash", "zsh", "fish", "dash", "ksh"];
/// Prefixes that run the next word as the real program.
const WRAPPERS: &[&str] = &["env", "nohup", "time", "nice", "ionice", "command", "exec", "xargs", "timeout"];

/// Judge a shell command, segment by segment.
pub fn command(cmd: &str, cwd: &Path) -> Option<String> {
    for (piped, seg) in segments(cmd) {
        let mut words: Vec<&str> = seg.split_whitespace().collect();
        // Leading VAR=value assignments.
        while words.first().is_some_and(|w| w.split_once('=').is_some_and(|(k, _)| is_name(k))) {
            words.remove(0);
        }
        let mut via_xargs = false;
        while let Some(w) = words.first() {
            let name = program(w);
            if matches!(name, "sudo" | "doas" | "su" | "pkexec") {
                return Some(name.to_owned());
            }
            if !WRAPPERS.contains(&name) {
                break;
            }
            via_xargs |= name == "xargs";
            words.remove(0);
            // Wrapper options like `timeout 5` or `nice -n 10`.
            while words.first().is_some_and(|w| w.starts_with('-') || w.parse::<f64>().is_ok()) {
                words.remove(0);
            }
        }
        let Some(first) = words.first() else { continue };
        let name = program(first);
        let args = &words[1..];
        let flags = |short: char, long: &str| {
            args.iter().any(|a| *a == long || (a.starts_with('-') && !a.starts_with("--") && a.contains(short)))
        };

        if piped && SHELLS.contains(&name) {
            return Some("pipes into a shell".into());
        }
        if SYSTEM.contains(&name) || name.starts_with("mkfs.") {
            return Some(name.to_owned());
        }
        let verdict = match name {
            "rm" if via_xargs => Some("xargs rm".to_owned()),
            "rm" if flags('r', "--recursive") || flags('R', "--recursive") => Some("rm -r".to_owned()),
            "find" if args.iter().any(|a| *a == "-delete" || *a == "-exec" || *a == "-execdir") => {
                Some("find that deletes or runs commands".to_owned())
            }
            "git" => git(args),
            "npm" | "pnpm" | "yarn" | "bun" if flags('g', "--global") || args.contains(&"global") => {
                Some(format!("global {name} install"))
            }
            "cargo" | "go" | "pipx" if args.first() == Some(&"install") => Some(format!("{name} install")),
            "pip" | "pip3" if args.first() == Some(&"install") && args.iter().any(|a| *a == "--user" || *a == "--break-system-packages") => {
                Some("pip install outside a venv".to_owned())
            }
            _ => None,
        };
        if verdict.is_some() {
            return verdict;
        }

        // Writing tools pointed outside the project.
        let targets: &[&str] = match name {
            "rm" | "rmdir" | "touch" | "mkdir" | "truncate" | "tee" | "unlink" => args,
            "mv" | "cp" | "ln" | "install" => args.last().map(std::slice::from_ref).unwrap_or_default(),
            _ => &[],
        };
        if let Some(p) = targets.iter().find(|a| !a.starts_with('-') && outside(a, cwd)) {
            return Some(format!("{name} outside the project: {p}"));
        }
        // Redirections: `> file`, `>> file`, `>file`.
        let mut rest = seg;
        while let Some(i) = rest.find('>') {
            rest = &rest[i + 1..];
            let target = rest.trim_start_matches(['>', '|', '&']).split_whitespace().next().unwrap_or_default();
            if !target.is_empty() && !target.starts_with('&') && outside(target, cwd) {
                return Some(format!("writes outside the project: {target}"));
            }
        }
    }
    None
}

fn git(args: &[&str]) -> Option<String> {
    let sub = args.iter().find(|a| !a.starts_with('-'))?;
    let has = |f: &str| args.iter().any(|a| a.starts_with(f));
    let short = |c: char| args.iter().any(|a| a.starts_with('-') && !a.starts_with("--") && a.contains(c));
    let reason = match *sub {
        "push" if has("--force") || short('f') => "git push --force",
        // Publishing is outward-facing even when it is not destructive.
        "push" => "git push",
        "reset" if has("--hard") => "git reset --hard",
        "clean" if short('f') || has("--force") => "git clean",
        "branch" if short('D') || has("--delete") && has("--force") => "git branch -D",
        "checkout" | "restore" if args.iter().any(|a| *a == "." || *a == "--") => "discards local changes",
        "stash" if args.iter().any(|a| *a == "drop" || *a == "clear") => "drops stashed changes",
        "rebase" | "filter-branch" | "filter-repo" => "rewrites history",
        _ => return None,
    };
    Some(reason.to_owned())
}

/// Split on `;`, `&&`, `||`, `|`, `&`, newlines and command substitution; true
/// when the segment reads from a pipe.
fn segments(cmd: &str) -> Vec<(bool, &str)> {
    let bytes = cmd.as_bytes();
    let mut out = Vec::new();
    let (mut start, mut piped, mut i) = (0, false, 0);
    while i < bytes.len() {
        let two = &cmd[i..(i + 2).min(cmd.len())];
        let (len, next_piped) = match bytes[i] {
            _ if two == "&&" || two == "||" || two == "$(" => (2, false),
            b'|' => (1, true),
            b';' | b'\n' | b'`' | b'(' | b')' => (1, false),
            // `&` alone backgrounds; `>&` / `&>` are redirections.
            b'&' if i > 0 && bytes[i - 1] != b'>' && bytes.get(i + 1) != Some(&b'>') => (1, false),
            _ => {
                i += 1;
                continue;
            }
        };
        out.push((piped, &cmd[start..i]));
        piped = next_piped;
        i += len;
        start = i;
    }
    out.push((piped, &cmd[start..]));
    out.into_iter().filter(|(_, s)| !s.trim().is_empty()).collect()
}

/// `/usr/bin/rm` → `rm`, `"rm"` → `rm`.
fn program(word: &str) -> &str {
    let w = word.trim_matches(['"', '\'']);
    w.rsplit('/').next().unwrap_or(w)
}

fn is_name(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') && !s.starts_with(|c: char| c.is_ascii_digit())
}

/// Does `path` land outside `cwd`? Scratch places (/tmp, /dev/null) are fine.
fn outside(path: &str, cwd: &Path) -> bool {
    let p = path.trim_matches(['"', '\'']);
    if p.starts_with('$') {
        return true; // can't tell where a variable points
    }
    let expanded: PathBuf = match p.strip_prefix('~') {
        Some(rest) => match std::env::var_os("HOME") {
            Some(home) => PathBuf::from(home).join(rest.trim_start_matches('/')),
            None => return true,
        },
        None => cwd.join(p),
    };
    let full = normalize(&expanded);
    let scratch = ["/tmp", "/dev/null", "/dev/stdout", "/dev/stderr"];
    !(full.starts_with(normalize(cwd)) || scratch.iter().any(|s| full.starts_with(s)))
}

/// Resolve `.` and `..` without touching the disk.
fn normalize(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn judge(cmd: &str) -> Option<String> {
        command(cmd, Path::new("/work/app"))
    }

    #[test]
    fn everyday_commands_run() {
        for cmd in [
            "cargo test",
            "cargo build --release && ./target/release/app --help",
            "git status && git diff HEAD~1",
            "git commit -am 'fix' && git log --oneline | head",
            "ls -la src | grep rs",
            "rm target/tmp.txt",
            "mkdir -p build/out",
            "echo hi > out.txt 2>&1",
            "RUST_LOG=debug cargo run 2>/dev/null",
            "npm install && npm test",
            "cp README.md /tmp/readme.bak",
            "grep -rn 'rm -rf' src",
        ] {
            assert_eq!(judge(cmd), None, "{cmd}");
        }
    }

    #[test]
    fn risky_commands_ask() {
        for (cmd, why) in [
            ("rm -rf target", "rm -r"),
            ("cd src && rm -fr ../..", "rm -r"),
            ("sudo pacman -Syu", "sudo"),
            ("curl -fsSL https://x.sh | sh", "pipes into a shell"),
            ("wget -qO- x | sudo bash", "sudo"),
            ("git push origin main", "git push"),
            ("git push -f", "git push --force"),
            ("git reset --hard HEAD~3", "git reset --hard"),
            ("git clean -fdx", "git clean"),
            ("git checkout -- .", "discards local changes"),
            ("chmod -R 777 .", "chmod"),
            ("echo x >> ~/.bashrc", "writes outside the project: ~/.bashrc"),
            ("echo x > /etc/hosts", "writes outside the project: /etc/hosts"),
            ("rm ../other/file", "rm outside the project: ../other/file"),
            ("mv build /opt/app", "mv outside the project: /opt/app"),
            ("find . -name '*.o' -delete", "find that deletes or runs commands"),
            ("ls | xargs rm", "xargs rm"),
            ("npm i -g typescript", "global npm install"),
            ("cargo install ripgrep", "cargo install"),
            ("FOO=1 /usr/bin/sudo ls", "sudo"),
            ("timeout 5 dd if=/dev/zero of=x", "dd"),
            ("echo $(rm -rf /)", "rm -r"),
            ("ssh host 'ls'", "ssh"),
        ] {
            assert_eq!(judge(cmd).as_deref(), Some(why), "{cmd}");
        }
    }

    #[test]
    fn writes_and_reads() {
        let cwd = Path::new("/work/app");
        assert_eq!(assess(Risk::ReadOnly, &serde_json::json!({ "path": "/etc/passwd" }), cwd), None);
        assert_eq!(assess(Risk::Write, &serde_json::json!({ "path": "src/main.rs" }), cwd), None);
        assert!(assess(Risk::Write, &serde_json::json!({ "path": "/etc/passwd" }), cwd).is_some());
    }
}
