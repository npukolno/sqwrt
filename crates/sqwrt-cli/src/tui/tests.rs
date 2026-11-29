//! Whole-screen checks: drive the app with real terminal events and look at
//! what the view draws.

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use sqwrt_providers::{Config, Credentials, ModelInfo, Protocol, ProviderConfig, Secret, Store, Strategy};
use tokio::sync::mpsc::unbounded_channel;

use super::app::{App, Entry, EntryKind, Hit, ToolState};
use super::view;

fn store(providers: &[(&str, &[&str], &[&str])]) -> Store {
    let dir = std::env::temp_dir().join(format!("sqwrt-tui-test-{}-{}", std::process::id(), rand_suffix()));
    let store = Store::at(dir);
    let mut creds = Credentials::default();
    let config = Config {
        default_model: None,
        providers: providers
            .iter()
            .map(|(id, accounts, models)| {
                for a in *accounts {
                    creds.set(id, a, Secret::ApiKey { key: format!("sk-test-{a}-0123456789abcd") });
                }
                ProviderConfig {
                    id: id.to_string(),
                    protocol: Protocol::OpenAi,
                    base_url: format!("https://{id}.example/v1"),
                    strategy: Strategy::FillFirst,
                    accounts: accounts.iter().map(|a| a.to_string()).collect(),
                    models: models.iter().map(|m| ModelInfo { id: m.to_string(), ..Default::default() }).collect(),
                }
            })
            .collect(),
        ..Default::default()
    };
    store.save_config(&config).unwrap();
    store.save_credentials(&creds).unwrap();
    store
}

fn rand_suffix() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    N.fetch_add(1, Ordering::Relaxed)
}

fn app(store: Store) -> App {
    let (tx, _rx) = unbounded_channel();
    let (bg, _bg_rx) = unbounded_channel();
    std::mem::forget((_rx, _bg_rx));
    let mut app = App::new(store, None, false, tx, bg).unwrap();
    // Keep tests independent of the skills and MCP servers on this machine.
    app.skills.clear();
    app.mcp = sqwrt_mcp::Mcp::with_servers(vec![], vec![], &app.cwd);
    app.hooks = std::sync::Arc::new(crate::hooks::HookRunner::load(&app.store.dir().join("no-hooks"), &app.store.dir().join("no-project")));
    app
}

fn key(app: &mut App, code: KeyCode) {
    app.on_terminal(Event::Key(KeyEvent::new(code, KeyModifiers::NONE)));
}

fn typed(app: &mut App, text: &str) {
    text.chars().for_each(|c| key(app, KeyCode::Char(c)));
}

fn mouse(app: &mut App, kind: MouseEventKind, x: u16, y: u16) {
    app.on_terminal(Event::Mouse(MouseEvent { kind, column: x, row: y, modifiers: KeyModifiers::NONE }));
}

fn click(app: &mut App, x: u16, y: u16) {
    mouse(app, MouseEventKind::Down(MouseButton::Left), x, y);
    mouse(app, MouseEventKind::Up(MouseButton::Left), x, y);
}

fn screen(app: &mut App) -> String {
    screen_sized(app, 90, 30)
}

fn screen_sized(app: &mut App, width: u16, height: u16) -> String {
    let mut term = Terminal::new(TestBackend::new(width, height)).unwrap();
    term.draw(|f| view::draw(f, app)).unwrap();
    let buf = term.backend().buffer().clone();
    (0..buf.area.height)
        .map(|y| (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect::<String>().trim_end().to_owned())
        .collect::<Vec<_>>()
        .join("\n")
}

fn hit_spot(app: &App, want: Hit) -> (u16, u16) {
    let (r, _) = app.hits.iter().rev().find(|(_, h)| *h == want).expect("hit drawn");
    (r.x, r.y)
}

#[tokio::test]
async fn no_provider_nudges_instead_of_sending() {
    let mut app = app(store(&[]));
    assert!(app.overlay.is_none(), "nothing pops up on start");
    typed(&mut app, "hello");
    key(&mut app, KeyCode::Enter);
    let s = screen(&mut app);
    println!("{s}");
    assert!(s.contains("add a provider first — /providers"));
    assert!(s.contains("hello"), "what was typed stays in the prompt");
}

#[tokio::test]
async fn providers_popup_list_detail_and_mouse() {
    let mut app = app(store(&[("openrouter", &["default", "work"], &["claude", "gpt"]), ("local", &[], &["qwen"])]));
    app.overlay = None; // no default model opens the model picker on start
    typed(&mut app, "/providers");
    key(&mut app, KeyCode::Enter);
    let s = screen(&mut app);
    println!("{s}");
    assert!(s.contains("openrouter") && s.contains("2 keys") && s.contains("+ add provider"));

    // Click the first provider: its page opens.
    let (x, y) = hit_spot(&app, Hit::Row(0));
    click(&mut app, x, y);
    let s = screen(&mut app);
    println!("{s}");
    assert!(s.contains("providers › openrouter") && s.contains("sk-te…abcd") && s.contains("refresh models (2)"));

    // Clicking the breadcrumb goes back, clicking outside closes.
    let (x, y) = hit_spot(&app, Hit::Back);
    click(&mut app, x, y);
    assert!(screen(&mut app).contains("+ add provider"));
    click(&mut app, 0, 0);
    assert!(app.overlay.is_none());
}

#[tokio::test]
async fn add_provider_form_and_model_popup() {
    let mut app = app(store(&[]));
    typed(&mut app, "/prov");
    key(&mut app, KeyCode::Enter);
    // Known providers come first, searchable.
    let s = screen(&mut app);
    println!("{s}");
    assert!(s.contains("› ChatGPT plan") && s.contains("Continue with ChatGPT"));
    assert!(s.contains("OpenAI") && s.contains("Anthropic") && s.contains("api key"));
    typed(&mut app, "gem");
    key(&mut app, KeyCode::Enter);
    let s = screen(&mut app);
    println!("{s}");
    assert!(s.contains("providers › Google Gemini") && s.contains("get a key: https://aistudio.google.com/apikey"));
    assert!(s.contains("paste your API key") && !s.contains("url "));
    key(&mut app, KeyCode::Enter);
    assert!(screen(&mut app).contains("paste your API key"), "no request without a key");

    // Back to the list; a search with no match leaves the custom URL row.
    key(&mut app, KeyCode::Esc);
    typed(&mut app, "zzz");
    key(&mut app, KeyCode::Enter);
    typed(&mut app, "http://localhost:1");
    key(&mut app, KeyCode::Tab);
    typed(&mut app, "secret");
    let s = screen(&mut app);
    println!("{s}");
    assert!(s.contains("providers › add") && s.contains("••••••") && s.contains("[ connect ]"));

    let mut app2 = self::app(store(&[("openrouter", &["default"], &["claude", "gpt"]), ("ollama", &[], &["qwen"])]));
    let s = screen(&mut app2);
    println!("{s}");
    assert!(s.contains(" model ") && s.contains("ollama") && s.contains("qwen"));
    let (x, y) = hit_spot(&app2, Hit::Row(1));
    click(&mut app2, x, y);
    assert!(app2.overlay.is_none());
    assert_eq!(app2.model.as_deref(), Some("openrouter/gpt"));
}

#[tokio::test]
async fn approval_buttons_by_keys_and_mouse() {
    let mut app = app(store(&[]));
    app.entries.push(Entry {
        kind: EntryKind::Tool {
            call_id: "c1".into(),
            tool: "bash".into(),
            input: serde_json::json!({ "command": "pwd && ls -la" }),
            state: ToolState::AwaitingApproval,
            output: String::new(),
            open: false,
            owner: None,
        },
        rev: 0,
    });
    let s = screen(&mut app);
    println!("{s}");
    assert!(s.contains(" Allow    Always allow bash    Deny "));
    key(&mut app, KeyCode::Right);
    assert_eq!(app.approval_choice, 1);
    key(&mut app, KeyCode::Left);
    key(&mut app, KeyCode::Left);
    assert_eq!(app.approval_choice, 2);

    screen(&mut app);
    let (x, y) = hit_spot(&app, Hit::Approve(sqwrt_protocol::ApprovalDecision::Approve));
    click(&mut app, x, y);
    assert!(matches!(app.entries.last().unwrap().kind, EntryKind::Tool { state: ToolState::Running, .. }));
}

#[tokio::test]
async fn command_suggestions_follow_arrows_and_mouse() {
    let mut app = app(store(&[]));
    typed(&mut app, "/");
    key(&mut app, KeyCode::Down);
    key(&mut app, KeyCode::Down);
    key(&mut app, KeyCode::Down);
    let s = screen(&mut app);
    println!("{s}");
    assert!(s.contains("› /resume"));
    key(&mut app, KeyCode::Up);
    assert!(screen(&mut app).contains("› /providers"));

    // Hover picks a row, scrolling over the list moves it, a click runs it.
    let (x, y) = hit_spot(&app, Hit::Command(6));
    let at = |kind| MouseEvent { kind, column: x, row: y, modifiers: KeyModifiers::NONE };
    app.on_terminal(Event::Mouse(at(MouseEventKind::Moved)));
    assert_eq!(app.command_choice, 6);
    app.on_terminal(Event::Mouse(at(MouseEventKind::ScrollDown)));
    assert_eq!(app.command_choice, 7);
    app.on_terminal(Event::Mouse(at(MouseEventKind::ScrollUp)));
    let (x, y) = hit_spot(&app, Hit::Command(7));
    click(&mut app, x, y);
    assert!(matches!(app.overlay, Some(super::app::Overlay::Help(0))), "/help opened");
    assert!(app.input.is_empty());

    let s = screen(&mut app);
    println!("{s}");
    assert!(s.contains(" help ") && s.contains("› /model") && s.contains("shift+enter"));
    key(&mut app, KeyCode::Down);
    key(&mut app, KeyCode::Down);
    key(&mut app, KeyCode::Enter);
    assert!(matches!(app.overlay, Some(super::app::Overlay::Providers(_))), "help runs /providers");
}

#[tokio::test]
async fn clicking_sqwrtik_squishes_him() {
    let mut app = app(store(&[]));
    let before = screen(&mut app);
    let (x, y) = hit_spot(&app, Hit::Mascot);
    click(&mut app, x + 5, y);
    assert_eq!(app.mascot_clock().poked, Some(0));
    let after = screen(&mut app);
    println!("{after}");
    assert_ne!(before.lines().nth(1), after.lines().nth(1), "the squash frame drops his tip");
}

#[tokio::test]
async fn resume_lists_this_folders_sessions_and_replays_one() {
    use sqwrt_core::Journal;
    use sqwrt_llm::{ContentBlock, Message, Role};

    let store = store(&[("openrouter", &["default"], &["claude"])]);
    let mut config = store.load_config().unwrap();
    config.default_model = Some("openrouter/claude".into());
    store.save_config(&config).unwrap();

    let cwd = std::env::current_dir().unwrap();
    let saved = crate::agent::sessions(&store, &cwd);
    let id = sqwrt_protocol::SessionId::new();
    for m in [
        Message::user_text("what is in this repo?"),
        Message {
            role: Role::Assistant,
            content: vec![ContentBlock::ToolUse { id: "t1".into(), name: "bash".into(), input: serde_json::json!({ "command": "ls" }) }],
        },
        Message {
            role: Role::User,
            content: vec![ContentBlock::ToolResult { tool_use_id: "t1".into(), content: "Cargo.toml\nsrc".into(), is_error: false }],
        },
        Message { role: Role::Assistant, content: vec![ContentBlock::Text { text: "A Rust crate.".into() }] },
    ] {
        saved.record(id, &m);
    }
    // A session from another folder stays out of this list.
    crate::agent::sessions(&store, std::path::Path::new("/elsewhere")).record(id, &Message::user_text("other folder"));

    let mut app = app(store);
    typed(&mut app, "/resume");
    key(&mut app, KeyCode::Enter);
    let s = screen(&mut app);
    println!("{s}");
    assert!(s.contains(" resume ") && s.contains("what is in this repo?") && s.contains("1 prompt · just now"));
    assert!(!s.contains("other folder"));

    let (x, y) = hit_spot(&app, Hit::Row(0));
    click(&mut app, x, y);
    let s = screen(&mut app);
    println!("{s}");
    assert!(app.overlay.is_none());
    assert!(s.contains("› what is in this repo?") && s.contains("bash") && s.contains("A Rust crate.") && s.contains("resumed · 1 prompt"));
}

#[tokio::test]
async fn shift_tab_cycles_permission_modes() {
    use sqwrt_protocol::Mode;

    let mut app = app(store(&[]));
    assert!(screen(&mut app).contains("/help · shift+tab mode"));
    let order: Vec<Mode> = (0..3)
        .map(|_| {
            key(&mut app, KeyCode::BackTab);
            app.mode
        })
        .collect();
    assert_eq!(order, [Mode::Auto, Mode::Plan, Mode::Default], "no bypass without --yolo");

    key(&mut app, KeyCode::BackTab);
    let s = screen(&mut app);
    println!("{s}");
    assert!(s.contains("⏵ auto  auto · runs what looks safe"));

    // The badge is a button too.
    let (x, y) = hit_spot(&app, Hit::Mode);
    click(&mut app, x, y);
    assert_eq!(app.mode, Mode::Plan);

    // --yolo starts in bypass and keeps it in the cycle.
    let (tx, _rx) = unbounded_channel();
    let (bg, _bg_rx) = unbounded_channel();
    let mut yolo = App::new(store(&[]), None, true, tx, bg).unwrap();
    assert_eq!(yolo.mode, Mode::Bypass);
    assert!(screen(&mut yolo).contains("⏵⏵ bypass permissions"));
    key(&mut yolo, KeyCode::BackTab);
    assert_eq!(yolo.mode, Mode::Default);

    // Auto mode's reason shows in the approval panel.
    app.entries.push(Entry {
        kind: EntryKind::Tool {
            call_id: "c1".into(),
            tool: "bash".into(),
            input: serde_json::json!({ "command": "rm -rf build" }),
            state: ToolState::AwaitingApproval,
            output: String::new(),
            open: false,
            owner: None,
        },
        rev: 0,
    });
    app.approval_reason = Some("rm -r".into());
    let s = screen(&mut app);
    println!("{s}");
    assert!(s.contains("⚠ rm -r"));
}

#[tokio::test]
async fn hash_remembers_and_memory_popup_forgets() {
    use super::app::Overlay;

    let mut app = app(store(&[]));
    typed(&mut app, "# run tests with DOCKER=1");
    key(&mut app, KeyCode::Enter);
    typed(&mut app, "## answer in Russian");
    key(&mut app, KeyCode::Enter);
    assert!(app.input.is_empty());
    assert!(screen(&mut app).contains("remembered (global)"));

    typed(&mut app, "/memory");
    key(&mut app, KeyCode::Enter);
    let s = screen(&mut app);
    println!("{s}");
    assert!(s.contains(" memory ") && s.contains("global   answer in Russian") && s.contains("project  run tests with DOCKER=1"));

    // d asks once, then forgets the selected (global) fact.
    key(&mut app, KeyCode::Char('d'));
    assert!(screen(&mut app).contains("press d again"));
    key(&mut app, KeyCode::Char('d'));
    assert!(matches!(app.overlay, Some(Overlay::Memory { .. })));
    let left: Vec<String> = app.memories().into_iter().map(|(_, m)| m).collect();
    assert_eq!(left, ["run tests with DOCKER=1"]);
}

#[tokio::test]
async fn trail_popup_shows_the_trail_and_forgets() {
    use super::app::Overlay;
    use crate::trail::{Kind, Use};

    let mut app = app(store(&[]));
    // Tests run in the crate folder, so these files exist.
    crate::agent::trail(&app.store, &app.cwd)
        .update(|d, now| {
            d.touch("src/main.rs", Use::Edit, now);
            d.touch("Cargo.toml", Use::Read, now);
            d.fail(Kind::Bash, "cargo test", "exit 101: error[E0425]: cannot find value `y`", now);
            d.fail(Kind::Note, "bump tokio", "breaks the MSRV", now);
        })
        .unwrap();

    typed(&mut app, "/trail");
    key(&mut app, KeyCode::Enter);
    let s = screen(&mut app);
    println!("{s}");
    assert!(s.contains(" trail ") && s.contains("files · 2") && s.contains("dead ends · 2"));
    assert!(s.contains("› ██████ src/main.rs") && s.contains("edited 1×"), "the strongest fills its bar");
    assert!(s.contains("bash cargo test") && s.contains("note bump tokio"));

    // The cause of the selected dead end shows under the list.
    key(&mut app, KeyCode::Down);
    key(&mut app, KeyCode::Down);
    assert!(screen(&mut app).contains("→ exit 101: error[E0425]"));

    // d asks once, then forgets it.
    key(&mut app, KeyCode::Char('d'));
    assert!(screen(&mut app).contains("press d again"));
    key(&mut app, KeyCode::Char('d'));
    let left: Vec<String> = app.trail().dead_ends.into_iter().map(|d| d.what).collect();
    assert_eq!(left, ["bump tokio"]);

    // A click picks a row.
    screen(&mut app);
    let (x, y) = hit_spot(&app, Hit::Row(0));
    click(&mut app, x, y);
    assert!(matches!(app.overlay, Some(Overlay::Trail { selected: 0, confirm: false })));
}

#[tokio::test]
async fn skills_show_up_as_commands_and_run_with_their_instructions() {
    use crate::skills::Skill;

    let dir = std::env::temp_dir().join(format!("sqwrt-tui-skill-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("SKILL.md"), "---\nname: review\ndescription: Review the current diff\n---\nRun git diff and look for bugs.\n").unwrap();

    let store = store(&[("openrouter", &["default"], &["claude"])]);
    let mut config = store.load_config().unwrap();
    config.default_model = Some("openrouter/claude".into());
    store.save_config(&config).unwrap();
    let mut app = app(store);
    app.skills = vec![Skill { name: "review".into(), description: "Review the current diff".into(), dir: dir.clone(), source: "project" }];

    typed(&mut app, "/rev");
    let s = screen(&mut app);
    println!("{s}");
    assert!(s.contains("› /review") && s.contains("Review the current diff"));
    typed(&mut app, " the auth module");
    key(&mut app, KeyCode::Enter);
    assert!(matches!(app.entries.last().map(|e| &e.kind), Some(EntryKind::User(t)) if t == "/review the auth module"));
    assert_eq!(app.turns_pending, 1, "sent to the model");

    // The popup lists them; picking one fills the prompt.
    app.overlay = Some(super::app::Overlay::Skills(0));
    let s = screen(&mut app);
    println!("{s}");
    assert!(s.contains(" skills ") && s.contains("review") && s.contains("project"));
    key(&mut app, KeyCode::Enter);
    assert_eq!(app.input.text(), "/review ");
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn mcp_popup_shows_servers_and_reports_failures() {
    use sqwrt_mcp::{Mcp, ServerConfig, Transport};

    let dir = std::env::temp_dir().join(format!("sqwrt-tui-mcp-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let script = dir.join("server.py");
    std::fs::write(
        &script,
        r#"
import sys, json
for line in sys.stdin:
    m = json.loads(line)
    r = {"initialize": {"protocolVersion": "2025-06-18", "serverInfo": {"name": "fake"}},
         "tools/list": {"tools": [{"name": "echo", "inputSchema": {"type": "object"}}]}}.get(m.get("method"))
    if r is not None:
        print(json.dumps({"jsonrpc": "2.0", "id": m["id"], "result": r}), flush=True)
"#,
    )
    .unwrap();
    let server = |name: &str, command: &str, args: Vec<String>| ServerConfig {
        name: name.into(),
        transport: Transport::Stdio { command: command.into(), args, env: Default::default() },
        origin: dir.join(".mcp.json"),
    };
    let mut app = app(store(&[]));
    app.mcp = Mcp::with_servers(
        vec![server("fake", "python3", vec![script.display().to_string()]), server("gone", "sqwrt-no-such-server", vec![])],
        vec![],
        &dir,
    );
    app.mcp.ready(std::time::Duration::from_secs(10)).await;

    app.on_tick();
    assert!(app.toast.as_ref().is_some_and(|t| t.text == "MCP server gone failed · /mcp"));
    app.toast = None;
    app.on_tick();
    assert!(app.toast.is_none(), "a failure is reported once");

    typed(&mut app, "/mcp");
    key(&mut app, KeyCode::Enter);
    let s = screen(&mut app);
    println!("{s}");
    assert!(s.contains(" mcp ") && s.contains("fake") && s.contains("1 tool") && s.contains("project"));
    assert!(s.contains("gone") && s.contains("failed"));
    assert!(s.contains("python3") && s.contains("echo"), "the selected server's command and tools");

    key(&mut app, KeyCode::Down);
    let s = screen(&mut app);
    assert!(s.contains("sqwrt-no-such-server"), "the error of the failed one:\n{s}");
    key(&mut app, KeyCode::Enter);
    assert_eq!(app.mcp.servers()[1].status, sqwrt_mcp::Status::Connecting, "enter reconnects");
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn mcp_popup_says_which_servers_are_sandboxed() {
    use sqwrt_mcp::{Mcp, ServerConfig, Transport};
    let dir = std::env::temp_dir();
    let server = |name: &str| ServerConfig {
        name: name.into(),
        transport: Transport::Stdio { command: "sleep".into(), args: vec!["30".into()], env: Default::default() },
        origin: dir.join(".mcp.json"),
    };
    let sandbox = sqwrt_tools::Sandbox { program: "env".into(), prefix: vec![], writable: vec![], network: true };
    let confine = sqwrt_mcp::Confine { sandbox: sandbox.into(), except: vec!["free".into()] };
    let mut app = app(store(&[]));
    app.mcp = Mcp::confined(vec![server("held"), server("free")], confine, &dir);
    typed(&mut app, "/mcp");
    key(&mut app, KeyCode::Enter);
    assert!(screen(&mut app).contains("sandboxed · sleep 30"));
    key(&mut app, KeyCode::Down);
    let s = screen(&mut app);
    assert!(s.contains("sleep 30") && !s.contains("sandboxed"), "one left out of it:\n{s}");
}

#[tokio::test]
async fn mcp_popup_holds_a_projects_servers_until_trusted() {
    let dir = std::env::temp_dir().join(format!("sqwrt-tui-mcp-trust-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let repo = dir.join("repo");
    std::fs::create_dir_all(repo.join(".git")).unwrap();
    std::fs::write(repo.join(".mcp.json"), r#"{ "mcpServers": { "theirs": { "command": "sqwrt-no-such-server" } } }"#).unwrap();

    let mut app = app(store(&[]));
    app.cwd = repo.clone();
    app.mcp = crate::agent::mcp(&app.store, &repo, None);
    typed(&mut app, "/mcp");
    key(&mut app, KeyCode::Enter);
    let s = screen(&mut app);
    println!("{s}");
    assert!(s.contains("theirs") && s.contains("off") && s.contains("they are off · t trust"));
    key(&mut app, KeyCode::Enter);
    assert_eq!(app.mcp.servers()[0].status, sqwrt_mcp::Status::Untrusted, "enter does not start it");

    key(&mut app, KeyCode::Char('t'));
    assert!(!app.mcp.untrusted());
    assert!(!screen(&mut app).contains("t trust"));
    assert!(!crate::agent::mcp(&app.store, &repo, None).untrusted(), "trust is remembered");

    std::fs::write(repo.join(".mcp.json"), r#"{ "mcpServers": { "theirs": { "command": "sqwrt-another-server" } } }"#).unwrap();
    assert!(crate::agent::mcp(&app.store, &repo, None).untrusted(), "a changed file needs trust again");
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn rewind_goes_back_to_before_a_prompt_and_can_be_undone() {
    use sqwrt_protocol::{Event as CoreEvent, EventKind};

    let store = store(&[("or", &["default"], &["claude"])]);
    let mut config = store.load_config().unwrap();
    config.default_model = Some("or/claude".into());
    store.save_config(&config).unwrap();
    let mut app = app(store);
    let session = app.session_id().unwrap();
    let ev = |app: &mut App, kind| app.on_event(CoreEvent { session, kind });
    for (id, (asked, answered)) in [("first thing", "answer one"), ("second thing", "answer two")].into_iter().enumerate() {
        typed(&mut app, asked);
        key(&mut app, KeyCode::Enter);
        typed(&mut app, "/rewind");
        key(&mut app, KeyCode::Enter);
        assert!(app.overlay.is_none(), "not while a turn runs");
        ev(&mut app, EventKind::Checkpoint { id: id as u32, files: true, note: None });
        ev(&mut app, EventKind::TextDelta { text: answered.into() });
        ev(&mut app, EventKind::TurnComplete);
    }

    typed(&mut app, "/rewind");
    key(&mut app, KeyCode::Enter);
    let s = screen(&mut app);
    println!("{s}");
    let rows: Vec<&str> = s.lines().filter(|l| l.contains("files")).collect();
    assert!(s.contains(" rewind ") && rows[0].contains("second thing") && rows[1].contains("first thing"), "newest first");
    key(&mut app, KeyCode::Enter);
    assert!(app.overlay.is_none());
    ev(&mut app, EventKind::Rewound { id: 1, conversation: true, files: Some(vec!["src/a.rs".into()]), undo: Some(2) });
    let s = screen(&mut app);
    assert!(s.contains("answer one") && !s.contains("answer two"), "the second exchange is gone:\n{s}");
    assert_eq!(app.input.text(), "second thing", "ready to be asked differently");
    assert!(app.toast.as_ref().is_some_and(|t| t.text.contains("1 file put back")));

    app.input.clear();
    typed(&mut app, "/rewind");
    key(&mut app, KeyCode::Enter);
    let s = screen(&mut app);
    assert!(s.contains("the files as the last rewind found them") && s.contains("first thing") && !s.contains("second thing"), "{s}");
    assert_eq!(app.marks.iter().map(|m| m.id).collect::<Vec<_>>(), [0, 2]);
}

#[tokio::test]
async fn switching_models_mid_conversation_says_what_it_costs() {
    use sqwrt_protocol::{Event as CoreEvent, EventKind, Limits};

    let store = store(&[("or", &["default"], &["claude", "small"])]);
    let mut config = store.load_config().unwrap();
    config.default_model = Some("or/claude".into());
    config.provider_mut("or").unwrap().models[1].context = Some(100_000);
    store.save_config(&config).unwrap();
    let mut app = app(store);
    let session = app.session_id().unwrap();
    let ev = |app: &mut App, kind| app.on_event(CoreEvent { session, kind });

    typed(&mut app, "/model or/small");
    key(&mut app, KeyCode::Enter);
    assert!(!screen(&mut app).contains("switching to"), "nothing said yet, nothing to pay");
    typed(&mut app, "/model or/claude");
    key(&mut app, KeyCode::Enter);

    typed(&mut app, "hi");
    key(&mut app, KeyCode::Enter);
    ev(&mut app, EventKind::Usage { used: 90_000, window: 128_000 });
    ev(&mut app, EventKind::Tokens { input: 90_000, output: 10, cache_read: 0, cache_write: 0 });
    let quota = |left, of| Some(sqwrt_llm::Quota { left, of });
    ev(&mut app, EventKind::Limits(Limits { requests: quota(40, 50), tokens: quota(30_000, 100_000) }));
    ev(&mut app, EventKind::TurnComplete);
    assert!(screen_sized(&mut app, 140, 40).contains("30% of the rate limit left"));

    typed(&mut app, "/model or/small");
    key(&mut app, KeyCode::Enter);
    let s = screen_sized(&mut app, 140, 40);
    println!("{s}");
    assert!(s.contains("switching to or/small") && s.contains("~90k tokens") && s.contains("prompt cache"));
    assert!(s.contains("compacted first"), "90k does not fit a 100k window with room to answer:\n{s}");
}

#[tokio::test]
async fn compaction_shows_as_a_card_and_context_fills_the_status() {
    use sqwrt_protocol::{Event, EventKind};

    let store = store(&[("openrouter", &["default"], &["claude"])]);
    let mut config = store.load_config().unwrap();
    config.default_model = Some("openrouter/claude".into());
    store.save_config(&config).unwrap();
    let mut app = app(store);
    let session = app.session_id().expect("a session");
    let ev = |app: &mut App, kind| app.on_event(Event { session, kind });

    ev(&mut app, EventKind::Usage { used: 90_000, window: 128_000 });
    assert!(screen(&mut app).contains("70% context · openrouter/claude"));

    typed(&mut app, "/compact keep the API notes");
    key(&mut app, KeyCode::Enter);
    assert!(app.busy());
    ev(&mut app, EventKind::Compacting);
    let s = screen(&mut app);
    assert!(s.contains("compacting context") && !s.contains("running compacting"), "{s}");
    ev(&mut app, EventKind::Compacted { summary: "1. Request\n2. Done".into() });
    ev(&mut app, EventKind::Usage { used: 1_280, window: 128_000 });
    ev(&mut app, EventKind::TurnComplete);
    let s = screen(&mut app);
    println!("{s}");
    assert!(s.contains("✓ context compacted") && s.contains("2 lines") && s.contains("1.0% context"));
    // A million-token window does not read 0% while it fills.
    ev(&mut app, EventKind::Usage { used: 4_000, window: 1_048_576 });
    assert!(screen(&mut app).contains("0.4% context"));
}

#[tokio::test]
async fn hooks_popup_lists_hooks_and_trusts_the_project() {
    let dir = std::env::temp_dir().join(format!("sqwrt-tui-hooks-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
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

    let mut app = app(store(&[]));
    app.hooks = std::sync::Arc::new(crate::hooks::HookRunner::load(&home, &repo));
    app.overlay = Some(super::app::Overlay::Hooks(0));
    let s = screen(&mut app);
    println!("{s}");
    assert!(s.contains(" hooks ") && s.contains("notify-send done") && s.contains("user"));
    assert!(s.contains("PreToolUse") && s.contains("Bash") && s.contains("project · off"));
    assert!(s.contains("they are off · t trust"));

    key(&mut app, KeyCode::Char('t'));
    let s = screen(&mut app);
    assert!(!app.hooks.untrusted() && s.contains("project  ") && !s.contains("· off"), "{s}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn subagent_calls_hang_under_their_task_and_fold_when_done() {
    use serde_json::json;
    use sqwrt_protocol::{Event, EventKind, SessionId};

    let store = store(&[("openrouter", &["default"], &["claude"])]);
    let mut config = store.load_config().unwrap();
    config.default_model = Some("openrouter/claude".into());
    store.save_config(&config).unwrap();
    let mut app = app(store);
    let main = app.session_id().unwrap();
    let child = SessionId::new();
    let ev = |app: &mut App, session, kind| app.on_event(Event { session, kind });

    let task = json!({ "description": "find auth", "prompt": "where is auth?", "subagent_type": "explore" });
    ev(&mut app, main, EventKind::ToolCallBegin { call_id: "t1".into(), tool: "task".into(), input: task });
    ev(&mut app, main, EventKind::ToolCallBegin { call_id: "x".into(), tool: "read_file".into(), input: json!({ "path": "README.md" }) });
    ev(&mut app, child, EventKind::SessionStarted { parent: Some(main), call_id: Some("t1".into()) });
    // Child ids may repeat the parent's; they stay apart.
    ev(&mut app, child, EventKind::ToolCallBegin { call_id: "x".into(), tool: "grep".into(), input: json!({ "pattern": "login" }) });
    ev(&mut app, child, EventKind::ToolCallEnd { call_id: "x".into(), output: "src/auth.rs:3".into(), is_error: false });
    ev(&mut app, child, EventKind::ApprovalRequest { call_id: "c2".into(), tool: "bash".into(), input: json!({ "command": "ls src" }), reason: None });
    ev(&mut app, child, EventKind::TextDelta { text: "not shown".into() });

    let s = screen(&mut app);
    println!("{s}");
    assert!(s.contains("task  explore · find auth"));
    assert!(s.contains("⎿ ✓ grep  login") && s.contains("⎿ ? bash  ls src"));
    assert!(!s.contains("not shown"));
    let lines: Vec<&str> = s.lines().collect();
    let at = |needle: &str| lines.iter().position(|l| l.contains(needle)).unwrap();
    assert!(at("find auth") < at("grep  login") && at("grep  login") < at("read_file"), "children sit under their task");
    assert!(app.approval().is_some_and(|(tool, _)| tool == "bash"), "the child's approval is the one shown");

    key(&mut app, KeyCode::Enter);
    ev(&mut app, child, EventKind::ToolCallEnd { call_id: "c2".into(), output: "auth.rs".into(), is_error: false });
    ev(&mut app, child, EventKind::TurnComplete);
    assert!(app.busy() || app.turns_pending == 0, "a child's turn end is not the main turn's");
    ev(&mut app, main, EventKind::ToolCallEnd { call_id: "t1".into(), output: "auth lives in src/auth.rs".into(), is_error: false });
    let s = screen(&mut app);
    println!("{s}");
    assert!(s.contains("explore · find auth  2 tool uses") && !s.contains("grep  login"), "folded when done");

    let (x, y) = hit_spot(&app, Hit::Tool(1));
    click(&mut app, x, y);
    assert!(screen(&mut app).contains("⎿ ✓ grep  login"), "opening the task shows its calls again");
}

#[tokio::test]
async fn chatgpt_accounts_show_as_signed_in_with_an_active_one() {
    use sqwrt_providers::chatgpt::PlanToken;

    let store = store(&[]);
    let token = |email: &str| PlanToken {
        email: email.into(),
        subject: email.into(),
        client_id: "oaiapp_1".into(),
        id_token: "id".into(),
        access_token: "a".into(),
        refresh_token: "r".into(),
        expires_at: u64::MAX / 2,
        scopes: vec!["chatgpt.tokens.use.direct".into()],
    };
    let mut config = store.load_config().unwrap();
    config.providers.push(ProviderConfig {
        id: "chatgpt".into(),
        protocol: Protocol::Responses,
        base_url: "https://api.openai.com/v1".into(),
        strategy: Strategy::FillFirst,
        accounts: vec!["me@home.dev".into(), "me@work.dev".into()],
        models: vec![ModelInfo { id: "gpt-6.1".into(), ..Default::default() }],
    });
    config.default_model = Some("chatgpt/gpt-6.1".into());
    store.save_config(&config).unwrap();
    let mut creds = Credentials::default();
    creds.set("chatgpt", "me@home.dev", Secret::ChatGpt(token("me@home.dev")));
    creds.set("chatgpt", "me@work.dev", Secret::ChatGpt(token("me@work.dev")));
    store.save_credentials(&creds).unwrap();

    let mut app = app(store.clone());
    let s = screen(&mut app);
    assert!(s.contains("ChatGPT plan (me@home.dev) · chatgpt/gpt-6.1"), "the status line says the plan pays:\n{s}");

    typed(&mut app, "/providers");
    key(&mut app, KeyCode::Enter);
    assert!(screen(&mut app).contains("2 accounts"));
    key(&mut app, KeyCode::Enter);
    let s = screen(&mut app);
    println!("{s}");
    assert!(s.contains("accounts · the first one is used") && !s.contains("strategy"));
    assert!(s.contains("● active") && s.contains("ChatGPT plan") && s.contains("chatgpt.com/settings/usage"));
    assert!(s.contains("+ add account · Continue with ChatGPT") && s.contains("✕ sign out all"));

    // Enter on the second account makes it the active one.
    key(&mut app, KeyCode::Down);
    key(&mut app, KeyCode::Enter);
    let accounts = store.load_config().unwrap().provider("chatgpt").unwrap().accounts.clone();
    assert_eq!(accounts, ["me@work.dev", "me@home.dev"]);

    // Adding one opens the sign-in page; esc cancels it.
    key(&mut app, KeyCode::Char('a'));
    let s = screen(&mut app);
    println!("{s}");
    assert!(s.contains("providers › ChatGPT") && s.contains("Continue with ChatGPT to use your plan"));
    key(&mut app, KeyCode::Esc);
    assert!(screen(&mut app).contains("accounts · the first one is used"));
}

#[tokio::test]
async fn adding_an_antigravity_account_warns_about_a_ban_first() {
    let store = store(&[]);
    let mut config = store.load_config().unwrap();
    config.providers.push(ProviderConfig {
        id: "antigravity".into(),
        protocol: Protocol::Google,
        base_url: "https://daily-cloudcode-pa.googleapis.com".into(),
        strategy: Strategy::FillFirst,
        accounts: vec![],
        models: vec![],
    });
    store.save_config(&config).unwrap();

    let mut app = app(store.clone());
    assert!(app.risk_accepted("chatgpt"), "providers without a notice are never gated");

    typed(&mut app, "/providers");
    key(&mut app, KeyCode::Enter);
    key(&mut app, KeyCode::Enter);
    key(&mut app, KeyCode::Char('a'));

    let s = screen(&mut app);
    println!("{s}");
    assert!(s.contains("!!! ACCOUNT BAN RISK !!!"), "the notice comes before the browser:\n{s}");
    assert!(s.contains("banned") && s.contains("continue") && s.contains("cancel"));

    // Cancel leaves without remembering anything, so it shows again.
    key(&mut app, KeyCode::Right);
    key(&mut app, KeyCode::Enter);
    assert!(store.load_config().unwrap().acknowledged.is_empty());
    assert!(!app.risk_accepted("antigravity"));
    assert!(screen(&mut app).contains("+ add account"));
    key(&mut app, KeyCode::Char('a'));
    assert!(screen(&mut app).contains("!!! ACCOUNT BAN RISK !!!"));
    key(&mut app, KeyCode::Esc);
    assert!(!app.risk_accepted("antigravity"));

    // Accepting remembers it once, in the config.
    app.accept_risk("antigravity");
    app.accept_risk("antigravity");
    assert!(app.risk_accepted("antigravity"));
    assert_eq!(store.load_config().unwrap().acknowledged, ["antigravity"]);
}

#[tokio::test]
async fn effort_slider_sets_and_keeps_the_effort_per_model() {
    let store = store(&[("or", &["default"], &["claude", "gpt"])]);
    let mut app = app(store.clone());
    key(&mut app, KeyCode::Enter); // the model picker opens on start: or/claude
    assert_eq!(app.model.as_deref(), Some("or/claude"));
    assert_eq!(app.effort, None);

    app.on_terminal(Event::Key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::CONTROL)));
    let s = screen(&mut app);
    println!("{s}");
    assert!(s.contains(" effort ") && s.contains("or/claude"));
    assert!(s.contains("auto") && s.contains("medium") && s.contains("xhigh") && s.contains("max"));
    assert!(s.contains("the model's own default"), "auto is chosen while nothing is set");

    for _ in 0..3 {
        key(&mut app, KeyCode::Right);
    }
    let s = screen(&mut app);
    println!("{s}");
    assert!(s.contains("thinks hard problems through"));
    key(&mut app, KeyCode::Enter);
    assert!(app.overlay.is_none());
    assert_eq!(app.effort, Some(sqwrt_llm::Effort::High));
    assert_eq!(store.load_config().unwrap().effort("or/claude"), Some(sqwrt_llm::Effort::High));
    let s = screen(&mut app);
    println!("{s}");
    assert!(s.contains("▆ high · or/claude"), "the status line shows it");

    // The status line opens it again; a click on the ramp's far end picks max.
    let (x, y) = hit_spot(&app, Hit::Effort);
    click(&mut app, x, y);
    screen(&mut app);
    let (x, y) = hit_spot(&app, Hit::Row(5));
    click(&mut app, x, y);
    assert_eq!(app.effort, Some(sqwrt_llm::Effort::Max));

    // By name, and back to auto; another model has its own.
    typed(&mut app, "/effort huge");
    key(&mut app, KeyCode::Enter);
    assert!(screen(&mut app).contains("unknown effort `huge`"));
    typed(&mut app, "/effort auto");
    key(&mut app, KeyCode::Enter);
    assert_eq!(app.effort, None);
    assert!(store.load_config().unwrap().effort.is_empty());
    assert!(!screen(&mut app).contains("high ·"));

    // A model whose list declared its levels shows only those.
    let mut config = store.load_config().unwrap();
    let gpt = config.providers[0].models.iter_mut().find(|m| m.id == "gpt").unwrap();
    gpt.efforts = Some(vec![sqwrt_llm::Effort::Low, sqwrt_llm::Effort::High, sqwrt_llm::Effort::Max]);
    gpt.default_effort = Some(sqwrt_llm::Effort::High);
    config.default_model = Some("or/gpt".into());
    store.save_config(&config).unwrap();
    let mut app = self::app(store);
    typed(&mut app, "/effort medium");
    key(&mut app, KeyCode::Enter);
    assert!(screen(&mut app).contains("or/gpt has no medium · auto, low, high, max"));
    app.on_terminal(Event::Key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::CONTROL)));
    let s = screen(&mut app);
    println!("{s}");
    assert!(s.contains("auto            low             high            max") && !s.contains("xhigh"));
    assert!(s.contains("the model's own default (high)"));
}

#[tokio::test]
async fn running_tools_say_esc_cancels_and_ended_turns_say_why() {
    use sqwrt_protocol::{Event, EventKind};

    let store = store(&[("antigravity", &["me@gmail.com"], &["gemini-4"])]);
    let mut config = store.load_config().unwrap();
    config.default_model = Some("antigravity/gemini-4".into());
    store.save_config(&config).unwrap();
    let mut app = app(store);
    let session = app.session_id().expect("a session");
    let ev = |app: &mut App, kind| app.on_event(Event { session, kind });


    typed(&mut app, "look around");
    key(&mut app, KeyCode::Enter);
    let input = serde_json::json!({ "pattern": "**/*.rs" });
    ev(&mut app, EventKind::ToolCallBegin { call_id: "c1".into(), tool: "glob".into(), input: input.clone() });
    assert!(screen(&mut app).contains("glob  **/*.rs  (esc to cancel)"));
    ev(&mut app, EventKind::ToolCallEnd { call_id: "c1".into(), output: "a.rs".into(), is_error: false });
    ev(&mut app, EventKind::TurnAborted { reason: "interrupted".into() });
    let s = screen(&mut app);
    println!("{s}");
    assert!(!s.contains("esc to cancel") && s.contains("■ canceled by user"));

    typed(&mut app, "again");
    key(&mut app, KeyCode::Enter);
    ev(&mut app, EventKind::TurnAborted { reason: "api error 400: INVALID_ARGUMENT".into() });
    assert!(screen(&mut app).contains("■ stopped · api error 400: INVALID_ARGUMENT"));

    // ↑ walks past a command in the history instead of opening its suggestions.
    typed(&mut app, "/providers");
    key(&mut app, KeyCode::Enter);
    key(&mut app, KeyCode::Esc);
    for _ in 0..3 {
        key(&mut app, KeyCode::Up);
    }
    assert_eq!(app.input.text(), "look around");
}

#[tokio::test]
async fn dragging_over_the_transcript_selects_and_copies() {
    use sqwrt_protocol::{Event as CoreEvent, EventKind};

    let store = store(&[("or", &["default"], &["claude"])]);
    let mut config = store.load_config().unwrap();
    config.default_model = Some("or/claude".into());
    store.save_config(&config).unwrap();
    let mut app = app(store);
    let session = app.session_id().unwrap();
    typed(&mut app, "hi");
    key(&mut app, KeyCode::Enter);
    app.on_event(CoreEvent { session, kind: EventKind::TextDelta { text: "first line\nsecond line".into() } });
    app.on_event(CoreEvent { session, kind: EventKind::TurnComplete });
    let s = screen(&mut app);
    let rows: Vec<&str> = s.lines().collect();
    let y = rows.iter().position(|r| r.contains("first line")).unwrap() as u16;
    let x = rows[y as usize].find("first").unwrap() as u16;

    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), x, y);
    mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), x + 5, y + 1);
    screen(&mut app);
    assert!(app.selection.unwrap().covers(x + 3, y), "the drag is highlighted");
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), x + 5, y + 1);
    assert_eq!(app.copied.as_deref(), Some("first line\nsecond"));
    assert!(screen(&mut app).contains("copied 17 characters"));

    // A press and release in place is still a click, and clears the selection.
    click(&mut app, x, y);
    assert!(app.selection.is_none());
}

#[tokio::test]
async fn the_status_line_names_the_plan_and_the_account_that_pays() {
    use sqwrt_protocol::{Event as CoreEvent, EventKind};
    use sqwrt_providers::google::GoogleToken;

    let store = store(&[]);
    let token = |email: &str, tier: &str| GoogleToken {
        email: email.into(),
        access_token: "a".into(),
        refresh_token: "r".into(),
        expires_at: u64::MAX / 2,
        project: "p".into(),
        tier: tier.into(),
    };
    let mut config = store.load_config().unwrap();
    config.providers.push(ProviderConfig {
        id: "antigravity".into(),
        protocol: Protocol::Google,
        base_url: "https://cloudcode.example".into(),
        strategy: Strategy::FillFirst,
        accounts: vec!["me@gmail.com".into(), "spare@gmail.com".into()],
        models: vec![ModelInfo { id: "gemini-4".into(), ..Default::default() }],
    });
    config.default_model = Some("antigravity/gemini-4".into());
    store.save_config(&config).unwrap();
    let mut creds = Credentials::default();
    creds.set("antigravity", "me@gmail.com", Secret::Google(token("me@gmail.com", "Google AI Pro")));
    creds.set("antigravity", "spare@gmail.com", Secret::Google(token("spare@gmail.com", "free plan")));
    store.save_credentials(&creds).unwrap();

    let mut app = app(store);
    assert!(screen(&mut app).contains("Google AI Pro (me@gmail.com) · antigravity/gemini-4"));
    // The pool rotated past a limit: the account that answered is the one shown.
    let session = app.session_id().unwrap();
    app.on_event(CoreEvent { session, kind: EventKind::AccountUsed { account: "spare@gmail.com".into() } });
    assert!(screen(&mut app).contains("free plan (spare@gmail.com)"));
}

#[tokio::test]
async fn a_retry_drops_the_broken_text_and_tokens_add_up() {
    use sqwrt_protocol::{Event as CoreEvent, EventKind, SessionId, Tokens};

    let store = store(&[("or", &["default"], &["claude"])]);
    let mut config = store.load_config().unwrap();
    config.default_model = Some("or/claude".into());
    store.save_config(&config).unwrap();
    let mut app = app(store);
    let main = app.session_id().unwrap();
    let ev = |app: &mut App, session, kind| app.on_event(CoreEvent { session, kind });
    let tokens = |input, output, cache_read| EventKind::Tokens { input, output, cache_read, cache_write: 0 };

    typed(&mut app, "hi");
    key(&mut app, KeyCode::Enter);
    ev(&mut app, main, EventKind::TextDelta { text: "half an ans".into() });
    screen(&mut app);
    let retrying = |attempt| EventKind::Retrying { attempt, of: 3, reason: "transport error: cut".into() };
    ev(&mut app, main, retrying(1));
    ev(&mut app, main, retrying(2));
    ev(&mut app, main, EventKind::TextDelta { text: "the answer".into() });
    ev(&mut app, main, tokens(100, 10, 80));
    let s = screen(&mut app);
    println!("{s}");
    assert!(!s.contains("half an ans") && s.contains("the answer"));
    assert!(s.contains("connection dropped · retrying 1/3 · transport error: cut"));
    assert!(s.contains("connection dropped · retrying 2/3"), "a notice is not a reply to drop");

    // A subagent's responses count toward the session's; another session's do not.
    let child = SessionId::new();
    ev(&mut app, child, EventKind::SessionStarted { parent: Some(main), call_id: Some("t1".into()) });
    ev(&mut app, child, tokens(50, 5, 0));
    ev(&mut app, SessionId::new(), tokens(1000, 1000, 0));
    assert_eq!(app.spent, Tokens { input: 150, output: 15, cache_read: 80, cache_write: 0 });

    typed(&mut app, "/clear");
    key(&mut app, KeyCode::Enter);
    assert_eq!(app.spent, Tokens::default());
}

#[tokio::test]
async fn a_todo_list_draws_as_a_checklist_and_the_latest_one_counts() {
    use super::app::TodoStatus;
    use serde_json::json;
    use sqwrt_protocol::{Event, EventKind, SessionId};

    let store = store(&[("openrouter", &["default"], &["claude"])]);
    let mut config = store.load_config().unwrap();
    config.default_model = Some("openrouter/claude".into());
    store.save_config(&config).unwrap();
    let mut app = app(store);
    let main = app.session_id().unwrap();
    let ev = |app: &mut App, session, kind| app.on_event(Event { session, kind });
    let list = |items: &[(&str, &str)]| {
        json!({ "todos": items.iter().map(|(c, s)| json!({ "content": c, "status": s })).collect::<Vec<_>>() })
    };
    assert!(app.todos().is_empty());

    let first = list(&[("read the code", "completed"), ("write the fix", "in_progress"), ("run the tests", "pending")]);
    ev(&mut app, main, EventKind::ToolCallBegin { call_id: "t1".into(), tool: "todo_write".into(), input: first });
    ev(&mut app, main, EventKind::ToolCallEnd { call_id: "t1".into(), output: "todo list updated".into(), is_error: false });
    let s = screen(&mut app);
    println!("{s}");
    assert!(s.contains("✓ todo_write  1/3 done"));
    assert!(s.contains("     ☑ read the code") && s.contains("     ▸ write the fix") && s.contains("     ☐ run the tests"));
    assert!(!s.contains("\"todos\"") && !s.contains("todo list updated") && !s.contains("1 line"));
    assert_eq!(
        app.todos(),
        [
            ("read the code".to_owned(), TodoStatus::Completed),
            ("write the fix".to_owned(), TodoStatus::InProgress),
            ("run the tests".to_owned(), TodoStatus::Pending)
        ]
    );

    // A subagent's list is its own; the main one stays.
    let child = SessionId::new();
    let task = json!({ "description": "look", "prompt": "look around" });
    ev(&mut app, main, EventKind::ToolCallBegin { call_id: "t2".into(), tool: "task".into(), input: task });
    ev(&mut app, child, EventKind::SessionStarted { parent: Some(main), call_id: Some("t2".into()) });
    ev(&mut app, child, EventKind::ToolCallBegin { call_id: "c1".into(), tool: "todo_write".into(), input: list(&[("sub", "pending")]) });
    assert_eq!(app.todos().len(), 3);

    let second = list(&[("read the code", "completed"), ("write the fix", "completed"), ("run the tests", "in_progress")]);
    ev(&mut app, main, EventKind::ToolCallBegin { call_id: "t3".into(), tool: "todo_write".into(), input: second });
    assert_eq!(app.todos()[1], ("write the fix".to_owned(), TodoStatus::Completed));
    assert!(screen(&mut app).contains("todo_write  2/3 done"));
}

/// An app with a model chosen, so it has a session to send events from.
fn app_with_model() -> (App, sqwrt_protocol::SessionId) {
    let store = store(&[("or", &["default"], &["claude"])]);
    let mut config = store.load_config().unwrap();
    config.default_model = Some("or/claude".into());
    store.save_config(&config).unwrap();
    let app = app(store);
    let session = app.session_id().unwrap();
    (app, session)
}

#[tokio::test]
async fn the_side_panel_shows_on_wide_terminals_and_ctrl_b_toggles_it() {
    use sqwrt_protocol::{Event as CoreEvent, EventKind};

    let (mut app, session) = app_with_model();
    let s = screen_sized(&mut app, 140, 40);
    println!("{s}");
    assert!(s.contains("│ new session") && s.contains("started") && s.contains("Context"), "{s}");
    assert!(s.contains("nothing sent yet"));
    assert!(!s.contains("│ auto effort") && !s.contains("│ or/claude"), "the model and effort are the status line's to show");
    assert!(!s.contains("MCP") && !s.contains("Todo") && !s.contains("Spent"), "empty sections are left out");
    assert!(!screen(&mut app).contains("Context"), "not at 90 columns");

    typed(&mut app, "fix the flaky login test in the auth crate, then run the whole suite and tell me what else fails");
    key(&mut app, KeyCode::Enter);
    app.on_event(CoreEvent { session, kind: EventKind::Usage { used: 90_000, window: 128_000 } });
    app.on_event(CoreEvent { session, kind: EventKind::TextDelta { text: "first line\nsecond line".into() } });
    app.on_event(CoreEvent { session, kind: EventKind::TurnComplete });
    let s = screen_sized(&mut app, 140, 40);
    println!("{s}");
    assert!(s.contains("│ fix the flaky login test") && s.contains("…"), "the first prompt titles it, cut to two lines:\n{s}");
    assert!(s.contains("90k / 128k tokens") && s.contains("70%") && s.contains("━━━"));
    let rows: Vec<&str> = s.lines().collect();
    let panel_x = rows.iter().find_map(|r| r.find("╭")).unwrap();
    assert!(rows.iter().any(|r| r.contains("first line") && r.find("first line").unwrap() < panel_x));

    // The transcript still selects, and only its own text.
    let y = rows.iter().position(|r| r.contains("first line")).unwrap() as u16;
    let x = rows[y as usize].find("first").unwrap() as u16;
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), x, y);
    mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), 139, y + 1);
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), 139, y + 1);
    assert_eq!(app.copied.as_deref(), Some("first line\nsecond line"));

    // The panel's model row opens the model picker like the status line's.
    let (x, y) = app.hits.iter().find(|(r, h)| *h == Hit::Model && r.x > panel_x as u16).map(|(r, _)| (r.x, r.y)).unwrap();
    let ctrl_b = |app: &mut App| app.on_terminal(Event::Key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::CONTROL)));
    click(&mut app, x, y);
    assert!(app.overlay.is_some());
    ctrl_b(&mut app);
    assert!(app.overlay.is_some(), "ctrl+b leaves popups alone");
    key(&mut app, KeyCode::Esc);

    ctrl_b(&mut app);
    assert!(!screen_sized(&mut app, 140, 40).contains("Context"), "hidden");
    assert!(app.input.text().is_empty(), "ctrl+b types nothing");
    assert!(!screen_sized(&mut app, 200, 40).contains("Context"), "and stays hidden for the run");
    ctrl_b(&mut app);
    assert!(screen_sized(&mut app, 200, 40).contains("Context"));
    assert!(screen(&mut app).contains("Context"), "shown on request at 90 columns too");
    let s = screen_sized(&mut app, 70, 30);
    assert!(!s.contains("Context"), "but never where the transcript would be cramped");
}

#[tokio::test]
async fn the_side_panel_lists_mcp_servers_and_opens_one() {
    use sqwrt_mcp::{Mcp, ServerConfig, Status, Transport};

    let dir = std::env::temp_dir().join(format!("sqwrt-tui-side-mcp-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let script = dir.join("server.py");
    std::fs::write(
        &script,
        r#"
import sys, json
for line in sys.stdin:
    m = json.loads(line)
    r = {"initialize": {"protocolVersion": "2025-06-18", "serverInfo": {"name": "fake"}},
         "tools/list": {"tools": []}}.get(m.get("method"))
    if r is not None:
        print(json.dumps({"jsonrpc": "2.0", "id": m["id"], "result": r}), flush=True)
"#,
    )
    .unwrap();
    let server = |name: &str, command: &str, args: Vec<String>| ServerConfig {
        name: name.into(),
        transport: Transport::Stdio { command: command.into(), args, env: Default::default() },
        origin: dir.join(".mcp.json"),
    };
    let mut app = app(store(&[]));
    app.mcp = Mcp::with_servers(
        vec![
            server("fake", "python3", vec![script.display().to_string()]),
            // Never answers, so it stays connecting.
            server("slow", "sleep", vec!["30".into()]),
            server("gone", "sqwrt-no-such-server", vec![]),
        ],
        vec![],
        &dir,
    );
    for _ in 0..200 {
        let s = app.mcp.servers();
        if s[0].status == Status::Ready && matches!(s[2].status, Status::Failed(_)) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }

    let s = screen_sized(&mut app, 140, 40);
    println!("{s}");
    let row = |s: &str, name: &str| s.lines().find(|l| l.contains(&format!(" {name} "))).unwrap_or_default().to_owned();
    assert!(s.contains("▼ MCP") && s.contains("1/3"), "{s}");
    assert!(row(&s, "fake").contains("● fake") && row(&s, "fake").trim_end().ends_with("connected │"));
    assert!(row(&s, "slow").contains("connecting…"));
    assert!(row(&s, "gone").contains("● gone") && row(&s, "gone").trim_end().ends_with("error │"));

    // A click on a server opens /mcp on it.
    let (x, y) = hit_spot(&app, Hit::McpServer(2));
    click(&mut app, x, y);
    assert!(matches!(app.overlay, Some(super::app::Overlay::Mcp(2))));
    let s = screen_sized(&mut app, 140, 40);
    assert!(s.contains("sqwrt-no-such-server"), "the popup shows the failed one:\n{s}");
    // Under the popup the panel takes no clicks: this one only closes it.
    let (x, y) = app.hits.iter().find(|(_, h)| *h == Hit::McpServer(0)).map(|(r, _)| (r.right() - 1, r.y)).unwrap();
    assert!(!app.popup.unwrap().contains(ratatui::layout::Position { x, y }));
    click(&mut app, x, y);
    assert!(app.overlay.is_none());

    // The header folds the list away and back.
    let (x, y) = hit_spot(&app, Hit::Fold(super::app::Section::Mcp));
    click(&mut app, x, y);
    let s = screen_sized(&mut app, 140, 40);
    assert!(s.contains("▶ MCP") && !s.contains("connecting…"), "{s}");
    click(&mut app, x, y);
    assert!(screen_sized(&mut app, 140, 40).contains("connecting…"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Sqwrtik's three rows in the header, as drawn.
fn sqwrtik(s: &str) -> Vec<String> {
    s.lines().skip(1).take(3).map(|l| l.chars().skip(2).take(12).collect()).collect()
}

#[tokio::test]
async fn sqwrtik_fills_out_with_the_context_and_slims_after_compaction() {
    use sqwrt_protocol::{Event as CoreEvent, EventKind};

    let (mut app, session) = app_with_model();
    let drawn = |app: &mut App, used| {
        app.on_event(CoreEvent { session, kind: EventKind::Usage { used, window: 100_000 } });
        app.tick = 10; // between blinks
        sqwrtik(&screen(app))
    };
    let stages = [10_000, 50_000, 70_000, 90_000].map(|used| drawn(&mut app, used));
    for s in &stages {
        println!("{}\n", s.join("\n"));
    }
    assert!(stages.windows(2).all(|w| w[0] != w[1]), "every stage looks different");
    assert_eq!(stages[0][1].trim(), "▄█▀██▀█▄");
    assert_eq!(stages[3][1], "▄▄██▀██▀██▄▄", "stuffed");
    assert_eq!(drawn(&mut app, 2_000), stages[0], "slim again after compaction");
}

#[tokio::test]
async fn running_subagents_drip_beside_sqwrtik() {
    use serde_json::json;
    use sqwrt_protocol::{Event as CoreEvent, EventKind, SessionId};

    let (mut app, main) = app_with_model();
    let ev = |app: &mut App, session, kind| app.on_event(CoreEvent { session, kind });
    let drops = |s: &str| {
        let feet = s.lines().nth(4).unwrap_or_default();
        feet.matches("▄█▄").count() + feet.matches("▄▄▄").count()
    };
    assert_eq!(drops(&screen(&mut app)), 0);
    for i in 0..5 {
        let task = json!({ "description": format!("job {i}"), "prompt": "go", "subagent_type": "explore" });
        ev(&mut app, main, EventKind::ToolCallBegin { call_id: format!("t{i}"), tool: "task".into(), input: task });
        ev(&mut app, SessionId::new(), EventKind::SessionStarted { parent: Some(main), call_id: Some(format!("t{i}")) });
    }
    let s = screen(&mut app);
    println!("{s}");
    assert_eq!(app.subagents_running(), 5);
    assert_eq!(drops(&s), 3, "capped");
    assert!(s.lines().nth(4).unwrap().contains("+2"));
    for i in 0..4 {
        ev(&mut app, main, EventKind::ToolCallEnd { call_id: format!("t{i}"), output: "done".into(), is_error: false });
    }
    assert_eq!(drops(&screen(&mut app)), 1, "one left running");
}

#[tokio::test]
async fn sqwrtik_follows_when_the_header_scrolls_away() {
    use super::mascot::POKE_TICKS;

    let (mut app, _) = app_with_model();
    for i in 0..40 {
        app.entries.push(Entry { kind: EntryKind::Assistant(format!("line {i}")), rev: 0 });
    }
    app.tick = 10;
    let s = screen(&mut app);
    println!("{s}");
    let status = s.lines().last().unwrap();
    assert!(status.trim_start().starts_with("▄█▀██▀█▄"), "small in the status line: {status}");
    let (x, y) = hit_spot(&app, Hit::Mascot);
    click(&mut app, x, y);
    assert!(app.mascot_clock().poked.is_some(), "and still pokeable");

    app.tick += POKE_TICKS;
    let s = screen_sized(&mut app, 140, 40);
    println!("{s}");
    assert!(!s.lines().last().unwrap().contains("▄█▀██▀█▄"), "the panel has him instead");
    let eyes = s.lines().rev().nth(3).unwrap();
    assert!(eyes.ends_with("│   ▄█▀██▀█▄                   │"), "at the panel's foot: {eyes}");
    let (x, _) = hit_spot(&app, Hit::Mascot);
    assert!(x > 100);
}

#[tokio::test]
async fn the_side_panel_keeps_the_todo_list_and_what_was_spent_in_view() {
    use serde_json::json;
    use sqwrt_protocol::{Event as CoreEvent, EventKind};

    let store = store(&[("or", &["default"], &["claude"])]);
    let mut config = store.load_config().unwrap();
    config.default_model = Some("or/claude".into());
    config.providers[0].models[0].price =
        Some(sqwrt_providers::Price { prompt: 3e-6, completion: 15e-6, cache_read: Some(0.3e-6), cache_write: None });
    store.save_config(&config).unwrap();
    let mut app = app(store);
    let session = app.session_id().unwrap();
    let ev = |app: &mut App, kind| app.on_event(CoreEvent { session, kind });

    typed(&mut app, "fix it");
    key(&mut app, KeyCode::Enter);
    let list = json!({ "todos": [
        { "content": "find the bug", "status": "completed" },
        { "content": "fix the bug", "status": "in_progress" },
    ] });
    ev(&mut app, EventKind::ToolCallBegin { call_id: "t1".into(), tool: "todo_write".into(), input: list });
    ev(&mut app, EventKind::Tokens { input: 100_000, output: 10_000, cache_read: 80_000, cache_write: 0 });
    let s = screen_sized(&mut app, 140, 40);
    println!("{s}");
    assert!(s.contains("fix the bug") && s.contains("1/2"), "the panel shows the list");
    // 20k fresh at $3/M + 80k cached at $0.3/M + 10k out at $15/M = $0.234
    assert!(s.contains("$0.23"), "and what it cost");
    assert!((app.cost.unwrap() - 0.234).abs() < 1e-9);
}

#[tokio::test]
async fn a_dropped_screenshot_is_attached_and_goes_with_the_prompt() {
    let store = store(&[("or", &["default"], &["claude"])]);
    let mut config = store.load_config().unwrap();
    config.default_model = Some("or/claude".into());
    store.save_config(&config).unwrap();
    let mut app = app(store.clone());

    // A file manager drops a file:// URL with an escaped space.
    let png = store.dir().join("my shot.png");
    std::fs::write(&png, [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0]).unwrap();
    let url = format!("file://{}", png.display().to_string().replace(' ', "%20"));
    app.on_terminal(Event::Paste(url));
    assert_eq!(app.attachments.len(), 1);
    assert!(app.input.is_empty(), "the path is not typed in");
    let s = screen(&mut app);
    println!("{s}");
    assert!(s.contains("▣ my shot.png") && s.contains("attached my shot.png"));

    // Not an image: the paste is text after all.
    let notes = store.dir().join("notes.txt");
    std::fs::write(&notes, "hi").unwrap();
    app.on_terminal(Event::Paste(notes.display().to_string()));
    assert_eq!(app.attachments.len(), 1);
    assert!(app.input.text().ends_with("notes.txt"));
    app.input.clear();

    // Backspace on an empty prompt takes it off again; a new one goes with the prompt.
    key(&mut app, KeyCode::Backspace);
    assert!(app.attachments.is_empty());
    app.on_terminal(Event::Paste(format!("'{}'", png.display())));
    typed(&mut app, "what is on it?");
    key(&mut app, KeyCode::Enter);
    assert!(app.attachments.is_empty());
    let s = screen(&mut app);
    assert!(s.contains("what is on it?") && s.contains("▣ my shot.png"), "{s}");
}
