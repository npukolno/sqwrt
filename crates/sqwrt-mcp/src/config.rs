//! Server definitions, in the `.mcp.json` shape Claude Code uses:
//!
//! ```json
//! { "mcpServers": {
//!     "files": { "command": "npx", "args": ["-y", "@modelcontextprotocol/server-filesystem", "."] },
//!     "docs":  { "type": "http", "url": "https://example.com/mcp", "headers": { "Authorization": "Bearer ${TOKEN}" } }
//! } }
//! ```
//!
//! `${VAR}` and `${VAR:-default}` expand from the environment.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::Deserialize;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Transport {
    Stdio { command: String, args: Vec<String>, env: BTreeMap<String, String> },
    Http { url: String, headers: BTreeMap<String, String> },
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

/// Servers from `$SQWRT_HOME/mcp.json` and the project's `.mcp.json` (at the
/// repository root); a project server replaces a user one of the same name.
/// Broken files are reported, not fatal.
pub fn load(home: &Path, cwd: &Path) -> (Vec<ServerConfig>, Vec<String>) {
    let root = cwd.ancestors().find(|d| d.join(".git").exists()).unwrap_or(cwd);
    let mut servers = BTreeMap::new();
    let mut errors = Vec::new();
    for path in [home.join("mcp.json"), root.join(".mcp.json")] {
        if !path.is_file() {
            continue;
        }
        match parse(&path) {
            Ok(list) => servers.extend(list.into_iter().map(|s| (s.name.clone(), s))),
            Err(e) => errors.push(format!("{e:#}")),
        }
    }
    (servers.into_values().collect(), errors)
}

pub fn parse(path: &Path) -> Result<Vec<ServerConfig>> {
    let text = std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let file: File = serde_json::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
    let mut out = Vec::new();
    for (name, raw) in file.servers {
        if raw.disabled {
            continue;
        }
        let expand_map = |m: BTreeMap<String, String>| m.into_iter().map(|(k, v)| (k, expand(&v))).collect();
        let transport = match (raw.kind.as_deref(), raw.command, raw.url) {
            (Some("http" | "streamable-http" | "sse") | None, None, Some(url)) => {
                Transport::Http { url: expand(&url), headers: expand_map(raw.headers) }
            }
            (Some("stdio") | None, Some(command), _) => Transport::Stdio {
                command: expand(&command),
                args: raw.args.iter().map(|a| expand(a)).collect(),
                env: expand_map(raw.env),
            },
            _ => anyhow::bail!("{}: server `{name}` needs a `command` or a `url`", path.display()),
        };
        out.push(ServerConfig { name, transport, origin: path.to_owned() });
    }
    Ok(out)
}

/// `${VAR}` and `${VAR:-default}` from the environment; unknown ones become empty.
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
            r#"{ "mcpServers": { "files": { "command": "user-files" }, "docs": { "url": "https://u/mcp" } } }"#,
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
        let (servers, errors) = load(&home, &repo.join("src"));
        assert!(errors.is_empty(), "{errors:?}");
        let names: Vec<&str> = servers.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["docs", "files", "remote"]);
        assert_eq!(
            servers[1].transport,
            Transport::Stdio {
                command: "npx".into(),
                args: vec!["-y".into(), "srv".into(), ".".into()],
                env: [("K".to_owned(), String::new())].into()
            }
        );
        assert!(matches!(&servers[2].transport, Transport::Http { headers, .. } if headers["A"] == "Bearer t"));

        std::fs::write(repo.join(".mcp.json"), "{ nope").unwrap();
        assert_eq!(load(&home, &repo).1.len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
