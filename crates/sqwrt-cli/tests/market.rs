//! `sqwrt skill` and `sqwrt mcp` as they are typed, against catalogs that
//! answer from this file.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use serde_json::{Value, json};

/// A catalog: answers each GET with what `answer` makes of its path.
fn catalog(answer: fn(&str) -> Option<Value>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for sock in listener.incoming() {
            let Ok(mut sock) = sock else { return };
            let (mut seen, mut buf) = (Vec::new(), [0u8; 4096]);
            while !seen.windows(4).any(|w| w == b"\r\n\r\n") {
                match sock.read(&mut buf) {
                    Ok(n) if n > 0 => seen.extend_from_slice(&buf[..n]),
                    _ => break,
                }
            }
            let request = String::from_utf8_lossy(&seen).into_owned();
            let path = request.split_whitespace().nth(1).unwrap_or_default();
            let (status, body) = match answer(path) {
                Some(json) => ("200 OK", json.to_string()),
                None => ("404 Not Found", json!({ "detail": "Server not found" }).to_string()),
            };
            let head = format!("HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n", body.len());
            let _ = sock.write_all(format!("{head}{body}").as_bytes());
        }
    });
    url
}

fn registry(path: &str) -> Option<Value> {
    let files = json!({
        "server": {
            "name": "io.github.acme/files",
            "description": "Read and write files under one folder.",
            "version": "1.2.0",
            "repository": { "url": "https://github.com/acme/files" },
            "packages": [{
                "registryType": "npm", "identifier": "@acme/files", "version": "1.2.0", "transport": { "type": "stdio" },
                "environmentVariables": [{ "name": "ACME_KEY", "isRequired": true }]
            }]
        },
        "_meta": { "io.modelcontextprotocol.registry/official": { "status": "active", "publishedAt": "2025-01-02T03:04:05Z" } }
    });
    match path {
        "/v0.1/servers?search=files&version=latest&limit=50" => Some(json!({ "servers": [files] })),
        // The name is one segment: its slash is escaped.
        "/v0.1/servers/io.github.acme%2Ffiles/versions/latest" => Some(files),
        _ => None,
    }
}

fn skills_search(path: &str) -> Option<Value> {
    (path == "/api/search?q=code+review&limit=20")
        .then(|| json!({ "skills": [{ "source": "acme/skills", "skillId": "review", "name": "review", "installs": 1200 }] }))
}

struct Place {
    home: PathBuf,
    project: PathBuf,
}

impl Place {
    fn new(name: &str) -> Self {
        let base = std::env::temp_dir().join(format!("sqwrt-market-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let place = Self { home: base.join("home"), project: base.join("project") };
        std::fs::create_dir_all(&place.home).unwrap();
        std::fs::create_dir_all(place.project.join(".git")).unwrap();
        place
    }

    fn sqwrt(&self, args: &[&str], env: (&str, &str)) -> (bool, String, String) {
        let Output { status, stdout, stderr } = Command::new(env!("CARGO_BIN_EXE_sqwrt"))
            .args(args)
            .env("SQWRT_HOME", &self.home)
            // Not the skills of whoever runs the tests.
            .env("HOME", &self.home)
            .env(env.0, env.1)
            .current_dir(&self.project)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        (status.success(), String::from_utf8_lossy(&stdout).into_owned(), String::from_utf8_lossy(&stderr).into_owned())
    }
}

fn json_of(path: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

#[test]
fn a_server_goes_from_the_registry_into_mcp_json() {
    let place = Place::new("mcp");
    let url = catalog(registry);
    let env = ("SQWRT_MCP_REGISTRY", url.as_str());

    let (ok, out, err) = place.sqwrt(&["mcp", "find", "files"], env);
    assert!(ok, "{err}");
    assert_eq!(out, "io.github.acme/files  1.2.0  npx\n    Read and write files under one folder.\n");

    // Nobody at the terminal and no --yes: it shows the entry and stops.
    let (ok, _, err) = place.sqwrt(&["mcp", "add", "io.github.acme/files"], env);
    assert!(!ok && err.contains("nobody to ask") && err.contains("@acme/files@1.2.0"), "{err}");
    assert!(!place.home.join("mcp.json").exists());

    let (ok, _, err) = place.sqwrt(&["mcp", "add", "io.github.acme/files", "--yes", "--", "/srv/data"], env);
    assert!(ok, "{err}");
    assert!(err.contains("set ACME_KEY in the environment") && err.contains("https://github.com/acme/files"), "{err}");
    assert!(!err.contains("warning"), "an old, active version needs none: {err}");
    let entry = json!({ "command": "npx", "args": ["-y", "@acme/files@1.2.0", "/srv/data"] });
    assert_eq!(json_of(&place.home.join("mcp.json")), json!({ "mcpServers": { "files": entry } }));

    let (ok, _, err) = place.sqwrt(&["mcp", "add", "io.github.acme/files", "--yes"], env);
    assert!(!ok && err.contains("already has a server `files`"), "{err}");
    let (ok, _, err) = place.sqwrt(&["mcp", "add", "io.github.acme/files", "--yes", "--project", "--as", "theirs"], env);
    assert!(ok && err.contains("once trusted"), "{err}");
    assert_eq!(json_of(&place.project.join(".mcp.json"))["mcpServers"]["theirs"]["command"], "npx");

    let (_, out, _) = place.sqwrt(&["mcp", "list"], env);
    assert_eq!(out, "files  user  npx -y @acme/files@1.2.0 /srv/data\ntheirs  project  npx -y @acme/files@1.2.0\n");
    let (ok, _, err) = place.sqwrt(&["mcp", "remove", "files"], env);
    assert!(ok, "{err}");
    assert_eq!(json_of(&place.home.join("mcp.json")), json!({ "mcpServers": {} }));

    let (ok, _, err) = place.sqwrt(&["mcp", "add", "io.github.acme/nope", "--yes"], env);
    assert!(!ok && err.contains("looking up `io.github.acme/nope`") && err.contains("Server not found"), "{err}");
}

#[test]
fn a_skill_is_installed_listed_updated_and_removed() {
    let place = Place::new("skill");
    let url = catalog(skills_search);
    let env = ("SQWRT_SKILLS_SEARCH", url.as_str());
    let source = place.project.join("their-skills");
    let skill = source.join("skills/review");
    std::fs::create_dir_all(&skill).unwrap();
    std::fs::write(skill.join("SKILL.md"), "---\nname: review\ndescription: Review a diff\n---\nLook at it.\n").unwrap();
    std::fs::write(skill.join("check.sh"), "echo checked\n").unwrap();
    let from = source.to_str().unwrap();

    let (ok, out, err) = place.sqwrt(&["skill", "find", "code", "review"], env);
    assert!(ok, "{err}");
    assert_eq!(out, "acme/skills  review  1200 installs\n");

    let installed = place.home.join("skills/review");
    let (ok, _, err) = place.sqwrt(&["skill", "add", from], env);
    assert!(!ok && err.contains("nobody to ask") && err.contains("2 files, 1 script"), "{err}");
    assert!(!installed.exists());

    let (ok, _, err) = place.sqwrt(&["skill", "add", from, "--yes"], env);
    assert!(ok, "{err}");
    assert_eq!(std::fs::read_to_string(installed.join("check.sh")).unwrap(), "echo checked\n");
    let real = sqwrt_tools::platform::simplified(source.canonicalize().unwrap());
    let (_, out, _) = place.sqwrt(&["skill", "list"], env);
    assert_eq!(out, format!("review  user  {}\n", real.display()));

    let (ok, _, err) = place.sqwrt(&["skill", "update", "--yes"], env);
    assert!(ok && err.contains("review: up to date"), "{err}");
    std::fs::write(skill.join("check.sh"), "echo checked twice\n").unwrap();
    std::fs::write(installed.join("notes.md"), "mine").unwrap();
    let (_, out, _) = place.sqwrt(&["skill", "list"], env);
    assert!(out.contains("changed here"), "{out}");
    let (ok, _, err) = place.sqwrt(&["skill", "update", "--yes"], env);
    assert!(ok && err.contains("and the changes made to it") && err.contains("updated 1"), "{err}");
    assert_eq!(std::fs::read_to_string(installed.join("check.sh")).unwrap(), "echo checked twice\n");

    // The user's own skills are not sqwrt's to replace or delete.
    let own = place.home.join("skills/own");
    std::fs::create_dir_all(&own).unwrap();
    std::fs::write(own.join("SKILL.md"), "---\ndescription: Mine\n---\n").unwrap();
    std::fs::rename(&skill, source.join("skills/own")).unwrap();
    std::fs::write(source.join("skills/own/SKILL.md"), "---\nname: own\ndescription: Theirs\n---\n").unwrap();
    let (ok, _, err) = place.sqwrt(&["skill", "add", from, "--yes"], env);
    assert!(!ok && err.contains("sqwrt did not install it"), "{err}");
    let (ok, _, err) = place.sqwrt(&["skill", "remove", "own"], env);
    assert!(!ok && err.contains("yours to delete") && own.join("SKILL.md").exists(), "{err}");

    let (ok, _, err) = place.sqwrt(&["skill", "remove", "review"], env);
    assert!(ok && !installed.exists(), "{err}");
    let (ok, _, err) = place.sqwrt(&["skill", "remove", "../project"], env);
    assert!(!ok && err.contains("not a skill's name") && place.project.exists(), "{err}");
}

#[test]
fn a_claude_skill_is_found_where_the_system_keeps_the_home_folder() {
    let place = Place::new("claude-home");
    let user = place.home.parent().unwrap().join("user");
    let skill = user.join(".claude/skills/tidy");
    std::fs::create_dir_all(&skill).unwrap();
    std::fs::write(skill.join("SKILL.md"), "---\nname: tidy\ndescription: Tidy up\n---\n").unwrap();
    let mut sqwrt = Command::new(env!("CARGO_BIN_EXE_sqwrt"));
    sqwrt.args(["skill", "list"]).env("SQWRT_HOME", &place.home).current_dir(&place.project).stdin(Stdio::null());
    // Windows seldom sets HOME; its home folder is USERPROFILE.
    if cfg!(windows) {
        sqwrt.env_remove("HOME").env("USERPROFILE", &user);
    } else {
        sqwrt.env("HOME", &user);
    }
    let Output { stdout, stderr, .. } = sqwrt.output().unwrap();
    let out = String::from_utf8_lossy(&stdout);
    assert!(out.starts_with("tidy  claude  "), "{out}{}", String::from_utf8_lossy(&stderr));
}
