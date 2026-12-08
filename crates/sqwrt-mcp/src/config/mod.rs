//! Server definitions, in the `.mcp.json` shape Claude Code uses:
//!
//! ```json
//! { "mcpServers": {
//!     "files": { "command": "npx", "args": ["-y", "@modelcontextprotocol/server-filesystem", "."] },
//!     "docs":  { "type": "http", "url": "https://example.com/mcp", "headers": { "Authorization": "Bearer ${TOKEN}" } }
//! } }
//! ```
//!
//! `${VAR}` and `${VAR:-default}` expand from the environment: at once in the
//! user's own file, and in a project's only when the user has trusted it.
//!
//! The servers the user gave other tools are read too, from where each of
//! those keeps its own list (see [`others`]): what was set up once works
//! here as well. `"others": false` in sqwrt's file turns that off, and an
//! entry there with `"disabled": true` turns off one of them by name.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::Deserialize;

mod others;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Transport {
    Stdio { command: String, args: Vec<String>, env: BTreeMap<String, String> },
    Http { url: String, headers: BTreeMap<String, String> },
}

impl Transport {
    /// With `${VAR}` and `${VAR:-default}` filled in from the environment.
    pub(crate) fn expanded(&self) -> Self {
        let map = |m: &BTreeMap<String, String>| m.iter().map(|(k, v)| (k.clone(), expand(v))).collect();
        match self {
            Transport::Stdio { command, args, env } => {
                Transport::Stdio { command: expand(command), args: args.iter().map(|a| expand(a)).collect(), env: map(env) }
            }
            Transport::Http { url, headers } => Transport::Http { url: expand(url), headers: map(headers) },
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerConfig {
    pub name: String,
    pub transport: Transport,
    /// The file it came from, to show the user.
    pub origin: PathBuf,
}

#[derive(Deserialize)]
struct File {
    #[serde(default, rename = "mcpServers")]
    servers: BTreeMap<String, Raw>,
    /// Whether other tools' servers are read as well.
    #[serde(default = "yes")]
    others: bool,
}

fn yes() -> bool {
    true
}

#[derive(Deserialize)]
struct Raw {
    #[serde(default, rename = "type")]
    kind: Option<String>,
    command: Option<String>,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
    url: Option<String>,
    #[serde(default)]
    headers: BTreeMap<String, String>,
    #[serde(default)]
    disabled: bool,
}

/// What the config files say.
pub struct Loaded {
    pub servers: Vec<ServerConfig>,
    pub errors: Vec<String>,
    /// The project's `.mcp.json`, when it names servers: its path and text.
    pub project: Option<(PathBuf, String)>,
    /// The names sqwrt's own file turns off: listed, not started.
    pub off: Vec<String>,
}

impl Loaded {
    /// How many of the project's servers wait for trust, as [`crate::Mcp`]
    /// would hold them back: none once `trusted` says yes to the file's
    /// text, and none that sqwrt's own file turns off.
    pub fn waiting(&self, trusted: impl FnOnce(&str) -> bool) -> usize {
        let Some((path, text)) = &self.project else { return 0 };
        if trusted(text) {
            return 0;
        }
        self.servers.iter().filter(|s| s.origin == *path && !self.off.contains(&s.name)).count()
    }
}

/// Servers from `$SQWRT_HOME/mcp.json` and the project's `.mcp.json` (at the
/// repository root), and, when `user` names the user's home folder, those
/// other tools keep there. A project server replaces a user one of the
/// same name, and sqwrt's own replace another tool's. Broken files are
/// reported, not fatal. The user's own servers come with their `${VAR}`s
/// expanded; the project's file is code from the repository and reads
/// nothing from the environment until the user trusts it.
pub fn load(home: &Path, cwd: &Path, user: Option<&Path>) -> Loaded {
    let root = cwd.ancestors().find(|d| d.join(".git").exists()).unwrap_or(cwd);
    let mut servers = BTreeMap::new();
    let mut errors = Vec::new();
    let mut project = None;

    let own = home.join("mcp.json");
    let own = own.is_file().then(|| parse(&own)).transpose().unwrap_or_else(|e| {
        errors.push(format!("{e:#}"));
        None
    });
    if let Some(user) = user.filter(|_| own.as_ref().is_none_or(|own| own.others)) {
        // The first tool to name a server keeps the name.
        for s in others::servers(user, root, &mut errors) {
            servers.entry(s.name.clone()).or_insert(s);
        }
    }
    // What sqwrt's file turns off stays in the list, so that it can be
    // turned on again from there.
    let mut off = Vec::new();
    if let Some(own) = own {
        off = own.off;
        servers.extend(own.servers.into_iter().map(|mut s| {
            s.transport = s.transport.expanded();
            (s.name.clone(), s)
        }));
    }
    let theirs = root.join(".mcp.json");
    if theirs.is_file() {
        match parse(&theirs) {
            Ok(file) => {
                if !file.servers.is_empty() {
                    project = Some((theirs, file.text));
                }
                // One the repository itself marks disabled is not listed.
                servers.extend(file.servers.into_iter().filter(|s| !file.off.contains(&s.name)).map(|s| (s.name.clone(), s)));
            }
            Err(e) => errors.push(format!("{e:#}")),
        }
    }
    off.retain(|name| servers.contains_key(name));
    Loaded { servers: servers.into_values().collect(), errors, project, off }
}

/// Whose list a server is from, in a word, going by the file: `project`,
/// `user` for sqwrt's own, or the tool it was set up in.
pub fn owner(origin: &Path) -> &'static str {
    if origin.file_name().is_some_and(|f| f == ".mcp.json") {
        return "project";
    }
    let path = origin.to_string_lossy();
    others::TOOLS.iter().find(|(mark, _)| path.contains(mark)).map_or("user", |(_, tool)| tool)
}

/// What a file of sqwrt's shape says.
struct Parsed {
    text: String,
    /// Its servers as written, `${VAR}`s not expanded: those it turns
    /// off too, when it says what they are.
    servers: Vec<ServerConfig>,
    /// The names it turns off, its own or another list's.
    off: Vec<String>,
    others: bool,
}

fn parse(path: &Path) -> Result<Parsed> {
    let text = std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let file: File = serde_json::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
    let mut out = Vec::new();
    let mut off = Vec::new();
    for (name, raw) in file.servers {
        if raw.disabled {
            off.push(name.clone());
            // A bare `{ "disabled": true }` turns off a server of another list.
            if raw.command.is_none() && raw.url.is_none() {
                continue;
            }
        }
        let transport = match (raw.kind.as_deref(), raw.command, raw.url) {
            (Some("http" | "streamable-http" | "sse") | None, None, Some(url)) => Transport::Http { url, headers: raw.headers },
            (Some("stdio") | None, Some(command), _) => Transport::Stdio { command, args: raw.args, env: raw.env },
            _ => anyhow::bail!("{}: server `{name}` needs a `command` or a `url`", path.display()),
        };
        out.push(ServerConfig { name, transport, origin: path.to_owned() });
    }
    Ok(Parsed { text, servers: out, off, others: file.others })
}

/// `${VAR}` and `${VAR:-default}` from the environment; unknown ones become
/// empty. `${env:VAR}`, as Cursor and VS Code write it, is the same.
pub fn expand(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(start) = rest.find("${") {
        out.push_str(&rest[..start]);
        let Some(end) = rest[start..].find('}') else {
            out.push_str(&rest[start..]);
            return out;
        };
        let inner = &rest[start + 2..start + end];
        let inner = inner.strip_prefix("env:").unwrap_or(inner);
        let (var, default) = inner.split_once(":-").map_or((inner, ""), |(v, d)| (v, d));
        out.push_str(&std::env::var(var).unwrap_or_else(|_| default.to_owned()));
        rest = &rest[start + end + 1..];
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_claude_style_files_and_expands_vars() {
        let dir = std::env::temp_dir().join(format!("sqwrt-mcp-config-{}", std::process::id()));
        let (home, repo) = (dir.join("home"), dir.join("repo"));
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(
            home.join("mcp.json"),
            r#"{ "mcpServers": { "files": { "command": "user-files" }, "docs": { "url": "https://u/${SQWRT_NOPE:-mcp}" } } }"#,
        )
        .unwrap();
        std::fs::write(
            repo.join(".mcp.json"),
            r#"{ "mcpServers": {
                "files": { "command": "npx", "args": ["-y", "srv", "${SQWRT_TEST_DIR:-.}"], "env": { "K": "${SQWRT_NOPE}" } },
                "off": { "command": "x", "disabled": true },
                "remote": { "type": "http", "url": "https://x/mcp", "headers": { "A": "Bearer ${SQWRT_NOPE:-t}" } }
            } }"#,
        )
        .unwrap();
        let loaded = load(&home, &repo.join("src"), None);
        assert_eq!(loaded.waiting(|_| false), 2, "the project's two servers wait, the one it turns off is not there");
        assert_eq!(loaded.waiting(|_| true), 0);
        let Loaded { servers, errors, project, off } = loaded;
        assert!(off.is_empty());
        assert!(errors.is_empty(), "{errors:?}");
        let names: Vec<&str> = servers.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["docs", "files", "remote"]);
        assert!(matches!(&servers[0].transport, Transport::Http { url, .. } if url == "https://u/mcp"), "the user's own file expands");
        let (path, text) = project.unwrap();
        assert!(path == repo.join(".mcp.json") && text.contains("\"remote\""));
        assert!(servers[1..].iter().all(|s| s.origin == path));
        assert!(
            matches!(&servers[1].transport, Transport::Stdio { args, env, .. } if args[2] == "${SQWRT_TEST_DIR:-.}" && env["K"] == "${SQWRT_NOPE}"),
            "the project's file is kept as written"
        );
        assert_eq!(
            servers[1].transport.expanded(),
            Transport::Stdio {
                command: "npx".into(),
                args: vec!["-y".into(), "srv".into(), ".".into()],
                env: [("K".to_owned(), String::new())].into()
            }
        );
        assert!(matches!(servers[2].transport.expanded(), Transport::Http { headers, .. } if headers["A"] == "Bearer t"));

        std::fs::write(repo.join(".mcp.json"), "{ nope").unwrap();
        let broken = load(&home, &repo, None);
        assert!(broken.errors.len() == 1 && broken.project.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
