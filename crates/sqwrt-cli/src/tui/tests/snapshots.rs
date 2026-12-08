//! Every screen at three terminal sizes, kept as text next to this file in
//! `snapshots/`. A change to how anything draws shows up as a diff there.
//! `SQWRT_SNAPSHOTS=update cargo test -p sqwrt-cli snapshots` rewrites them.

use std::path::{Path, PathBuf};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use serde_json::json;
use sqwrt_protocol::{Event as CoreEvent, EventKind, SessionId};

use super::super::app::{App, Mark};
use super::{app, key, screen_sized, store_at, typed};

const SIZES: [(u16, u16); 3] = [(60, 24), (90, 30), (140, 40)];

/// A folder for the scene's files at a path that is the same on every run,
/// since paths show on screen.
fn fixture(scene: &str) -> PathBuf {
    let dir = Path::new("/tmp/sqwrt-snapshots").join(scene);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("project/src")).unwrap();
    std::fs::write(dir.join("project/src/main.rs"), "fn main() {}\n").unwrap();
    std::fs::write(dir.join("project/Cargo.toml"), "[package]\n").unwrap();
    dir
}

/// An app in the scene's project folder, without a provider.
fn bare(scene: &str) -> App {
    let dir = fixture(scene);
    let mut app = app(store_at(dir.join("home"), &[]));
    app.cwd = dir.join("project");
    app
}

/// An app in the scene's project folder with a session on `or/claude`.
fn scene(scene: &str) -> (App, SessionId) {
    let dir = fixture(scene);
    let store = store_at(dir.join("home"), &[("or", &["default", "work"], &["claude", "gpt"]), ("local", &[], &["qwen"])]);
    let mut config = store.load_config().unwrap();
    config.default_model = Some("or/claude".into());
    store.save_config(&config).unwrap();
    let mut app = app(store);
    app.cwd = dir.join("project");
    let session = app.session_id().unwrap();
    (app, session)
}

fn command(app: &mut App, line: &str) {
    typed(app, line);
    key(app, KeyCode::Enter);
}

fn check(name: &str, app: &mut App) {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/tui/tests/snapshots");
    let update = std::env::var_os("SQWRT_SNAPSHOTS").is_some_and(|v| v == "update");
    // The status line counts the turn's seconds, and thinking its own.
    app.turn_started = app.turn_started.map(|_| std::time::Instant::now());
    for e in &mut app.entries {
        if let super::EntryKind::Thought { since, took, .. } = &mut e.kind {
            *since = since.map(|_| std::time::Instant::now());
            *took = took.map(|_| std::time::Duration::from_millis(3300));
            e.rev += 1;
        }
    }
    for (w, h) in SIZES {
        // The version changes with every release.
        let got = screen_sized(app, w, h).replace(concat!("v", env!("CARGO_PKG_VERSION")), "vX.Y.Z");
        // On Windows the fake MCP server runs as `python`, not `python3`, a
        // missing program is told in other words, and a folder that was
        // looked up gets its drive (whichever the checkout is on); on macOS
        // /tmp is /private/tmp once looked up: a screen that shows these
        // cannot match.
        let windowsy = ["python /tmp/", "program not found", ":\\tmp", ":/tmp"];
        let macish = cfg!(target_os = "macos") && got.contains("/private/tmp/");
        if macish || cfg!(windows) && windowsy.iter().any(|w| got.contains(w)) {
            continue;
        }
        let path = dir.join(format!("{name}@{w}.txt"));
        if update {
            std::fs::write(&path, format!("{got}\n")).unwrap();
            continue;
        }
        let want = std::fs::read_to_string(&path)
            .unwrap_or_else(|_| panic!("no snapshot {}: run with SQWRT_SNAPSHOTS=update", path.display()));
        let want = want.strip_suffix('\n').unwrap_or(&want);
        if got != want {
            let line = got.lines().zip(want.lines()).position(|(g, w)| g != w).unwrap_or(0);
            panic!(
                "{name}@{w} differs from its snapshot at line {}; SQWRT_SNAPSHOTS=update rewrites it\n── want ──\n{want}\n── got ──\n{got}",
                line + 1
            );
        }
    }
}

#[tokio::test]
async fn welcome() {
    check("welcome-no-provider", &mut bare("welcome-no-provider"));
    check("welcome", &mut scene("welcome").0);
}

/// A conversation with every kind of entry in it.
fn conversation(name: &str) -> App {
    let (mut app, main) = scene(name);
    let child = SessionId::new();
    let ev = |app: &mut App, session, kind| app.on_event(CoreEvent { session, kind });
    let begin = |call_id: &str, tool: &str, input| EventKind::ToolCallBegin { call_id: call_id.into(), tool: tool.into(), input };
    let end = |call_id: &str, output: &str, is_error| EventKind::ToolCallEnd { call_id: call_id.into(), output: output.into(), is_error };

    command(&mut app, "why does the build fail?");
    ev(&mut app, main, EventKind::Checkpoint { id: 0, files: true, saved: None, note: None });
    ev(&mut app, main, EventKind::Thinking { text: "The build fails somewhere.\nI should read the manifest first.".into() });
    ev(&mut app, main, EventKind::TextDelta { text: "Let me look.\n\n## Plan\n\n- read `Cargo.toml`\n- run the **tests**\n\n```rust\nfn main() {}\n```\n".into() });
    let todos = json!({ "todos": [
        { "content": "read the code", "status": "completed" },
        { "content": "write the fix", "status": "in_progress" },
        { "content": "run the tests", "status": "pending" },
    ] });
    ev(&mut app, main, begin("t0", "todo_write", todos));
    ev(&mut app, main, end("t0", "ok", false));
    ev(&mut app, main, begin("t1", "bash", json!({ "command": "cargo build" })));
    ev(&mut app, main, end("t1", "   Compiling sqwrt v0\n    Finished dev\n", false));
    ev(&mut app, main, begin("t2", "web_fetch", json!({ "url": "https://example.com/api" })));
    let refused = "403 Forbidden\n{\n  \"error\": {\n    \"code\": 403,\n    \"status\": \"TOS_VIOLATION\",\n    \"message\": \"This account is not allowed.\"\n  }\n}";
    ev(&mut app, main, end("t2", refused, true));
    ev(&mut app, main, begin("t3", "script", json!({ "code": "for p in tools.glob{ pattern = \"src/**/*.rs\" }:gmatch(\"[^\\n]+\") do tools.read_file{ path = p } end" })));
    // What a script calls hangs under it, and folds away when it is done.
    ev(&mut app, main, begin("nested_1", "read_file", json!({ "path": "src/main.rs" })));
    ev(&mut app, main, end("nested_1", "fn main() {}", false));
    ev(&mut app, main, end("t3", "1", false));
    ev(&mut app, main, begin("t4", "script", json!({ "code": "return tools.read_file{ path = 'Cargo.toml' }" })));
    ev(&mut app, main, begin("nested_2", "read_file", json!({ "path": "Cargo.toml" })));
    ev(&mut app, main, end("nested_2", "[package]", false));
    // The tries of one request are one line, and a page of JSON is its message.
    let refusal = format!("api error {refused}");
    ev(&mut app, main, EventKind::Retrying { attempt: 1, of: 5, reason: "stream closed".into() });
    ev(&mut app, main, EventKind::Retrying { attempt: 2, of: 5, reason: refusal.clone() });
    ev(&mut app, main, EventKind::Error { message: refusal.clone() });
    ev(&mut app, main, EventKind::Error { message: refusal });
    let task = json!({ "description": "find auth", "prompt": "where is auth?", "subagent_type": "explore" });
    ev(&mut app, main, begin("t5", "task", task));
    ev(&mut app, child, EventKind::SessionStarted { parent: Some(main), call_id: Some("t5".into()) });
    ev(&mut app, child, begin("c1", "grep", json!({ "pattern": "login" })));
    ev(&mut app, child, end("c1", "src/auth.rs:3", false));
    ev(&mut app, child, begin("c2", "read_file", json!({ "path": "src/auth.rs" })));
    ev(&mut app, main, EventKind::Thinking { text: "Meanwhile, what else could it be?".into() });
    ev(&mut app, main, EventKind::Usage { used: 90_000, window: 128_000 });
    ev(&mut app, main, EventKind::Tokens { input: 90_000, output: 1_200, cache_read: 40_000, cache_write: 0 });
    app
}

#[tokio::test]
async fn transcript() {
    let mut app = conversation("transcript");
    check("transcript", &mut app);
    app.on_terminal(Event::Key(KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL)));
    check("transcript-expanded", &mut app);
    key(&mut app, KeyCode::PageUp);
    check("transcript-scrolled", &mut app);
    app.on_terminal(Event::Key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL)));
    typed(&mut app, "cargo");
    check("transcript-search", &mut app);
}

#[tokio::test]
async fn panels() {
    let (mut app, main) = scene("approval");
    command(&mut app, "fix it");
    let input = json!({ "path": "src/main.rs", "old_string": "fn main() {}", "new_string": "fn main() {\n    run();\n}" });
    let kind = EventKind::ApprovalRequest { call_id: "e1".into(), tool: "edit_file".into(), input, reason: Some("outside the project".into()), suggested: vec!["edit(src/**)".into()], forced: false };
    app.on_event(CoreEvent { session: main, kind });
    check("approval", &mut app);
    key(&mut app, KeyCode::Char('e'));
    check("approval-edit", &mut app);

    let (mut app, main) = scene("approval-forced");
    command(&mut app, "install it");
    let input = json!({ "command": "make install", "sandbox": false });
    let kind = EventKind::ApprovalRequest { call_id: "b1".into(), tool: "bash".into(), input, reason: Some("runs outside the sandbox".into()), suggested: vec!["bash(make install)".into()], forced: true };
    app.on_event(CoreEvent { session: main, kind });
    check("approval-forced", &mut app);

    let (mut app, _) = scene("commands");
    typed(&mut app, "/");
    check("commands", &mut app);
    typed(&mut app, "re");
    check("commands-filtered", &mut app);

    let (mut app, _) = scene("attachment");
    let png = base64::Engine::decode(
        &base64::engine::general_purpose::STANDARD,
        "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGNgYGBgAAAABQABh6FO1AAAAABJRU5ErkJggg==",
    )
    .unwrap();
    let shot = app.cwd.join("shot.png");
    std::fs::write(&shot, png).unwrap();
    app.on_terminal(Event::Paste(shot.display().to_string()));
    app.toast = None;
    typed(&mut app, "what is on this picture?");
    check("attachment", &mut app);
}

#[tokio::test]
async fn pickers() {
    let (mut app, _) = scene("help");
    command(&mut app, "/help");
    check("help", &mut app);
    key(&mut app, KeyCode::Right);
    check("help-keys", &mut app);

    let (mut app, _) = scene("models");
    command(&mut app, "/model");
    check("models", &mut app);
    typed(&mut app, "qw");
    check("models-filtered", &mut app);

    let (mut app, _) = scene("palette");
    app.on_terminal(Event::Key(KeyEvent::new(KeyCode::Char('k'), KeyModifiers::CONTROL)));
    check("palette", &mut app);
    typed(&mut app, "mo");
    check("palette-found", &mut app);

    let (mut app, _) = scene("lang");
    command(&mut app, "/lang");
    check("lang", &mut app);

    let (mut app, _) = scene("effort");
    app.on_terminal(Event::Key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::CONTROL)));
    check("effort", &mut app);
}

#[tokio::test]
async fn providers() {
    let (mut app, _) = scene("providers");
    command(&mut app, "/providers");
    check("providers", &mut app);
    key(&mut app, KeyCode::Enter);
    check("providers-detail", &mut app);

    let mut app = bare("providers-add");
    command(&mut app, "/providers");
    check("providers-catalog", &mut app);
    typed(&mut app, "zzz");
    key(&mut app, KeyCode::Enter);
    typed(&mut app, "http://localhost:1");
    key(&mut app, KeyCode::Tab);
    typed(&mut app, "secret");
    check("providers-add", &mut app);

    // A device sign-in shows the code the page asks for.
    let mut app = bare("providers-device");
    command(&mut app, "/providers");
    let Some(super::Overlay::Providers(d)) = &mut app.overlay else { panic!("no providers dialog") };
    d.go(super::super::dialog::View::SignIn(super::super::dialog::SignIn::new("kimi", None)));
    let url = "https://www.kimi.com/code/authorize_device?user_code=WXYZ-9876";
    app.on_bg(super::super::app::Bg::SignInUrl { url: url.into(), code: Some("WXYZ-9876".into()), polls: true, paste_only: false });
    check("providers-device-sign-in", &mut app);
}

#[tokio::test]
async fn history() {
    use sqwrt_core::Journal;
    use sqwrt_llm::Message;

    let (mut app, main) = scene("history");
    command(&mut app, "/resume");
    check("history-empty", &mut app);
    app.overlay = None;

    let saved = crate::agent::sessions(&app.store, &app.cwd);
    saved.record(SessionId::new(), &Message::user_text("what is in this repo?"));
    for (id, text) in ["first thing", "second thing\nwith a second line"].into_iter().enumerate() {
        command(&mut app, text);
        app.on_event(CoreEvent { session: main, kind: EventKind::Checkpoint { id: id as u32, files: id == 0, saved: None, note: None } });
        app.on_event(CoreEvent { session: main, kind: EventKind::TurnComplete });
    }
    app.marks.push(Mark { id: 9, entry: None, text: String::new(), files: true, saved: None });
    app.toast = None;
    command(&mut app, "/resume");
    check("history", &mut app);
    key(&mut app, KeyCode::Char('f'));
    typed(&mut app, "thing");
    check("history-filtering", &mut app);
    key(&mut app, KeyCode::Enter);
    check("history-filtered", &mut app);
    key(&mut app, KeyCode::Esc);
    key(&mut app, KeyCode::Esc);
    command(&mut app, "/rewind");
    check("rewind", &mut app);
}

#[tokio::test]
async fn memory() {
    use crate::trail::{Kind, Use};

    let (mut app, _) = scene("memory");
    command(&mut app, "/memory");
    check("memory-empty", &mut app);
    app.overlay = None;

    command(&mut app, "# run tests with DOCKER=1");
    command(&mut app, "## answer in Russian");
    app.toast = None;
    std::fs::write(app.cwd.join("AGENTS.md"), "use cargo nextest\n").unwrap();
    crate::agent::trail(&app.store, &app.cwd)
        .update(|d, now| {
            d.touch("src/main.rs", Use::Edit, now);
            d.touch("Cargo.toml", Use::Read, now);
            d.fail(Kind::Bash, "cargo test", "exit 101: error[E0425]: cannot find value `y`", now);
            d.fail(Kind::Note, "bump tokio", "breaks the MSRV", now);
        })
        .unwrap();
    command(&mut app, "/memory");
    check("memory", &mut app);
    key(&mut app, KeyCode::Char('d'));
    check("memory-confirm", &mut app);
    app.overlay = None;
    command(&mut app, "/trail");
    check("trail", &mut app);
    key(&mut app, KeyCode::Down);
    key(&mut app, KeyCode::Down);
    check("trail-dead-end", &mut app);
}

#[tokio::test]
async fn extensions() {
    use crate::skills::Skill;
    use sqwrt_core::AgentDef;
    use sqwrt_mcp::{Mcp, ServerConfig, Transport};

    let (mut app, _) = scene("extensions");
    command(&mut app, "/mcp");
    check("extensions-empty", &mut app);
    app.overlay = None;

    let skill = |name: &str, description: &str, source| Skill { name: name.into(), description: description.into(), dir: "/nowhere".into(), source };
    app.skills = vec![
        skill("review", "Review the current diff for bugs, missing tests and anything that reads badly", "project"),
        skill("release-notes", "Write release notes from the commits since the last tag", "user"),
    ];
    let agent = |name: &str, description: &str, tools: Option<&[&str]>, source| AgentDef {
        name: name.into(),
        description: description.into(),
        prompt: String::new(),
        tools: tools.map(|t| t.iter().map(|t| t.to_string()).collect()),
        model: None,
        source,
    };
    // The repository brings one of its own, which waits for trust.
    let dir = fixture("agents");
    let (home, repo) = (dir.join("home"), dir.join("repo"));
    std::fs::create_dir_all(repo.join(".git")).unwrap();
    std::fs::create_dir_all(repo.join(".sqwrt/agents")).unwrap();
    std::fs::write(repo.join(".sqwrt/agents/deploy.md"), "---\ndescription: Ships the build to production\ntools: Bash\n---\nDeploy.\n").unwrap();
    app.agents = crate::agents::Agents::load(&home, &repo);
    app.agents.offered = vec![
        agent("explore", "Read-only search through the code", Some(&["read_file", "grep", "glob"]), "built-in"),
        agent("general", "Anything the main agent can do", None, "built-in"),
    ];

    let dir = fixture("hooks");
    let (home, repo) = (dir.join("home"), dir.join("repo"));
    std::fs::create_dir_all(repo.join(".git")).unwrap();
    std::fs::create_dir_all(repo.join(".sqwrt")).unwrap();
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(home.join("settings.json"), r#"{ "hooks": { "Stop": [{ "hooks": [{ "command": "notify-send done" }] }] } }"#).unwrap();
    std::fs::write(
        repo.join(".sqwrt/settings.json"),
        r#"{ "hooks": { "PreToolUse": [{ "matcher": "Bash", "hooks": [{ "command": "./scripts/guard.sh", "timeout": 5 }] }] } }"#,
    )
    .unwrap();
    app.hooks = std::sync::Arc::new(crate::hooks::HookRunner::load(&home, &repo));

    let dir = fixture("mcp");
    let script = dir.join("server.py");
    std::fs::write(
        &script,
        r#"
import sys, json
for line in sys.stdin:
    m = json.loads(line)
    r = {"initialize": {"protocolVersion": "2025-06-18", "serverInfo": {"name": "fake"}},
         "tools/list": {"tools": [{"name": "echo", "inputSchema": {"type": "object"}}, {"name": "add", "inputSchema": {"type": "object"}}]}}.get(m.get("method"))
    if r is not None:
        print(json.dumps({"jsonrpc": "2.0", "id": m["id"], "result": r}), flush=True)
"#,
    )
    .unwrap();
    let server = |name: &str, command: &str, args: Vec<String>, origin: &str| ServerConfig {
        name: name.into(),
        transport: Transport::Stdio { command: command.into(), args, env: Default::default() },
        origin: dir.join(origin),
    };
    app.mcp = Mcp::with_servers(
        vec![
            server("fake", sqwrt_tools::platform::PYTHON, vec![sqwrt_tools::platform::shown(&script)], ".mcp.json"),
            server("gone", "sqwrt-no-such-server", vec![], "mcp.json"),
        ],
        vec![],
        &dir,
    );
    app.mcp.ready(std::time::Duration::from_secs(10)).await;
    app.on_tick();
    app.toast = None;
    app.sqwrtik.tick = 0;

    command(&mut app, "/mcp");
    check("mcp", &mut app);
    key(&mut app, KeyCode::Down);
    check("mcp-failed", &mut app);
    key(&mut app, KeyCode::Right);
    check("skills", &mut app);
    key(&mut app, KeyCode::Right);
    check("agents", &mut app);
    key(&mut app, KeyCode::Down);
    key(&mut app, KeyCode::Down);
    check("agents-held", &mut app);
    key(&mut app, KeyCode::Right);
    check("hooks", &mut app);
    key(&mut app, KeyCode::Right);
    check("discover", &mut app);
    typed(&mut app, "files");
    key(&mut app, KeyCode::Enter);
    check("discover-asking", &mut app);
    app.on_bg(super::catalogs_answer("files"));
    check("discover-found", &mut app);

    let source = fixture("discover").join("source");
    std::fs::create_dir_all(source.join("review/scripts")).unwrap();
    std::fs::write(source.join("review/SKILL.md"), "---\nname: review\ndescription: Review the current diff\n---\nLook at it.\n").unwrap();
    std::fs::write(source.join("review/scripts/run.sh"), "#!/bin/sh\n").unwrap();
    key(&mut app, KeyCode::Enter);
    check("discover-fetching", &mut app);
    let offer = crate::market::skills::offer(&app.store, &source.display().to_string(), &["review".into()], false, false, None).unwrap();
    app.on_bg(super::super::app::Bg::Offered { result: Ok(super::super::screen::Offer::Skills(offer)) });
    check("discover-offer", &mut app);
}

#[tokio::test]
async fn usage() {
    use sqwrt_providers::{Limit, ProviderConfig, Secret, Strategy, Usage};
    use std::collections::BTreeMap;

    use super::super::app::Bg;
    use crate::sessions::{Activity, Folder, Spend};

    let (mut app, _) = scene("usage");
    let mut config = app.store.load_config().unwrap();
    let mut creds = app.store.load_credentials().unwrap();
    let signed_in = [
        ("claude", sqwrt_providers::Protocol::Anthropic, "me@x.com", json!({ "type": "oauth", "service": "claude", "email": "me@x.com", "access_token": "t", "plan": "Claude · Acme" })),
        ("antigravity", sqwrt_providers::Protocol::Google, "me@gmail.com", json!({ "type": "google", "email": "me@gmail.com", "access_token": "t", "refresh_token": "r", "expires_at": 0, "project": "p", "tier": "Google AI Pro" })),
        ("kiro", sqwrt_providers::Protocol::Kiro, "me@kiro.dev", json!({ "type": "kiro", "email": "me@kiro.dev", "auth": { "method": "social", "provider": "Google" }, "access_token": "t", "refresh_token": "r", "expires_at": 0, "profile_arn": "arn:aws:codewhisperer:us-east-1:1:profile/X", "plan_name": "Kiro Free" })),
        ("chatgpt", sqwrt_providers::Protocol::Responses, "me@x.com", json!({ "type": "chatgpt", "email": "me@x.com", "subject": "s", "client_id": "c", "id_token": "x.e30.y", "access_token": "t", "refresh_token": "r", "expires_at": 0, "scopes": [] })),
    ];
    for (id, protocol, label, secret) in signed_in {
        creds.set(id, label, serde_json::from_value::<Secret>(secret).unwrap());
        config.providers.push(ProviderConfig {
            id: id.into(),
            protocol,
            base_url: format!("https://{id}.example"),
            strategy: Strategy::FillFirst,
            accounts: vec![label.into()],
            models: vec![],
        });
    }
    app.store.save_config(&config).unwrap();
    app.store.save_credentials(&creds).unwrap();

    command(&mut app, "/usage");
    check("usage-asking", &mut app);

    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
    let limit = |name: &str, used, resets_in: Option<u64>, note: Option<&str>| Limit {
        name: name.into(),
        used,
        resets_at: resets_in.map(|s| now + s + 30),
        ends: false,
        note: note.map(str::to_owned),
        shared: Vec::new(),
    };
    app.on_bg(Bg::Usage {
        provider: "claude".into(),
        answers: vec![("me@x.com".into(), Ok(Some(Usage { plan: None, limits: vec![
            limit("5-hour session", 42.0, Some(2 * 3600 + 13 * 60), None),
            limit("Weekly · all models", 81.0, Some(4 * 86_400 + 3 * 3600), None),
            limit("Weekly · Opus", 0.4, None, None),
        ] })))],
    });
    app.on_bg(Bg::Usage {
        provider: "antigravity".into(),
        answers: vec![("me@gmail.com".into(), Ok(Some(Usage { plan: None, limits: vec![
            limit("Claude Opus 5", 100.0, Some(3 * 3600), None),
            Limit { shared: vec!["Gemini 4 Hydrogen".into(), "Gemini 4 Neon".into()], ..limit("Gemini models", 25.0, Some(6 * 86_400), None) },
        ] })))],
    });
    app.on_bg(Bg::Usage {
        provider: "kiro".into(),
        answers: vec![("me@kiro.dev".into(), Ok(Some(Usage { plan: None, limits: vec![
            limit("Credits", 0.0, Some(28 * 86_400 + 10 * 3600), Some("0 of 50 credits used")),
            Limit { ends: true, ..limit("Bonus · kiroween26", 70.35, Some(29 * 86_400), Some("2,814.1 of 4,000 credits used")) },
        ] })))],
    });
    app.on_bg(Bg::Usage { provider: "chatgpt".into(), answers: vec![("me@x.com".into(), Ok(None))] });
    check("usage", &mut app);
    // Down to the bonus, which ends rather than starting over.
    for _ in 0..6 {
        key(&mut app, KeyCode::Down);
    }
    check("usage-bonus", &mut app);
    key(&mut app, KeyCode::Up);
    key(&mut app, KeyCode::Up);
    key(&mut app, KeyCode::Up);

    key(&mut app, KeyCode::Right);
    check("stats-counting", &mut app);
    // Thursday 3 December 2026, with a year of prompts behind it.
    let today = 20_790;
    let mut days = BTreeMap::new();
    for back in 0..300i64 {
        let n = ((back * 7 + 3) % 11) as u32;
        if back % 5 != 2 && n > 0 {
            days.insert(today - back, n);
        }
    }
    let used = |input, output, cache_read| sqwrt_llm::Tokens { input, output, cache_read, cache_write: 0 };
    let folder = |path: &str, sessions, prompts, ago, spent| Folder { path: path.into(), sessions, prompts, last: now - ago, spent };
    app.on_bg(Bg::Counted(Activity {
        days,
        today,
        sessions: 57,
        longest: 3 * 3600 + 20 * 60,
        folders: vec![
            folder("~/Projects/sqwrt", 41, 980, 60, used(38_000_000, 900_000, 30_000_000)),
            folder("~/notes", 16, 212, 3 * 86_400, used(2_100_000, 40_000, 1_000_000)),
        ],
        models: vec![
            Spend { model: "claude/claude-opus-5".into(), tokens: used(30_000_000, 700_000, 25_000_000), usd: None },
            Spend { model: "or/gpt-5".into(), tokens: used(10_100_000, 240_000, 6_000_000), usd: Some(14.2) },
        ],
    }));
    check("stats", &mut app);
}

/// An app whose settings have rules in every place and a sandbox changed
/// from the defaults, and a rule of the session's own.
fn with_permissions(name: &str) -> App {
    use sqwrt_core::List;
    let (mut app, _) = scene(name);
    let (home, root) = (app.store.dir().to_owned(), app.rules.root().to_owned());
    crate::settings::add_rules(&home, Some(&root), List::Allow, &["bash(npm test *)".into(), "edit(src/**)".into()]).unwrap();
    crate::settings::add_rules(&home, Some(&root), List::Ask, &["bash(git push *)".into()]).unwrap();
    crate::settings::add_rules(&home, None, List::Allow, &["web_fetch(domain:docs.rs)".into(), "mcp__github__*".into()]).unwrap();
    crate::settings::add_rules(&home, None, List::Deny, &["bash(rm -rf *)".into()]).unwrap();
    crate::settings::set(&home, &["sandbox", "network"], false).unwrap();
    crate::settings::add_to(&home, &["sandbox", "writable"], "~/notes").unwrap();
    crate::settings::add_to(&home, &["sandbox", "mcp", "unconfined"], "browser").unwrap();
    app.rules.reload().unwrap();
    app.session_rules.push("web_search".into());
    app
}

#[tokio::test]
async fn permissions() {
    let (mut app, _) = scene("permissions-empty");
    command(&mut app, "/permissions");
    check("permissions-empty", &mut app);

    let mut app = with_permissions("permissions");
    command(&mut app, "/permissions");
    check("permissions", &mut app);
    key(&mut app, KeyCode::Down);
    key(&mut app, KeyCode::Down);
    check("permissions-ask", &mut app);
    key(&mut app, KeyCode::Char('a'));
    typed(&mut app, "bash(cargo");
    key(&mut app, KeyCode::Enter);
    check("permissions-adding", &mut app);
    key(&mut app, KeyCode::Esc);
    key(&mut app, KeyCode::Right);
    check("sandbox", &mut app);
    key(&mut app, KeyCode::Down);
    check("sandbox-network", &mut app);

    let mut app = with_permissions("sandbox-unsupported");
    app.sandbox = Err(crate::sandbox::Off::System);
    command(&mut app, "/sandbox");
    check("sandbox-unsupported", &mut app);
}

/// The main screens in Russian: everything drawn here follows the language.
#[tokio::test]
async fn russian() {
    let _ru = crate::i18n::scoped(crate::i18n::Lang::Ru);
    check("ru-welcome-no-provider", &mut bare("ru-welcome-no-provider"));
    check("ru-welcome", &mut scene("ru-welcome").0);

    let mut app = conversation("ru-transcript");
    check("ru-transcript", &mut app);

    let (mut app, main) = scene("ru-approval");
    command(&mut app, "fix it");
    let input = json!({ "path": "src/main.rs", "old_string": "fn main() {}", "new_string": "fn main() {\n    run();\n}" });
    let kind = EventKind::ApprovalRequest { call_id: "e1".into(), tool: "edit_file".into(), input, reason: Some("outside the project".into()), suggested: vec!["edit(src/**)".into()], forced: false };
    app.on_event(CoreEvent { session: main, kind });
    check("ru-approval", &mut app);
    key(&mut app, KeyCode::Char('e'));
    check("ru-approval-edit", &mut app);

    let (mut app, _) = scene("ru-commands");
    typed(&mut app, "/");
    check("ru-commands", &mut app);

    let (mut app, _) = scene("ru-help");
    command(&mut app, "/help");
    check("ru-help", &mut app);
    key(&mut app, KeyCode::Right);
    check("ru-help-keys", &mut app);

    let (mut app, _) = scene("ru-effort");
    app.on_terminal(Event::Key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::CONTROL)));
    check("ru-effort", &mut app);

    let mut app = with_permissions("ru-permissions");
    command(&mut app, "/permissions");
    check("ru-permissions", &mut app);
    let mut app = with_permissions("ru-sandbox-unsupported");
    app.sandbox = Err(crate::sandbox::Off::System);
    command(&mut app, "/sandbox");
    check("ru-sandbox-unsupported", &mut app);
    let (mut app, _) = scene("ru-lang");
    command(&mut app, "/lang");
    check("ru-lang", &mut app);

    let (mut app, _) = scene("ru-providers");
    command(&mut app, "/providers");
    check("ru-providers", &mut app);
    key(&mut app, KeyCode::Enter);
    check("ru-providers-detail", &mut app);
}

/// Every literal the drawing wraps in `t!` or `plural` has its Russian, so
/// a new one cannot slip through in English.
#[test]
fn every_literal_drawn_has_russian() {
    let _ru = crate::i18n::scoped(crate::i18n::Lang::Ru);
    let sources = [
        include_str!("../view.rs"),
        include_str!("../popup.rs"),
        include_str!("../screen.rs"),
        include_str!("../side.rs"),
        include_str!("../usage.rs"),
        include_str!("../permissions.rs"),
        include_str!("../mod.rs"),
    ];
    let (mut untold, mut seen) = (Vec::new(), 0);
    for source in sources {
        for (mark, plural) in [("t!(\"", false), ("plural(", true), ("counted(", true)] {
            for (at, _) in source.match_indices(mark) {
                // `format!(` ends in `t!(` too.
                if source[..at].ends_with(|c: char| c.is_alphanumeric() || c == '_') {
                    continue;
                }
                let rest = &source[at + mark.len()..];
                let literal = if plural {
                    // The second literal of the call is the one the Russian
                    // is kept under; a call without literals is no call.
                    let line = rest.lines().next().unwrap_or_default();
                    match line.split('"').skip(1).step_by(2).nth(1) {
                        Some(many) => many,
                        None => continue,
                    }
                } else {
                    rest.split('"').next().unwrap_or_default()
                };
                seen += 1;
                if literal.is_empty() || literal.contains('{') && !literal.contains("{}") {
                    continue;
                }
                let has = crate::i18n::tr_static(Box::leak(literal.to_owned().into_boxed_str())) != literal;
                if !has && !untold.contains(&literal) {
                    untold.push(literal);
                }
            }
        }
    }
    assert!(seen > 150, "the literals were not found: {seen}");
    assert!(untold.is_empty(), "no Russian for {untold:?}");
}
