//! Permission rules: calls the user always allows, always wants to be
//! asked about, or never lets run, one string per rule as Claude Code
//! writes them.
//!
//! - `bash`, `mcp__github__*`: every call of a tool (`*` is any run of
//!   characters in a name).
//! - `bash(npm test *)`: a glob over one simple command, `*` any run of
//!   characters; a trailing ` *` may match nothing, so this also matches
//!   plain `npm test`. Claude Code's `Bash(npm test:*)` is the same rule.
//! - `edit(src/**)`, `write_file(docs/*.md)`, `read_file(.env)`: a glob over
//!   the path, relative to the project's root, or absolute, or from `~/`.
//! - `web_fetch(domain:docs.rs)`: the host or a subdomain of it;
//!   `web_fetch(https://docs.rs/*)`: a glob over the URL.
//!
//! Claude Code's names for the tools (`Bash`, `Edit`, `Write`, `WebFetch`…)
//! are taken for sqwrt's, in any case.
//!
//! A command is matched one simple command at a time: an allow rule must
//! cover every command of `a && b | c`, and cannot cover a line that runs
//! something to fill in its words (`$(…)`) or writes outside the project;
//! a deny or an ask rule needs only one of them, past wrappers such as
//! `env` and `sudo` and into the script of `sh -c`.

use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use globset::{GlobBuilder, GlobMatcher};
use serde_json::Value;

use crate::risk;

/// Which of the three a rule is in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum List {
    Allow,
    Ask,
    Deny,
}

impl List {
    pub const ALL: [List; 3] = [List::Allow, List::Ask, List::Deny];

    /// Its key in the settings: `allow`, `ask`, `deny`.
    pub fn name(self) -> &'static str {
        match self {
            List::Allow => "allow",
            List::Ask => "ask",
            List::Deny => "deny",
        }
    }

    pub fn parse(name: &str) -> Option<List> {
        List::ALL.into_iter().find(|l| l.name() == name)
    }
}

/// sqwrt's tools and what Claude Code calls them.
const CLAUDE: &[(&str, &str)] = &[
    ("bash", "Bash"),
    ("edit", "Edit"),
    ("write_file", "Write"),
    ("read_file", "Read"),
    ("grep", "Grep"),
    ("glob", "Glob"),
    ("task", "Task"),
    ("web_fetch", "WebFetch"),
    ("web_search", "WebSearch"),
    ("todo_write", "TodoWrite"),
    ("bash_output", "BashOutput"),
    ("kill_shell", "KillShell"),
];

/// What Claude Code calls a tool of sqwrt's, for hooks written for it.
pub fn claude_name(tool: &str) -> Option<&'static str> {
    CLAUDE.iter().find(|(ours, _)| *ours == tool).map(|(_, theirs)| *theirs)
}

/// The tool of sqwrt's a Claude Code name stands for, in any case:
/// `Write` and `write` are `write_file`.
pub fn from_claude(name: &str) -> Option<&'static str> {
    CLAUDE.iter().find(|(_, theirs)| theirs.eq_ignore_ascii_case(name)).map(|(ours, _)| *ours)
}

/// Tools whose rules can name the files they touch.
const FILE_TOOLS: &[&str] = &["edit", "write_file", "read_file"];

/// One rule, as written and as read.
#[derive(Debug, Clone)]
pub struct Rule {
    text: String,
    /// The tool's name, sqwrt's, perhaps with `*` in it.
    tool: String,
    pattern: Pattern,
}

/// What a rule picks out of its tool's calls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Matches<'a> {
    /// Every call.
    Every,
    /// Commands like this glob, its spaces squashed: `npm test *`.
    Command(&'a str),
    /// Files whose path matches this glob.
    Path(&'a str),
    /// Fetches from this host and its subdomains.
    Domain(&'a str),
    /// Fetches of addresses like this glob.
    Url(&'a str),
}

#[derive(Debug, Clone)]
enum Pattern {
    /// Every call of the tool.
    Any,
    /// A glob over one simple command, its spaces squashed.
    Command(String),
    /// A glob over a file's path: from the project's root, or absolute.
    Path { glob: GlobMatcher, absolute: bool },
    /// A host and its subdomains, lowercase.
    Domain(String),
    /// A glob over the whole URL.
    Url(String),
}

impl std::fmt::Display for Rule {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.text)
    }
}

impl Rule {
    /// Read a rule, or say what is wrong with it, naming it.
    pub fn parse(text: &str) -> Result<Rule, String> {
        let bad = |why: &str| Err(format!("`{text}`: {why}"));
        let t = text.trim();
        let (name, arg) = match t.find('(') {
            None => (t, None),
            Some(open) => match t.strip_suffix(')') {
                Some(inner) if inner.len() > open => (&t[..open], Some(inner[open + 1..].trim())),
                _ => return bad("the pattern must end with `)`"),
            },
        };
        if name.is_empty() {
            return bad("it names no tool");
        }
        if !name.chars().all(|c| c.is_ascii_alphanumeric() || "_-.*".contains(c)) {
            return bad("a tool's name is letters, digits, `_`, `-`, `.` and `*`");
        }
        let tool = from_claude(name).unwrap_or(name).to_owned();
        let pattern = match arg {
            None => Pattern::Any,
            Some("") => return bad("the brackets are empty; leave them out to match every call"),
            Some(_) if tool.contains('*') => return bad("a pattern in brackets needs one tool, not a `*` in its name"),
            Some(p) if tool == "bash" => {
                let p = p.strip_suffix(":*").map_or_else(|| p.to_owned(), |head| format!("{head} *"));
                Pattern::Command(squash(&p))
            }
            Some(p) if FILE_TOOLS.contains(&tool.as_str()) => match path_glob(p) {
                Ok(pattern) => pattern,
                Err(why) => return bad(&why),
            },
            Some(p) if tool == "web_fetch" => match p.strip_prefix("domain:") {
                Some(host) => {
                    let host = host.trim().trim_start_matches("*.").trim_start_matches('.').to_ascii_lowercase();
                    if host.is_empty() || host.contains(['/', ' ']) {
                        return bad("`domain:` takes a host, such as `domain:docs.rs`");
                    }
                    Pattern::Domain(host)
                }
                None if p.contains("://") => Pattern::Url(p.to_owned()),
                None => return bad("web_fetch takes `domain:host` or a URL, such as `https://docs.rs/*`"),
            },
            Some(_) => return bad("only bash, edit, write_file, read_file and web_fetch take a pattern in brackets"),
        };
        Ok(Rule { text: t.to_owned(), tool, pattern })
    }

    /// The rule as it was written.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// The tool it is about, by sqwrt's name; may hold a `*`.
    pub fn tool(&self) -> &str {
        &self.tool
    }

    /// What it picks out of the tool's calls, for saying it in words.
    pub fn matches(&self) -> Matches<'_> {
        match &self.pattern {
            Pattern::Any => Matches::Every,
            Pattern::Command(p) => Matches::Command(p),
            Pattern::Path { glob, .. } => Matches::Path(glob.glob().glob()),
            Pattern::Domain(d) => Matches::Domain(d),
            Pattern::Url(u) => Matches::Url(u),
        }
    }

    fn names(&self, tool: &str) -> bool {
        wild(&self.tool, tool, false)
    }

    /// Whether the rule picks out the call: for a command, any of its
    /// simple commands. How deny and ask rules match.
    fn hits(&self, call: &Call) -> bool {
        if !self.names(call.tool) {
            return false;
        }
        match &self.pattern {
            Pattern::Any => true,
            Pattern::Command(p) => match &call.shell {
                Some(Shell::Posix { line, read }) => {
                    command(p, line, false)
                        || read.as_ref().is_some_and(|(cmds, _)| cmds.iter().any(|c| c.forms.iter().any(|f| command(p, f, false))))
                }
                Some(Shell::PowerShell(line)) => {
                    // Cut at anything that could start another command,
                    // `$(…)` and blocks included: a deny rule may as well
                    // see too many pieces as too few.
                    let cuts = [';', '|', '&', '\n', '(', ')', '{', '}'];
                    command(p, line, true) || line.split(cuts).any(|piece| command(p, piece, true))
                }
                None => false,
            },
            Pattern::Path { .. } => call.file().is_some_and(|f| self.covers_file(&f)),
            Pattern::Domain(d) => call.host().is_some_and(|h| h == *d || h.ends_with(&format!(".{d}"))),
            Pattern::Url(p) => call.url().is_some_and(|u| wild(p, u, false)),
        }
    }

    fn covers_file(&self, file: &File) -> bool {
        match &self.pattern {
            Pattern::Path { glob, absolute: true } => glob.is_match(&file.absolute),
            Pattern::Path { glob, absolute: false } => file.relative.as_ref().is_some_and(|r| glob.is_match(r)),
            _ => false,
        }
    }

    /// Whether the rule allows one simple command, written out.
    fn allows_command(&self, text: &str, powershell: bool) -> bool {
        matches!(&self.pattern, Pattern::Command(p) if command(p, text, powershell))
    }
}

/// `npm test *` against `npm test --watch`; a trailing ` *` may match nothing.
fn command(pattern: &str, text: &str, powershell: bool) -> bool {
    let text = squash(text);
    wild(pattern, &text, powershell) || pattern.strip_suffix(" *").is_some_and(|head| wild(head, &text, powershell))
}

/// Runs of whitespace as one space: a command's words joined.
fn squash(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// A glob where only `*` is special, any run of characters.
fn wild(pattern: &str, text: &str, fold: bool) -> bool {
    let (pattern, text) = if fold { (pattern.to_lowercase(), text.to_lowercase()) } else { (pattern.to_owned(), text.to_owned()) };
    let mut pieces = pattern.split('*');
    let first = pieces.next().unwrap_or_default();
    let Some(mut rest) = text.strip_prefix(first) else { return false };
    let pieces: Vec<&str> = pieces.collect();
    let Some((last, middle)) = pieces.split_last() else { return rest.is_empty() };
    for piece in middle {
        match rest.find(piece) {
            Some(i) => rest = &rest[i + piece.len()..],
            None => return false,
        }
    }
    rest.ends_with(last)
}

/// A file pattern read: `./` and `//` as Claude Code writes them, `~/`
/// from the home folder, backslashes on Windows as slashes.
fn path_glob(p: &str) -> Result<Pattern, String> {
    let mut p = if cfg!(windows) { p.replace('\\', "/") } else { p.to_owned() };
    if let Some(rest) = p.strip_prefix("./") {
        p = rest.to_owned();
    }
    if p.starts_with("//") {
        p.remove(0);
    }
    if p == "~" || p.starts_with("~/") {
        let home = sqwrt_tools::platform::home().ok_or("there is no home folder for `~`")?;
        p = format!("{}{}", sqwrt_tools::platform::shown(&home).trim_end_matches('/'), &p[1..]);
    }
    let absolute = p.starts_with('/') || p.as_bytes().get(1) == Some(&b':') && p.as_bytes()[0].is_ascii_alphabetic();
    let glob = GlobBuilder::new(&p).literal_separator(true).case_insensitive(cfg!(windows)).build().map_err(|e| e.kind().to_string())?;
    Ok(Pattern::Path { glob: glob.compile_matcher(), absolute })
}

/// The allow, ask and deny rules of one place: the settings, or a session.
#[derive(Debug, Clone, Default)]
pub struct Rules {
    pub allow: Vec<Rule>,
    pub ask: Vec<Rule>,
    pub deny: Vec<Rule>,
}

/// The saved rules, shared by every session of the process: a change made
/// while they run applies to their next call.
pub type SharedRules = Arc<RwLock<Rules>>;

impl Rules {
    /// Read the three lists; the first bad rule is the error, named.
    pub fn parse(allow: &[String], ask: &[String], deny: &[String]) -> Result<Rules, String> {
        let read = |list: &[String]| list.iter().map(|r| Rule::parse(r)).collect::<Result<Vec<_>, _>>();
        Ok(Rules { allow: read(allow)?, ask: read(ask)?, deny: read(deny)? })
    }

    pub fn list(&self, list: List) -> &[Rule] {
        match list {
            List::Allow => &self.allow,
            List::Ask => &self.ask,
            List::Deny => &self.deny,
        }
    }

    /// Add a rule to a list, unless one written the same is there.
    pub fn add(&mut self, list: List, rule: Rule) {
        let rules = match list {
            List::Allow => &mut self.allow,
            List::Ask => &mut self.ask,
            List::Deny => &mut self.deny,
        };
        if !rules.iter().any(|r| r.text == rule.text) {
            rules.push(rule);
        }
    }

    pub fn is_empty(&self) -> bool {
        self.allow.is_empty() && self.ask.is_empty() && self.deny.is_empty()
    }
}

/// The first of `rules` that picks out the call: how a deny or an ask
/// rule matches.
pub fn first<'r>(rules: &[&'r Rule], call: &Call) -> Option<&'r Rule> {
    rules.iter().find(|r| r.hits(call)).copied()
}

/// Whether `rules` together allow the call: for a command, every simple
/// command of it is allowed by one of them.
pub fn allows(rules: &[&Rule], call: &Call) -> bool {
    let rules: Vec<&Rule> = rules.iter().filter(|r| r.names(call.tool)).copied().collect();
    if rules.iter().any(|r| matches!(r.pattern, Pattern::Any)) {
        return true;
    }
    match &call.shell {
        Some(Shell::Posix { read: Some((cmds, false)), .. }) => {
            cmds.iter().any(|c| !c.inert)
                && cmds.iter().all(|c| {
                    let text = c.words.join(" ");
                    c.contained && (c.inert || rules.iter().any(|r| r.allows_command(&text, false)))
                })
        }
        Some(Shell::Posix { .. }) => false,
        Some(Shell::PowerShell(line)) => single(line) && rules.iter().any(|r| r.allows_command(line, true)),
        None => rules.iter().any(|r| r.hits(call)),
    }
}

/// A PowerShell line an allow rule can be held against whole: one command,
/// nothing run to fill it in, no redirection.
fn single(line: &str) -> bool {
    !line.trim().is_empty() && !line.contains([';', '|', '&', '`', '\n', '>']) && !line.contains("$(")
}

/// What a command line is, as the rules read it.
enum Shell {
    Posix {
        line: String,
        /// Its simple commands and whether it substitutes; None when it does not parse.
        read: Option<(Vec<risk::Command>, bool)>,
    },
    PowerShell(String),
}

/// A file a call names: from the project's root when inside it, and absolute.
struct File {
    relative: Option<String>,
    absolute: String,
}

/// A tool call, read once for every rule it is held against.
pub struct Call<'a> {
    tool: &'a str,
    input: &'a Value,
    cwd: &'a Path,
    shell: Option<Shell>,
}

impl<'a> Call<'a> {
    /// The call `tool` with `input` makes, run from `cwd`, its command read
    /// in the language of this machine's shell.
    pub fn new(tool: &'a str, input: &'a Value, cwd: &'a Path) -> Self {
        Self::in_shell(tool, input, cwd, sqwrt_tools::platform::Shell::get().is_posix())
    }

    fn in_shell(tool: &'a str, input: &'a Value, cwd: &'a Path, posix: bool) -> Self {
        let line = input.get("command").and_then(Value::as_str).filter(|_| tool == "bash");
        let shell = line.map(|line| match posix {
            true => Shell::Posix { line: line.to_owned(), read: risk::commands(line, cwd) },
            false => Shell::PowerShell(line.trim().to_owned()),
        });
        Self { tool, input, cwd, shell }
    }

    fn url(&self) -> Option<&str> {
        self.input.get("url").and_then(Value::as_str)
    }

    fn host(&self) -> Option<String> {
        let rest = self.url()?.split_once("://")?.1;
        let authority = rest.split(['/', '?', '#']).next()?;
        let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
        let host = match host.strip_prefix('[') {
            Some(v6) => v6.split(']').next()?,
            None => host.split(':').next()?,
        };
        Some(host.trim_end_matches('.').to_ascii_lowercase()).filter(|h| !h.is_empty())
    }

    fn file(&self) -> Option<File> {
        let path = self.input.get("path").and_then(Value::as_str)?;
        let full = match path.strip_prefix('~') {
            Some(rest) if rest.is_empty() || rest.starts_with(['/', '\\']) => {
                sqwrt_tools::platform::home()?.join(rest.trim_start_matches(['/', '\\']))
            }
            _ => self.cwd.join(path),
        };
        let full = risk::normalize(&full);
        let relative = full.strip_prefix(root(self.cwd)).ok().map(slashes).filter(|r| !r.is_empty());
        Some(File { relative, absolute: sqwrt_tools::platform::shown(&full) })
    }
}

fn slashes(p: &Path) -> String {
    p.components().map(|c| c.as_os_str().to_string_lossy()).collect::<Vec<_>>().join("/")
}

/// The repository `cwd` is in, or `cwd` outside of one: where the paths
/// of file rules start.
fn root(cwd: &Path) -> PathBuf {
    let cwd = risk::normalize(cwd);
    cwd.ancestors().find(|d| d.join(".git").exists()).map(Path::to_path_buf).unwrap_or(cwd)
}

/// Programs whose first argument says what they do: a rule for them keeps it.
const SUBCOMMANDS: &[&str] = &[
    "git", "npm", "pnpm", "yarn", "bun", "npx", "pnpx", "bunx", "cargo", "rustup", "go", "docker", "podman", "kubectl",
    "helm", "make", "just", "pip", "pip3", "uv", "poetry", "pipenv", "pdm", "conda", "dotnet", "gradle", "gradlew",
    "mvn", "gh", "glab", "terraform", "brew", "apt", "systemctl", "swift", "zig", "mix", "rake", "bundle", "composer",
];

/// Where the next word is what runs: `npm run build`, `uv run pytest`.
const RUNNERS: &[(&str, &str)] = &[
    ("npm", "run"), ("npm", "exec"), ("pnpm", "run"), ("pnpm", "exec"), ("pnpm", "dlx"), ("yarn", "run"), ("yarn", "dlx"),
    ("bun", "run"), ("bun", "x"), ("uv", "run"), ("uv", "tool"), ("poetry", "run"), ("pipenv", "run"), ("pdm", "run"),
    ("docker", "compose"), ("dotnet", "tool"), ("go", "tool"), ("cargo", "run"),
];

/// Programs too powerful for a wildcard: a rule allows the one command.
const EXACT: &[&str] = &[
    "sh", "bash", "zsh", "fish", "dash", "ksh", "pwsh", "powershell", "cmd", "node", "nodejs", "deno", "ruby", "perl",
    "php", "lua", "luajit", "tsx", "ts-node", "awk", "gawk", "eval", "exec", "source", ".", "sudo", "su", "doas",
    "pkexec", "rm", "rmdir", "dd", "shred", "mkfs", "chmod", "chown", "chgrp", "curl", "wget", "ssh", "scp", "sftp",
    "rsync", "nc", "ncat", "socat", "telnet", "ftp", "kill", "killall", "pkill", "find", "xargs", "env", "crontab",
    // PowerShell's.
    "iex", "invoke-expression", "start-process", "remove-item", "del", "erase", "rd", "ri", "invoke-webrequest", "iwr",
    "invoke-restmethod", "irm", "set-executionpolicy",
];

/// The rules "always" would add for the call: what lets it, and calls like
/// it, run from now on. For a command, a rule per simple command not yet
/// allowed by `allowed`: `bash(npm test *)` for `npm test --watch`,
/// `bash(ls *)` for `ls -la`, the exact command for shells, interpreters
/// and programs that can do anything. For a file, its folder from the
/// project's root (`edit(src/**)`); for a fetch, its host. Nothing when no
/// rule could allow it (`$(…)`, a write outside the project) or it is
/// allowed already.
pub fn suggest(call: &Call, allowed: &[&Rule]) -> Vec<String> {
    if allows(allowed, call) {
        return Vec::new();
    }
    let tool = call.tool;
    let rules: Vec<String> = match &call.shell {
        Some(Shell::Posix { read: Some((cmds, false)), .. }) if cmds.iter().all(|c| c.contained) => cmds
            .iter()
            .filter(|c| !c.inert && !allowed.iter().any(|r| r.names(tool) && r.allows_command(&c.words.join(" "), false)))
            .map(|c| format!("{tool}({})", shape(&c.words)))
            .collect(),
        Some(Shell::Posix { .. }) => Vec::new(),
        Some(Shell::PowerShell(line)) if single(line) => {
            vec![format!("{tool}({})", shape(&line.split_whitespace().map(str::to_owned).collect::<Vec<_>>()))]
        }
        Some(Shell::PowerShell(_)) => Vec::new(),
        // A command the call does not give: no rule is worth all of them.
        None if tool == "bash" => Vec::new(),
        None if FILE_TOOLS.contains(&tool) => call.file().map(|f| file_rule(tool, &f)).into_iter().collect(),
        None if tool == "web_fetch" => call.host().map(|h| format!("{tool}(domain:{h})")).into_iter().collect(),
        None => vec![tool.to_owned()],
    };
    let mut out: Vec<String> = Vec::new();
    for rule in rules {
        if !out.contains(&rule) && Rule::parse(&rule).is_ok() {
            out.push(rule);
        }
    }
    out
}

/// The pattern that allows a simple command like this one.
fn shape(words: &[String]) -> String {
    let exact = squash(&words.join(" "));
    let Some(first) = words.first() else { return exact };
    let name = risk::program(first).to_lowercase();
    let name = name.strip_suffix(".exe").unwrap_or(&name);
    let plain = |w: &&String| w.starts_with(|c: char| c.is_ascii_alphanumeric()) && !w.contains(['/', '\\', '=', '*', ':']);
    if risk::assignment(first) || risk::wrapper(name) || EXACT.contains(&name) {
        return exact;
    }
    if SUBCOMMANDS.contains(&name) {
        let Some(sub) = words.get(1).filter(plain) else { return exact };
        let third = match RUNNERS.contains(&(name, sub.as_str())) {
            true => match words.get(2).filter(plain) {
                Some(w) => format!(" {w}"),
                None => return exact,
            },
            false => String::new(),
        };
        return format!("{first} {sub}{third} *");
    }
    if risk::interpreter(name) {
        return exact;
    }
    format!("{first} *")
}

/// `edit(src/**)` for a file in `src/` of the project; a file at its root
/// or outside it, exactly.
fn file_rule(tool: &str, file: &File) -> String {
    match file.relative.as_deref() {
        Some(rel) => match rel.rsplit_once('/') {
            Some((dir, _)) => format!("{tool}({}/**)", escape(dir)),
            None => format!("{tool}({})", escape(rel)),
        },
        None => format!("{tool}({})", escape(&file.absolute)),
    }
}

/// A path as a glob that matches only it.
fn escape(path: &str) -> String {
    path.chars().map(|c| if "*?[{}".contains(c) { format!("[{c}]") } else { c.to_string() }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn rule(text: &str) -> Rule {
        Rule::parse(text).unwrap_or_else(|e| panic!("{e}"))
    }

    fn bash(cmd: &str) -> Value {
        json!({ "command": cmd })
    }

    const CWD: &str = "/work/app";

    /// Whether `rules` allow the call, and the deny rule that hits it, in
    /// POSIX or PowerShell.
    fn judge(rules: &[&str], tool: &str, input: &Value, posix: bool) -> (bool, Option<String>) {
        let rules: Vec<Rule> = rules.iter().map(|r| rule(r)).collect();
        let refs: Vec<&Rule> = rules.iter().collect();
        let call = Call::in_shell(tool, input, Path::new(CWD), posix);
        (allows(&refs, &call), first(&refs, &call).map(|r| r.text.clone()))
    }

    #[test]
    fn rules_parse_and_bad_ones_are_named() {
        for (text, tool) in [
            ("bash", "bash"),
            ("Bash(npm test:*)", "bash"),
            ("Write(docs/*.md)", "write_file"),
            ("write(docs/*.md)", "write_file"),
            ("WebFetch(domain:docs.rs)", "web_fetch"),
            ("web_fetch(https://docs.rs/*)", "web_fetch"),
            ("mcp__github__*", "mcp__github__*"),
            ("Read(./.env)", "read_file"),
            ("edit(~/notes/**)", "edit"),
        ] {
            assert_eq!(rule(text).tool(), tool, "{text}");
        }
        for (text, why) in [
            ("", "it names no tool"),
            ("bash(npm test", "the pattern must end with `)`"),
            ("bash()", "the brackets are empty"),
            ("my tool", "a tool's name is"),
            ("mcp__*(x)", "needs one tool"),
            ("grep(foo)", "only bash, edit"),
            ("web_fetch(docs.rs)", "web_fetch takes `domain:host`"),
            ("web_fetch(domain:)", "`domain:` takes a host"),
            ("edit(src/[a)", "unclosed character class"),
        ] {
            let e = Rule::parse(text).unwrap_err();
            assert!(e.starts_with(&format!("`{text}`: ")) && e.contains(why), "{text}: {e}");
        }
        assert_eq!(rule("Bash(npm test:*)").matches(), Matches::Command("npm test *"));
        assert_eq!(rule("mcp__github__*").matches(), Matches::Every);
        assert_eq!(rule("edit(./src/**)").matches(), Matches::Path("src/**"));
        assert_eq!(rule("WebFetch(domain:*.Docs.rs)").matches(), Matches::Domain("docs.rs"));
        assert_eq!(rule("web_fetch(https://docs.rs/*)").matches(), Matches::Url("https://docs.rs/*"));
        assert!(Rules::parse(&["bash".into()], &[], &["bash(".into()]).unwrap_err().contains("`bash(`"));
    }

    #[test]
    fn commands_are_allowed_one_simple_command_at_a_time() {
        let allow = ["bash(npm test *)", "bash(git status)", "bash(cargo *)", "bash(ls *)", "bash(echo *)"];
        for (cmd, allowed) in [
            ("npm test", true),
            ("npm test --watch", true),
            ("npm testing", false),
            ("npm  test   -- -u", true),
            ("git status", true),
            ("git status -s", false),
            ("cargo build && cargo test", true),
            ("cargo test; rm -rf target", false),
            ("ls -la | grep rs", false),
            ("ls -la | ls", true),
            ("echo $(rm -rf /)", false),
            ("echo `whoami`", false),
            ("ls <(echo x)", false),
            ("cat <<EOF\n$(rm -rf /)\nEOF", false),
            ("echo hi > out.txt", true),
            ("echo hi > /etc/hosts", false),
            ("echo hi 2>/dev/null", true),
            ("cd src && cargo test", true),
            ("cd /etc && ls", false),
            ("for f in a b; do echo $f; done", true),
            ("echo 'never closed", false),
            ("FOO=1 cargo test", false),
            ("timeout 5 cargo test", false),
            ("", false),
        ] {
            assert_eq!(judge(&allow, "bash", &bash(cmd), true).0, allowed, "{cmd}");
        }
        assert!(judge(&["bash"], "bash", &bash("echo $(date)"), true).0, "a whole tool allows everything");
        assert!(judge(&["bash(timeout *)"], "bash", &bash("timeout 5 cargo test"), true).0);
        assert!(!judge(&allow, "edit", &json!({ "path": "x" }), true).0, "rules are per tool");
    }

    #[test]
    fn deny_rules_need_only_one_command_past_wrappers_and_into_shells() {
        let deny = ["bash(rm *)", "bash(git push *)"];
        for (cmd, denied) in [
            ("rm -rf x", Some("bash(rm *)")),
            ("cargo test && git push origin main", Some("bash(git push *)")),
            ("git push", Some("bash(git push *)")),
            ("env FOO=1 rm x", Some("bash(rm *)")),
            ("sudo -n rm x", Some("bash(rm *)")),
            ("timeout 5 /bin/rm x", Some("bash(rm *)")),
            ("FOO=1 rm x", Some("bash(rm *)")),
            ("ls | xargs rm", Some("bash(rm *)")),
            ("bash -c 'cd x && rm y'", Some("bash(rm *)")),
            ("echo $(rm x)", Some("bash(rm *)")),
            ("rm 'never closed", Some("bash(rm *)")),
            ("git status", None),
            ("echo rm", None),
            ("rmdir x", None),
        ] {
            assert_eq!(judge(&deny, "bash", &bash(cmd), true).1.as_deref(), denied, "{cmd}");
        }
    }

    #[test]
    fn powershell_lines_are_matched_whole() {
        for (cmd, allowed, denied) in [
            ("Get-ChildItem -Recurse", true, false),
            ("get-childitem src", true, false),
            ("Get-ChildItem; Remove-Item x", false, true),
            ("Get-ChildItem | Remove-Item", false, true),
            ("Get-ChildItem $(Remove-Item x)", false, true),
            ("Get-ChildItem > C:/x.txt", false, false),
            ("ls", false, false),
        ] {
            let allow = judge(&["bash(Get-ChildItem *)"], "bash", &bash(cmd), false).0;
            let deny = judge(&["bash(Remove-Item *)"], "bash", &bash(cmd), false).1.is_some();
            assert_eq!((allow, deny), (allowed, denied), "{cmd}");
        }
    }

    #[test]
    fn files_and_the_web() {
        let home = sqwrt_tools::platform::home().map(|h| sqwrt_tools::platform::shown(&h)).unwrap_or_default();
        let at = |p: &str| json!({ "path": p });
        for (rules, tool, path, allowed) in [
            (&["edit(src/**)"][..], "edit", "src/a/b.rs", true),
            (&["edit(src/**)"], "edit", "./src/x.rs", true),
            (&["edit(src/**)"], "edit", "docs/x.md", false),
            (&["edit(src/**)"], "edit", "src/../../other/src/x.rs", false),
            (&["Write(docs/*.md)"], "write_file", "docs/a.md", true),
            (&["Write(docs/*.md)"], "write_file", "docs/deep/a.md", false),
            (&["edit(/work/app/src/**)"], "edit", "src/x.rs", true),
            (&["edit(//etc/**)"], "edit", "/etc/hosts", true),
            (&["edit(*.md)"], "edit", "/etc/x.md", false),
            (&["edit(~/notes/**)"], "edit", "~/notes/today.md", !home.is_empty()),
        ] {
            assert_eq!(judge(rules, tool, &at(path), true).0, allowed, "{rules:?} {path}");
        }
        let fetch = |u: &str| json!({ "url": u });
        for (rules, url, allowed) in [
            (&["web_fetch(domain:docs.rs)"][..], "https://docs.rs/serde", true),
            (&["web_fetch(domain:docs.rs)"], "https://api.docs.rs:443/x", true),
            (&["web_fetch(domain:docs.rs)"], "https://user@DOCS.RS/x", true),
            (&["web_fetch(domain:docs.rs)"], "https://notdocs.rs/x", false),
            (&["web_fetch(domain:docs.rs)"], "https://docs.rs.evil.com/x", false),
            (&["web_fetch(https://docs.rs/*)"], "https://docs.rs/serde", true),
            (&["web_fetch(https://docs.rs/*)"], "http://docs.rs/serde", false),
            (&["mcp__github__*"], "", false),
        ] {
            assert_eq!(judge(rules, "web_fetch", &fetch(url), true).0, allowed, "{rules:?} {url}");
        }
        assert!(judge(&["mcp__github__*"], "mcp__github__search", &json!({}), true).0);
        assert!(!judge(&["mcp__github__*"], "mcp__gitlab__search", &json!({}), true).0);
    }

    #[test]
    fn suggestions() {
        let suggest_in = |cmd: &str, allowed: &[&str], posix: bool| {
            let rules: Vec<Rule> = allowed.iter().map(|r| rule(r)).collect();
            let input = bash(cmd);
            let call = Call::in_shell("bash", &input, Path::new(CWD), posix);
            suggest(&call, &rules.iter().collect::<Vec<_>>())
        };
        let s = |cmd: &str| suggest_in(cmd, &[], true);
        for (cmd, wanted) in [
            ("npm test --watch", &["bash(npm test *)"][..]),
            ("ls -la", &["bash(ls *)"]),
            ("ls", &["bash(ls *)"]),
            ("git status && git diff HEAD", &["bash(git status *)", "bash(git diff *)"]),
            ("cargo test; cargo test --release", &["bash(cargo test *)"]),
            ("npm run build -- --prod", &["bash(npm run build *)"]),
            ("uv run pytest -x", &["bash(uv run pytest *)"]),
            ("git -C x status", &["bash(git -C x status)"]),
            ("cargo", &["bash(cargo)"]),
            ("rm -rf target", &["bash(rm -rf target)"]),
            ("python3 -m pytest", &["bash(python3 -m pytest)"]),
            ("bash scripts/build.sh", &["bash(bash scripts/build.sh)"]),
            ("curl -s https://x.dev", &["bash(curl -s https://x.dev)"]),
            ("FOO=1 cargo run", &["bash(FOO=1 cargo run)"]),
            ("./target/release/app --help", &["bash(./target/release/app *)"]),
            ("cd src && make check", &["bash(make check *)"]),
            ("for f in a b; do wc -l $f; done", &["bash(wc *)"]),
            ("echo $(date)", &[]),
            ("echo hi > /etc/motd", &[]),
            ("echo 'never closed", &[]),
        ] {
            assert_eq!(s(cmd), wanted, "{cmd}");
        }
        assert_eq!(suggest_in("cargo build && npm test", &["bash(cargo *)"], true), ["bash(npm test *)"]);
        assert!(suggest_in("cargo build", &["bash(cargo *)"], true).is_empty(), "allowed already");
        assert_eq!(suggest_in("Get-ChildItem -Force", &[], false), ["bash(Get-ChildItem *)"]);
        assert_eq!(suggest_in("Remove-Item x", &[], false), ["bash(Remove-Item x)"]);
        assert!(suggest_in("ls; rm x", &[], false).is_empty());

        // Every suggestion allows the command it was made for.
        for cmd in ["npm test --watch", "git status && git diff", "rm -rf target", "FOO=1 cargo run", "ls *.rs"] {
            let rules: Vec<Rule> = s(cmd).iter().map(|r| rule(r)).collect();
            assert!(judge(&rules.iter().map(|r| r.text()).collect::<Vec<_>>(), "bash", &bash(cmd), true).0, "{cmd}");
        }

        let other = |tool: &str, input: Value| suggest(&Call::in_shell(tool, &input, Path::new(CWD), true), &[]);
        assert_eq!(other("edit", json!({ "path": "src/tui/app.rs" })), ["edit(src/tui/**)"]);
        assert_eq!(other("write_file", json!({ "path": "README.md" })), ["write_file(README.md)"]);
        assert_eq!(other("edit", json!({ "path": "src/[id]/page.tsx" })), ["edit(src/[[]id]/**)"]);
        let outside = other("edit", json!({ "path": "/etc/hosts" }));
        assert!(outside.len() == 1 && outside[0].starts_with("edit(") && outside[0].ends_with("etc/hosts)"), "{outside:?}");
        assert_eq!(other("web_fetch", json!({ "url": "https://Docs.rs:443/serde" })), ["web_fetch(domain:docs.rs)"]);
        assert_eq!(other("mcp__github__search", json!({})), ["mcp__github__search"]);
        for (tool, input) in [("edit", json!({ "path": "src/[id]/page.tsx" })), ("web_fetch", json!({ "url": "https://docs.rs/x" }))] {
            let rules: Vec<Rule> = other(tool, input.clone()).iter().map(|r| rule(r)).collect();
            assert!(allows(&rules.iter().collect::<Vec<_>>(), &Call::in_shell(tool, &input, Path::new(CWD), true)), "{tool}");
        }
    }

    #[test]
    fn claude_names_go_both_ways() {
        assert_eq!(claude_name("write_file"), Some("Write"));
        assert_eq!(from_claude("webfetch"), Some("web_fetch"));
        assert_eq!(from_claude("mcp__x__y"), None);
        assert_eq!(claude_name("remember"), None);
    }
}
