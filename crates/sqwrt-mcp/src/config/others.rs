//! The servers the user set up in other tools, read from where each keeps
//! its list in the user's home folder. They are the user's own, like
//! sqwrt's: read at once, variables expanded. What a repository brings for
//! those tools (`.cursor/mcp.json` and the like) is not read.

use std::collections::BTreeMap;
use std::path::Path;

use serde_json::Value;

use super::{ServerConfig, Transport, expand};

/// A part of a path that tells whose file it is, and the tool's name.
pub const TOOLS: &[(&str, &str)] = &[
    (".claude.json", "claude"),
    (".codex", "codex"),
    (".cursor", "cursor"),
    ("opencode", "opencode"),
    ("antigravity", "antigravity"),
    (".gemini", "gemini"),
    (".kiro", "kiro"),
    ("windsurf", "windsurf"),
    ("VSCodium", "vscode"),
    ("Code", "vscode"),
    ("zed", "zed"),
    ("Claude", "claude"),
];

/// How a tool writes its list down.
enum Shape {
    /// An object of servers under this key, each as Claude Code writes one.
    Under(&'static str),
    /// Claude Code's own: `mcpServers`, and the ones kept for this project
    /// alone under `projects`.
    Claude,
    /// opencode: `mcp`, the command and its arguments in one list.
    Opencode,
    /// Codex: TOML, `[mcp_servers.NAME]`.
    Codex,
}

/// Every server the other tools have under `user`, in the order the tools
/// are asked; `root` is the project, for what Claude Code keeps per project.
pub fn servers(user: &Path, root: &Path, errors: &mut Vec<String>) -> Vec<ServerConfig> {
    // Linux keeps settings in ~/.config, macOS in Application Support.
    let settings = [user.join(".config"), user.join("Library/Application Support")];
    let mut files = vec![
        (user.join(".claude.json"), Shape::Claude),
        (user.join(".codex/config.toml"), Shape::Codex),
        (user.join(".cursor/mcp.json"), Shape::Under("mcpServers")),
        (user.join(".gemini/settings.json"), Shape::Under("mcpServers")),
        (user.join(".gemini/antigravity/mcp_config.json"), Shape::Under("mcpServers")),
        (user.join(".kiro/settings/mcp.json"), Shape::Under("mcpServers")),
        (user.join(".codeium/windsurf/mcp_config.json"), Shape::Under("mcpServers")),
    ];
    for dir in &settings {
        files.extend([
            (dir.join("opencode/opencode.json"), Shape::Opencode),
            (dir.join("opencode/opencode.jsonc"), Shape::Opencode),
            (dir.join("Code/User/mcp.json"), Shape::Under("servers")),
            (dir.join("VSCodium/User/mcp.json"), Shape::Under("servers")),
            (dir.join("zed/settings.json"), Shape::Under("context_servers")),
            (dir.join("Claude/claude_desktop_config.json"), Shape::Under("mcpServers")),
        ]);
    }

    let mut out = Vec::new();
    for (path, shape) in files {
        let Ok(text) = std::fs::read_to_string(&path) else { continue };
        if text.trim().is_empty() {
            continue;
        }
        let parsed = match shape {
            Shape::Codex => toml::from_str::<Value>(&text).map_err(|e| e.to_string()),
            _ => serde_json::from_str::<Value>(&plain_json(&text)).map_err(|e| e.to_string()),
        };
        let file = match parsed {
            Ok(file) => file,
            Err(e) => {
                errors.push(format!("{}: not read: {e}", path.display()));
                continue;
            }
        };
        let lists: Vec<&Value> = match shape {
            Shape::Under(key) => vec![&file[key]],
            Shape::Opencode => vec![&file["mcp"]],
            Shape::Codex => vec![&file["mcp_servers"]],
            Shape::Claude => {
                let mine = file["projects"].as_object().into_iter().flatten().filter(|(at, _)| same_place(at, &root.to_string_lossy(), cfg!(windows)));
                std::iter::once(&file["mcpServers"]).chain(mine.map(|(_, project)| &project["mcpServers"])).collect()
            }
        };
        for (name, entry) in lists.into_iter().filter_map(Value::as_object).flatten() {
            if let Some(transport) = transport(entry) {
                out.push(ServerConfig { name: name.clone(), transport, origin: path.clone() });
            }
        }
    }
    out
}

/// Whether Claude Code's name for a project is `root`. On Windows it writes
/// `C:/Users/me/app` where the path reads `C:\Users\me\app`, and the
/// drive's case and a `\\?\` in front do not matter there either.
fn same_place(claude: &str, root: &str, windows: bool) -> bool {
    let plain = |p: &str| {
        let p = p.trim_end_matches(['/', '\\']);
        if !windows {
            return p.to_owned();
        }
        p.strip_prefix(r"\\?\").unwrap_or(p).replace('\\', "/").to_lowercase()
    };
    plain(claude) == plain(root)
}

/// One server, whichever of the tools wrote it down. None for one that is
/// turned off there, or that asks for something only that tool can give.
fn transport(entry: &Value) -> Option<Transport> {
    if entry["disabled"].as_bool() == Some(true) || entry["enabled"].as_bool() == Some(false) {
        return None;
    }
    // VS Code asks the user for `${input:…}` itself; nothing here can.
    if entry.to_string().contains("${input:") {
        return None;
    }
    // opencode writes `{env:VAR}` where the others write `${VAR}`.
    let filled = |s: &str| expand(&s.replace("{env:", "${"));
    let words = |v: &Value| v.as_array().into_iter().flatten().filter_map(Value::as_str).map(filled).collect::<Vec<_>>();
    let map = |v: &Value| -> BTreeMap<String, String> {
        v.as_object()
            .into_iter()
            .flatten()
            .map(|(k, v)| (k.clone(), v.as_str().map_or_else(|| v.to_string(), filled)))
            .collect()
    };
    // Zed's older settings nest the command: `{ "command": { "path": …, "args": … } }`.
    let (entry, command) = match &entry["command"] {
        nested @ Value::Object(_) => (nested, &nested["path"]),
        command => (entry, command),
    };
    Some(match command {
        Value::String(command) => {
            Transport::Stdio { command: filled(command), args: words(&entry["args"]), env: map(if entry["env"].is_object() { &entry["env"] } else { &entry["environment"] }) }
        }
        // opencode: the command and its arguments in one list.
        Value::Array(list) if !list.is_empty() => {
            let mut all = words(command);
            Transport::Stdio { command: all.remove(0), args: all, env: map(&entry["environment"]) }
        }
        _ => {
            let url = ["url", "httpUrl", "serverUrl"].iter().find_map(|k| entry[k].as_str())?;
            let mut headers = map(if entry["headers"].is_object() { &entry["headers"] } else { &entry["http_headers"] });
            // Codex names the variable its token is in.
            if let Some(var) = entry["bearer_token_env_var"].as_str() {
                headers.insert("Authorization".into(), format!("Bearer {}", std::env::var(var).unwrap_or_default()));
            }
            Transport::Http { url: filled(url), headers }
        }
    })
}

/// JSON as the settings of editors are written, made plain: without `//`
/// and `/* */` comments and without commas before a closing bracket.
fn plain_json(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    let mut in_string = false;
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                in_string = !in_string;
                out.push(c);
            }
            '\\' if in_string => {
                out.push(c);
                out.extend(chars.next());
            }
            '/' if !in_string && chars.peek() == Some(&'/') => {
                // To the end of the line, which stays.
                while chars.peek().is_some_and(|c| *c != '\n') {
                    chars.next();
                }
            }
            '/' if !in_string && chars.peek() == Some(&'*') => {
                chars.next();
                let mut last = ' ';
                for c in chars.by_ref() {
                    if last == '*' && c == '/' {
                        break;
                    }
                    last = c;
                }
            }
            ']' | '}' if !in_string => {
                let kept = out.trim_end().len();
                if out[..kept].ends_with(',') {
                    out.replace_range(kept - 1..kept, "");
                }
                out.push(c);
            }
            _ => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::super::{Loaded, load, owner};
    use super::*;
    use std::path::PathBuf;

    fn put(path: PathBuf, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    #[test]
    fn claudes_name_for_a_project_is_matched_as_windows_writes_it() {
        assert!(same_place("C:/Users/WorkP", r"C:\Users\WorkP", true));
        assert!(same_place("c:/users/workp/", r"\\?\C:\Users\WorkP", true));
        assert!(!same_place("C:/Users/WorkP/app", r"C:\Users\WorkP", true));
        assert!(same_place("/home/me/app/", "/home/me/app", false));
        assert!(!same_place("/home/me/App", "/home/me/app", false), "case matters off Windows");
    }

    #[test]
    fn other_tools_servers_are_read_and_sqwrts_own_win() {
        let dir = std::env::temp_dir().join(format!("sqwrt-mcp-others-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (user, home, repo) = (dir.join("user"), dir.join("user/.config/sqwrt"), dir.join("repo"));
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        let project = serde_json::to_string(&repo.to_string_lossy()).unwrap();
        put(
            user.join(".claude.json"),
            &format!(
                r#"{{ "numStartups": 3,
                     "mcpServers": {{ "blender": {{ "type": "stdio", "command": "uvx", "args": ["blender-mcp"], "env": {{ "PORT": "9876" }} }},
                                      "docs": {{ "type": "http", "url": "https://claude.example/mcp" }} }},
                     "projects": {{ {project}: {{ "mcpServers": {{ "here": {{ "command": "only-here" }} }} }},
                                    "/elsewhere": {{ "mcpServers": {{ "there": {{ "command": "not-here" }} }} }} }} }}"#
            ),
        );
        put(
            user.join(".codex/config.toml"),
            "model = \"gpt\"\n[mcp_servers.search]\ncommand = \"npx\"\nargs = [\"-y\", \"search-mcp\"]\n[mcp_servers.search.env]\nKEY = \"k\"\n\
             [mcp_servers.remote]\nurl = \"https://codex.example/mcp\"\nbearer_token_env_var = \"SQWRT_NOPE\"\n[mcp_servers.off]\ncommand = \"x\"\nenabled = false\n",
        );
        put(user.join(".cursor/mcp.json"), r#"{ "mcpServers": { "docs": { "url": "https://cursor.example/mcp" }, "figma": { "url": "https://figma.example/${env:SQWRT_NOPE}" } } }"#);
        put(
            user.join(".config/opencode/opencode.jsonc"),
            r#"{
              // what opencode starts
              "mcp": {
                "files": { "type": "local", "command": ["npx", "-y", "files-mcp", "{env:SQWRT_NOPE}"], "environment": { "ROOT": "/srv" }, },
                "gone": { "type": "local", "command": ["x"], "enabled": false },
                "hosted": { "type": "remote", "url": "https://opencode.example/mcp", "headers": { "X-Key": "a//b" } }, /* the last */
              },
            }"#,
        );
        put(user.join(".config/Code/User/mcp.json"), r#"{ "servers": { "asks": { "command": "x", "args": ["${input:token}"] }, "plain": { "command": "vs" } } }"#);
        put(user.join(".config/zed/settings.json"), r#"{ "context_servers": { "old": { "command": { "path": "zed-old", "args": ["a"] } }, "new": { "command": "zed-new" } } }"#);
        put(user.join(".gemini/antigravity/mcp_config.json"), "");
        put(user.join(".kiro/settings/mcp.json"), "{ broken");
        // sqwrt's own: one of its own under a name another tool has, and one of theirs turned off.
        put(home.join("mcp.json"), r#"{ "mcpServers": { "docs": { "url": "https://mine.example/mcp" }, "figma": { "command": "unused", "disabled": true } } }"#);

        let Loaded { servers, errors, off, .. } = load(&home, &repo.join("src"), Some(&user));
        assert_eq!(off, ["figma"], "turned off by name in sqwrt's file: listed, to be turned on again");
        let seen: Vec<(&str, &str)> = servers.iter().filter(|s| !off.contains(&s.name)).map(|s| (s.name.as_str(), owner(&s.origin))).collect();
        assert_eq!(
            seen,
            [
                ("blender", "claude"),
                ("docs", "user"),
                ("files", "opencode"),
                ("here", "claude"),
                ("hosted", "opencode"),
                ("new", "zed"),
                ("old", "zed"),
                ("plain", "vscode"),
                ("remote", "codex"),
                ("search", "codex"),
            ]
        );
        assert_eq!(errors.len(), 1, "a broken file is said, an empty one is not: {errors:?}");
        assert!(errors[0].contains(".kiro/settings/mcp.json"));

        let of = |name: &str| &servers.iter().find(|s| s.name == name).unwrap().transport;
        assert_eq!(of("blender"), &Transport::Stdio { command: "uvx".into(), args: vec!["blender-mcp".into()], env: [("PORT".to_owned(), "9876".to_owned())].into() });
        assert!(matches!(of("docs"), Transport::Http { url, .. } if url == "https://mine.example/mcp"), "sqwrt's own keeps the name");
        assert_eq!(of("files"), &Transport::Stdio { command: "npx".into(), args: vec!["-y".into(), "files-mcp".into(), String::new()], env: [("ROOT".to_owned(), "/srv".to_owned())].into() });
        assert!(matches!(of("hosted"), Transport::Http { headers, .. } if headers["X-Key"] == "a//b"), "a // inside a string is not a comment");
        assert!(matches!(of("remote"), Transport::Http { headers, .. } if headers["Authorization"] == "Bearer "));
        assert!(matches!(of("search"), Transport::Stdio { args, env, .. } if args[1] == "search-mcp" && env["KEY"] == "k"));
        assert_eq!(of("old"), &Transport::Stdio { command: "zed-old".into(), args: vec!["a".into()], env: BTreeMap::new() });

        // Turned off as a whole in sqwrt's file, or not asked for at all.
        put(home.join("mcp.json"), r#"{ "others": false, "mcpServers": { "docs": { "url": "https://mine.example/mcp" } } }"#);
        assert_eq!(load(&home, &repo, Some(&user)).servers.len(), 1);
        std::fs::remove_file(home.join("mcp.json")).unwrap();
        assert!(load(&home, &repo, None).servers.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn settings_with_comments_read_as_json() {
        let plain = plain_json("{ // one\n \"a\": [1, 2, /* two */ ], \"b\": \"x // y, }\", }");
        assert_eq!(serde_json::from_str::<Value>(&plain).unwrap(), serde_json::json!({ "a": [1, 2], "b": "x // y, }" }));
    }
}
