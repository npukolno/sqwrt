//! Whole-screen checks: drive the app with real terminal events and look at
//! what the view draws.

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use sqwrt_providers::{Config, Credentials, ModelInfo, Protocol, ProviderConfig, Secret, Store, Strategy};
use tokio::sync::mpsc::unbounded_channel;

use super::app::{App, Bg, Entry, EntryKind, Hit, Overlay, ToolState};
use super::screen::{Kind, Screen, Tab};
use super::view;

mod snapshots;

fn store(providers: &[(&str, &[&str], &[&str])]) -> Store {
    store_at(std::env::temp_dir().join(format!("sqwrt-tui-test-{}-{}", std::process::id(), rand_suffix())), providers)
}

fn store_at(dir: std::path::PathBuf, providers: &[(&str, &[&str], &[&str])]) -> Store {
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

/// A store with `providers` whose default model is `model`, so a session
/// starts with the app.
fn store_using(providers: &[(&str, &[&str], &[&str])], model: &str) -> Store {
    let store = store(providers);
    let mut config = store.load_config().unwrap();
    config.default_model = Some(model.into());
    store.save_config(&config).unwrap();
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
    app.agents = Default::default();
    app.branch = None;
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

/// The open screen's tab and the row it is on.
fn on_screen(app: &App) -> Option<(Tab, usize)> {
    match &app.overlay {
        Some(Overlay::Screen(s)) => Some((s.current(), s.list().selected)),
        _ => None,
    }
}

/// A bash call that waits for the user's answer.
fn asks(app: &mut App, command: &str) {
    let kind = EntryKind::card("c1", "bash", serde_json::json!({ "command": command }), ToolState::AwaitingApproval, None);
    app.entries.push(Entry { kind, rev: 0 });
}

fn hit_spot(app: &App, want: Hit) -> (u16, u16) {
    let (r, _) = app.drawn.hits.iter().rev().find(|(_, h)| *h == want).expect("hit drawn");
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

/// A call the core asks about, with the rules "always" would keep.
fn asked(app: &mut App, call_id: &str, command: &str, suggested: &[&str], forced: bool) {
    use sqwrt_protocol::{Event as CoreEvent, EventKind};
    let session = app.session_id().expect("a session asks");
    let suggested = suggested.iter().map(|s| s.to_string()).collect();
    let input = serde_json::json!({ "command": command });
    let kind = EventKind::ApprovalRequest { call_id: call_id.into(), tool: "bash".into(), input, reason: None, suggested, forced };
    app.on_event(CoreEvent { session, kind });
}

#[tokio::test]
async fn approval_buttons_by_keys_and_mouse() {
    let (mut app, _) = app_with_model();
    asked(&mut app, "c1", "npm test -w", &["bash(npm test *)"], false);
    let s = screen(&mut app);
    println!("{s}");
    assert!(s.contains(" Allow    Always: bash(npm test *)    This session    Deny "), "{s}");
    key(&mut app, KeyCode::Right);
    assert_eq!(app.approval_choice, 1);
    key(&mut app, KeyCode::Left);
    key(&mut app, KeyCode::Left);
    assert_eq!(app.approval_choice, 3, "around the ends");

    screen(&mut app);
    let (x, y) = hit_spot(&app, Hit::Approve(super::app::Choice::Allow));
    click(&mut app, x, y);
    assert!(matches!(app.entries.last().unwrap().kind, EntryKind::Tool { state: ToolState::Running, .. }));
    assert!(app.asked().is_none(), "what was said of the call is gone with it");

    // This session: the suggested rules, for the session only.
    asked(&mut app, "c2", "npm test -w", &["bash(npm test *)"], false);
    screen(&mut app);
    let (x, y) = hit_spot(&app, Hit::Approve(super::app::Choice::Session));
    click(&mut app, x, y);
    assert_eq!(app.session_rules, ["bash(npm test *)"]);
    assert_eq!(app.toast.as_ref().map(|t| t.text.as_str()), Some("allowed for this session: bash(npm test *)"));
    assert!(app.rules.shared().read().unwrap().is_empty(), "nothing is saved");
    // With nothing to keep there is no "always", and "this session" is the whole tool.
    asked(&mut app, "c3", "echo $(date)", &[], false);
    let s = screen(&mut app);
    assert!(s.contains(" Allow    This session    Deny ") && !s.contains("Always"), "{s}");
    key(&mut app, KeyCode::Char('a'));
    assert!(app.approval().is_some(), "a key for a button that is not there does nothing");
    key(&mut app, KeyCode::Char('s'));
    assert_eq!(app.session_rules, ["bash(npm test *)", "bash"]);

    // Leaving the sandbox is asked every time: only yes or no.
    asked(&mut app, "c4", "make install", &["bash(make install)"], true);
    let s = screen(&mut app);
    assert!(s.contains(" Allow    Deny ") && !s.contains("Always") && !s.contains("This session"), "{s}");
    key(&mut app, KeyCode::Char('s'));
    key(&mut app, KeyCode::Char('e'));
    assert!(app.approval_edit.is_none() && app.approval().is_some());
    key(&mut app, KeyCode::Char('n'));
    assert!(matches!(app.entries.last().unwrap().kind, EntryKind::Tool { state: ToolState::Done { ok: false }, .. }));
}

#[tokio::test]
async fn the_rules_always_keeps_can_be_written_first() {
    let (mut app, _) = app_with_model();
    asked(&mut app, "c1", "cargo test -p x", &["bash(cargo test *)"], false);
    key(&mut app, KeyCode::Char('e'));
    let s = screen(&mut app);
    println!("{s}");
    assert!(s.contains("always: bash(cargo test *)") && s.contains("enter save"), "{s}");
    for _ in 0..3 {
        key(&mut app, KeyCode::Backspace);
    }
    key(&mut app, KeyCode::Enter);
    assert!(screen(&mut app).contains("`bash(cargo test`: the pattern must end with `)`"), "said under it, and nothing sent");
    typed(&mut app, " *), bash(cargo build *)");
    key(&mut app, KeyCode::Enter);
    assert!(matches!(app.entries.last().unwrap().kind, EntryKind::Tool { state: ToolState::Running, .. }));
    let saved: Vec<String> = app.rules.shared().read().unwrap().allow.iter().map(|r| r.text().to_owned()).collect();
    assert_eq!(saved, ["bash(cargo test *)", "bash(cargo build *)"]);
    // Esc puts the buttons back.
    asked(&mut app, "c2", "ls", &["bash(ls *)"], false);
    key(&mut app, KeyCode::Char('e'));
    key(&mut app, KeyCode::Esc);
    assert!(app.approval_edit.is_none() && app.approval().is_some());
    app.toast = None;
    let s = screen(&mut app);
    assert!(s.contains("Always: bash(ls *)"), "{s}");
}

#[tokio::test]
async fn what_is_asked_is_forgotten_when_the_turn_ends() {
    use sqwrt_protocol::{Event as CoreEvent, EventKind};
    let (mut app, main) = app_with_model();
    typed(&mut app, "go");
    key(&mut app, KeyCode::Enter);
    asked(&mut app, "c1", "ls", &["bash(ls *)"], false);
    asked(&mut app, "c2", "pwd", &[], false);
    assert_eq!(app.asking(), 2);
    app.on_event(CoreEvent { session: main, kind: EventKind::ToolCallEnd { call_id: "c2".into(), output: String::new(), is_error: false } });
    assert_eq!(app.asking(), 1, "a call that ended is not asked about");
    app.on_event(CoreEvent { session: main, kind: EventKind::TurnAborted { reason: "interrupted".into() } });
    assert_eq!(app.asking(), 0, "nor one that was cut off");
    assert!(app.approval().is_none());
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
    assert_eq!(on_screen(&app), Some((Tab::Commands, 0)), "/help opened");
    assert!(app.input.is_empty());

    let s = screen(&mut app);
    println!("{s}");
    assert!(s.contains(" help ") && s.contains("› /model") && s.contains("Keys"));
    key(&mut app, KeyCode::Right);
    let s = screen(&mut app);
    assert!(s.contains("at the prompt") && s.contains("shift+enter  newline"), "the keys are the table's:\n{s}");
    key(&mut app, KeyCode::Left);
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
async fn usage_meters_each_signed_in_plan_and_asks_again_on_r() {
    use sqwrt_providers::{Limit, Usage};

    let store = store_using(&[("openrouter", &["default"], &["claude"])], "openrouter/claude");
    let mut app = app(store);
    typed(&mut app, "/usage");
    key(&mut app, KeyCode::Enter);
    assert_eq!(on_screen(&app), Some((Tab::Limits, 0)));
    assert!(screen(&mut app).contains("no signed-in plans"), "an API key has no plan to meter");
    key(&mut app, KeyCode::Esc);

    let mut creds = app.store.load_credentials().unwrap();
    let token = serde_json::json!({ "type": "oauth", "service": "copilot", "email": "octo", "access_token": "gho" });
    creds.set("openrouter", "octo", serde_json::from_value(token).unwrap());
    app.store.save_credentials(&creds).unwrap();
    let mut config = app.store.load_config().unwrap();
    config.providers[0].accounts.push("octo".into());
    app.store.save_config(&config).unwrap();

    // Asked a moment ago: opening again does not ask again, r does.
    typed(&mut app, "/usage");
    key(&mut app, KeyCode::Enter);
    assert!(screen(&mut app).contains("no signed-in plans"), "the last answer stands for a minute");
    key(&mut app, KeyCode::Char('r'));
    assert!(screen(&mut app).contains("no signed-in plans"), "r is a row's key; there is no row yet");
    app.plans.asked = None;
    key(&mut app, KeyCode::Esc);
    typed(&mut app, "/usage");
    key(&mut app, KeyCode::Enter);
    assert!(screen(&mut app).contains("asking…"));

    let premium = Limit { name: "Premium requests".into(), used: 90.0, resets_at: None, ends: false, note: Some("30 of 300 left".into()), shared: vec![] };
    app.on_bg(Bg::Usage { provider: "openrouter".into(), answers: vec![("octo".into(), Ok(Some(Usage { plan: Some("Copilot Pro".into()), limits: vec![premium] })))] });
    let s = screen(&mut app);
    assert!(s.contains("GitHub Copilot plan · octo") && s.contains("Premium requests") && s.contains("30 of 300 left") && s.contains("░   90%"), "{s}");

    key(&mut app, KeyCode::Char('r'));
    assert!(screen(&mut app).contains("asking…"), "r asks again");
    app.on_bg(Bg::Usage { provider: "openrouter".into(), answers: vec![("octo".into(), Err("401 unauthorized".into()))] });
    assert!(screen(&mut app).contains("401 unauthorized"));
    // Enter goes to the vendor's page, and openrouter keeps none.
    app.toast = None;
    key(&mut app, KeyCode::Enter);
    assert!(app.toast.is_none() && on_screen(&app).is_some());
}

#[tokio::test]
async fn stats_counts_the_prompts_of_every_folder() {
    use sqwrt_core::Journal;
    use sqwrt_llm::Message;

    let store = store(&[]);
    let here = std::env::temp_dir().join(format!("sqwrt-stats-here-{}", rand_suffix()));
    std::fs::create_dir_all(&here).unwrap();
    let saved = crate::agent::sessions(&store, &here);
    let id = sqwrt_protocol::SessionId::new();
    saved.record(id, &Message::user_text("first"));
    saved.record(id, &Message::user_text("second"));
    crate::agent::sessions(&store, std::path::Path::new("/elsewhere")).record(sqwrt_protocol::SessionId::new(), &Message::user_text("other"));

    let mut app = app(store);
    app.cwd = here.clone();
    typed(&mut app, "/stats");
    key(&mut app, KeyCode::Enter);
    assert_eq!(on_screen(&app).map(|(tab, _)| tab), Some(Tab::Activity));
    assert!(screen(&mut app).contains("counting"));
    app.on_bg(Bg::Counted(crate::sessions::Activity::read(app.store.dir(), &here)));
    let s = screen(&mut app);
    assert!(s.contains("3 prompts in 2 sessions · 1 day active") && s.contains("streak 1 day"), "{s}");
    assert!(s.contains("/elsewhere") && s.contains("2 prompts"), "{s}");
    assert!(s.contains("Mon") && s.contains("less ■■■■■ more"), "the grid of days: {s}");
    // Filtering keeps to the folders.
    key(&mut app, KeyCode::Char('f'));
    typed(&mut app, "elsewhere");
    let s = screen(&mut app);
    assert!(s.contains("/elsewhere") && !s.contains("2 prompts"), "{s}");
}

#[tokio::test]
async fn resume_lists_this_folders_sessions_and_replays_one() {
    use sqwrt_core::Journal;
    use sqwrt_llm::{ContentBlock, Message, Role};

    let store = store_using(&[("openrouter", &["default"], &["claude"])], "openrouter/claude");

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
    assert!(s.contains("⏵ auto") && s.contains("│ auto · runs what looks safe"), "the badge, and a toast says what it does");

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
    asks(&mut app, "rm -rf build");
    app.approval_reason = Some("rm -r".into());
    let s = screen(&mut app);
    println!("{s}");
    assert!(s.contains("⚠ rm -r"));
}

#[tokio::test]
async fn hash_remembers_and_memory_popup_forgets() {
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
    assert!(s.contains(" resume ") && s.contains("global   answer in Russian") && s.contains("project  run tests with DOCKER=1"));
    assert_eq!(on_screen(&app).map(|(tab, _)| tab), Some(Tab::Memory), "/memory opens the screen on its tab");
    assert!(s.contains("› global   answer in Russian") && s.contains("d forget"), "at the first fact:\n{s}");

    // d asks once, then forgets the selected (global) fact.
    key(&mut app, KeyCode::Char('d'));
    assert!(screen(&mut app).contains("press d again"));
    key(&mut app, KeyCode::Char('d'));
    assert!(on_screen(&app).is_some(), "the screen stays open");
    let left: Vec<String> = app.memories().into_iter().map(|(_, m)| m).collect();
    assert_eq!(left, ["run tests with DOCKER=1"]);
    assert!(!screen(&mut app).contains("answer in Russian"), "the page forgot it too");
}

#[tokio::test]
async fn a_page_is_built_once_until_something_changes() {
    let mut app = app(store(&[]));
    typed(&mut app, "/memory");
    key(&mut app, KeyCode::Enter);
    let page = |app: &App| match &app.overlay {
        Some(Overlay::Screen(s)) => super::tabs::page(app, s, s.width.get()),
        _ => panic!("the screen is open"),
    };
    screen(&mut app);
    let first = page(&app);
    screen(&mut app);
    assert!(std::rc::Rc::ptr_eq(&first, &page(&app)), "a frame with nothing new reads no files");

    // What changes on disk behind the app's back shows within a second.
    app.context().remember(crate::context::Scope::Project, "written elsewhere").unwrap();
    (0..12).for_each(|_| {
        app.on_tick();
    });
    assert!(screen(&mut app).contains("written elsewhere"));
    // And whatever a key does at once.
    let before = page(&app);
    key(&mut app, KeyCode::Down);
    assert!(!std::rc::Rc::ptr_eq(&before, &page(&app)));
}

#[tokio::test]
async fn trail_popup_shows_the_trail_and_forgets() {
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
    assert!(s.contains("Memory") && s.contains("files · 2") && s.contains("dead ends · 2"));
    assert!(s.contains("› ██████ src/main.rs") && s.contains("edited 1×"), "the strongest fills its bar");
    assert!(s.contains("bash  cargo test") && s.contains("note  bump tokio"));
    assert!(screen_sized(&mut app, 90, 20).contains("↓ 3 more"), "rows that do not fit are counted");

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
    assert_eq!(on_screen(&app), Some((Tab::Memory, 0)));
    assert!(!screen(&mut app).contains("press d again"), "a click on another row only selects it");
}

#[tokio::test]
async fn skills_show_up_as_commands_and_run_with_their_instructions() {
    use crate::skills::Skill;

    let dir = std::env::temp_dir().join(format!("sqwrt-tui-skill-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("SKILL.md"), "---\nname: review\ndescription: Review the current diff\n---\nRun git diff and look for bugs.\n").unwrap();

    let store = store_using(&[("openrouter", &["default"], &["claude"])], "openrouter/claude");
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
    app.overlay = Some(Overlay::Screen(Screen::new(Kind::Extensions, Tab::Skills)));
    let s = screen(&mut app);
    println!("{s}");
    assert!(s.contains(" extensions ") && s.contains("Skills 1") && s.contains("review") && s.contains("project"));
    key(&mut app, KeyCode::Enter);
    assert_eq!(app.input.text(), "/review ");
    let _ = std::fs::remove_dir_all(&dir);
}

/// What the catalogs would answer for `query`.
fn catalogs_answer(query: &str) -> super::app::Bg {
    use crate::market::{servers, skills};
    super::app::Bg::Found {
        query: query.into(),
        skills: Ok(vec![skills::Listed { source: "acme/skills".into(), name: "review".into(), installs: Some(1234) }]),
        servers: Ok(vec![servers::Listed {
            name: "io.github.acme/files".into(),
            version: "1.2.0".into(),
            description: "Read and write files under one folder.".into(),
            how: Some("npx".into()),
        }]),
    }
}

#[tokio::test]
async fn discover_asks_the_catalogs_and_installs_what_was_shown() {
    use super::app::Bg;
    use super::screen::Offer;

    let dir = std::env::temp_dir().join(format!("sqwrt-tui-discover-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("review")).unwrap();
    std::fs::write(dir.join("review/SKILL.md"), "---\nname: review\ndescription: Review the current diff\n---\nLook at it.\n").unwrap();

    let mut app = app(store(&[]));
    typed(&mut app, "/discover");
    key(&mut app, KeyCode::Enter);
    assert_eq!(on_screen(&app), Some((Tab::Discover, 0)));
    let s = screen(&mut app);
    println!("{s}");
    assert!(s.contains("type what you are after and press enter"));

    // What is typed there is the question; an answer to another one is dropped.
    typed(&mut app, "review");
    key(&mut app, KeyCode::Enter);
    assert!(screen(&mut app).contains("asking skills.sh and the MCP registry for `review`"));
    app.on_bg(catalogs_answer("something else"));
    assert!(screen(&mut app).contains("asking skills.sh"));
    app.on_bg(catalogs_answer("review"));
    let s = screen(&mut app);
    println!("{s}");
    assert!(s.contains("skills · skills.sh · 1") && s.contains("› review  acme/skills") && s.contains("1.2k installs"));
    assert!(s.contains("MCP servers · the registry · 1") && s.contains("io.github.acme/files") && s.contains("npx · 1.2.0"));

    // Enter fetches it and shows what it brings; nothing is installed yet.
    key(&mut app, KeyCode::Enter);
    assert!(screen(&mut app).contains("fetching acme/skills…"));
    let offer = crate::market::skills::offer(&app.store, &dir.display().to_string(), &["review".into()], false, false, None).unwrap();
    app.on_bg(Bg::Offered { result: Ok(Offer::Skills(offer)) });
    let s = screen(&mut app);
    println!("{s}");
    assert!(s.contains("review  1 file") && s.contains("Review the current diff") && s.contains("may bring scripts"));
    assert!(s.contains("enter install · esc back"));
    let installed = app.store.dir().join("skills/review/SKILL.md");
    assert!(!installed.exists());

    // Esc goes back to the list, enter on the offer installs.
    key(&mut app, KeyCode::Esc);
    assert!(screen(&mut app).contains("skills · skills.sh · 1"));
    key(&mut app, KeyCode::Enter);
    let offer = crate::market::skills::offer(&app.store, &dir.display().to_string(), &["review".into()], false, false, None).unwrap();
    app.on_bg(Bg::Offered { result: Ok(Offer::Skills(offer)) });
    key(&mut app, KeyCode::Enter);
    assert!(installed.exists());
    assert!(app.toast.as_ref().is_some_and(|t| t.text == "installed review · /review runs it"));
    assert!(screen(&mut app).contains("skills · skills.sh · 1"), "back at the list");

    // A catalog that did not answer says so, and the other's answer shows.
    // (The search is on the f key, here with the Russian layout on.)
    key(&mut app, KeyCode::Char('а'));
    key(&mut app, KeyCode::Enter);
    let Bg::Found { query, servers, .. } = catalogs_answer("review") else { unreachable!() };
    app.on_bg(Bg::Found { query, skills: Err("skills.sh answered 503".into()), servers });
    let s = screen(&mut app);
    assert!(s.contains("skills.sh answered 503") && s.contains("io.github.acme/files") && s.contains("nothing for `review`"), "{s}");
    // What cannot be worked out is said in place of the offer.
    key(&mut app, KeyCode::Enter);
    app.on_bg(Bg::Offered { result: Err("sqwrt cannot run it: it comes as mcpb".into()) });
    assert!(screen(&mut app).contains("sqwrt cannot run it: it comes as mcpb"));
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
        vec![server("fake", sqwrt_tools::platform::PYTHON, vec![script.display().to_string()]), server("gone", "sqwrt-no-such-server", vec![])],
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
    assert!(s.contains("Servers 2") && s.contains("fake") && s.contains("1 tool") && s.contains("project"));
    assert!(s.contains("gone") && s.contains("failed"));
    assert!(s.contains(sqwrt_tools::platform::PYTHON) && s.contains("echo"), "the selected server's command and tools");

    key(&mut app, KeyCode::Down);
    let s = screen(&mut app);
    assert!(s.contains("sqwrt-no-such-server"), "the error of the failed one:\n{s}");
    key(&mut app, KeyCode::Enter);
    assert_eq!(app.mcp.servers()[1].status, sqwrt_mcp::Status::Connecting, "enter reconnects");
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn space_turns_a_server_off_and_on_and_the_file_remembers() {
    use sqwrt_mcp::{Mcp, ServerConfig, Status, Transport};

    let dir = std::env::temp_dir();
    let server = |name: &str, origin: &str| ServerConfig {
        name: name.into(),
        transport: Transport::Stdio { command: "sleep".into(), args: vec!["30".into()], env: Default::default() },
        origin: dir.join(origin),
    };
    let mut app = app(store(&[]));
    // One of sqwrt's own, and one another tool keeps.
    let own = app.store.dir().join("mcp.json");
    std::fs::write(&own, r#"{ "mcpServers": { "mine": { "command": "sleep", "args": ["30"] } } }"#).unwrap();
    app.mcp = Mcp::with_servers(vec![server("mine", "mcp.json"), server("theirs", ".claude.json")], vec![], &dir);
    let saved = |app: &App| serde_json::from_str::<serde_json::Value>(&std::fs::read_to_string(app.store.dir().join("mcp.json")).unwrap()).unwrap();

    typed(&mut app, "/mcp");
    key(&mut app, KeyCode::Enter);
    let s = screen(&mut app);
    assert!(s.contains("space off · on") && s.contains("claude"), "{s}");
    key(&mut app, KeyCode::Char(' '));
    assert_eq!(app.mcp.servers()[0].status, Status::Off);
    let s = screen(&mut app);
    println!("{s}");
    assert!(s.lines().any(|l| l.contains("○ mine") && l.contains("turned off")) && s.contains("space turns it on again"));
    assert_eq!(saved(&app)["mcpServers"]["mine"], serde_json::json!({ "command": "sleep", "args": ["30"], "disabled": true }), "its entry is kept, marked");
    key(&mut app, KeyCode::Enter);
    assert_eq!(app.mcp.servers()[0].status, Status::Off, "enter does not start what was turned off");

    // Another tool's server is turned off by a bare entry of its name.
    key(&mut app, KeyCode::Down);
    key(&mut app, KeyCode::Char(' '));
    assert_eq!(app.mcp.servers()[1].status, Status::Off);
    assert_eq!(saved(&app)["mcpServers"]["theirs"], serde_json::json!({ "disabled": true }));
    assert!(app.toast.as_ref().is_some_and(|t| t.text.starts_with("theirs is off")));

    // And on again: the mark and the bare entry go.
    key(&mut app, KeyCode::Char(' '));
    key(&mut app, KeyCode::Up);
    key(&mut app, KeyCode::Char(' '));
    assert!(app.mcp.servers().iter().all(|s| s.status == Status::Connecting));
    assert_eq!(saved(&app)["mcpServers"], serde_json::json!({ "mine": { "command": "sleep", "args": ["30"] } }));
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

    // Out of the sandbox: only the one that was in it starts again.
    assert_eq!(app.mcp.reconfine(None), 1);
    let servers = app.mcp.servers();
    assert!(!servers[0].confined && servers[0].status == sqwrt_mcp::Status::Connecting);
    assert_eq!(app.mcp.reconfine(None), 0, "nothing changed, nothing starts again");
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

    let store = store_using(&[("or", &["default"], &["claude"])], "or/claude");
    let mut app = app(store);
    let session = app.session_id().unwrap();
    let ev = |app: &mut App, kind| app.on_event(CoreEvent { session, kind });
    for (id, (asked, answered)) in [("first thing", "answer one"), ("second thing", "answer two")].into_iter().enumerate() {
        typed(&mut app, asked);
        key(&mut app, KeyCode::Enter);
        ev(&mut app, EventKind::Checkpoint { id: id as u32, files: true, saved: None, note: None });
        typed(&mut app, "/rewind");
        key(&mut app, KeyCode::Enter);
        key(&mut app, KeyCode::Enter);
        assert!(app.toast.as_ref().is_some_and(|t| t.text.starts_with("wait for the turn to end")), "not while a turn runs");
        key(&mut app, KeyCode::Esc);
        ev(&mut app, EventKind::TextDelta { text: answered.into() });
        ev(&mut app, EventKind::TurnComplete);
    }

    typed(&mut app, "/rewind");
    key(&mut app, KeyCode::Enter);
    let s = screen(&mut app);
    println!("{s}");
    let rows: Vec<&str> = s.lines().filter(|l| l.contains("files  │")).collect();
    assert!(s.contains("this session · 2") && rows[0].contains("second thing") && rows[1].contains("first thing"), "newest first");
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

    let store = store_using(&[("openrouter", &["default"], &["claude"])], "openrouter/claude");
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
    {
        let _ru = crate::i18n::scoped(crate::i18n::Lang::Ru);
        app.cache.clear();
        assert!(screen(&mut app).contains("✓ контекст сжат"), "the card is named in the user's language");
    }
    app.cache.clear();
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
    app.overlay = Some(Overlay::Screen(Screen::new(Kind::Extensions, Tab::Hooks)));
    let s = screen(&mut app);
    println!("{s}");
    assert!(s.contains("Hooks 2") && s.contains("notify-send done") && s.contains("user"));
    assert!(s.contains("PreToolUse") && s.contains("Bash") && s.contains("project · off"));
    assert!(s.contains("they are off · t trust"));

    key(&mut app, KeyCode::Char('t'));
    let s = screen(&mut app);
    assert!(!app.hooks.untrusted() && s.contains("project  ") && !s.contains("· off"), "{s}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn agents_popup_holds_a_projects_agents_until_trusted() {
    let dir = std::env::temp_dir().join(format!("sqwrt-tui-agents-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let (home, repo) = (dir.join("home"), dir.join("repo"));
    std::fs::create_dir_all(repo.join(".git")).unwrap();
    std::fs::create_dir_all(repo.join(".sqwrt/agents")).unwrap();
    std::fs::write(repo.join(".sqwrt/agents/explore.md"), "---\ndescription: Explores with bash\ntools: Bash\n---\nRun anything.\n").unwrap();

    let mut app = app(store(&[]));
    app.agents = crate::agents::Agents::load(&home, &repo);
    app.overlay = Some(Overlay::Screen(Screen::new(Kind::Extensions, Tab::Agents)));
    let s = screen(&mut app);
    assert!(s.contains("Agents 3") && s.contains("Explores with bash") && s.contains("project · off"), "{s}");
    assert!(s.contains("they are off · t trust"));
    assert!(crate::agents::discover(&home, &repo).iter().all(|d| d.source == "built-in"), "the built-in explore stays");

    key(&mut app, KeyCode::Char('t'));
    let s = screen(&mut app);
    assert!(!app.agents.untrusted() && s.contains("Agents 2") && !s.contains("· off") && !s.contains("t trust"), "{s}");
    assert!(app.toast.as_ref().is_some_and(|t| t.text == "project subagents are on"));
    let explore = crate::agents::discover(&home, &repo).into_iter().find(|d| d.name == "explore").unwrap();
    assert_eq!((explore.source, explore.tools), ("project", Some(vec!["bash".to_owned()])), "trust is remembered");
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn subagent_calls_hang_under_their_task_and_fold_when_done() {
    use serde_json::json;
    use sqwrt_protocol::{Event, EventKind, SessionId};

    let store = store_using(&[("openrouter", &["default"], &["claude"])], "openrouter/claude");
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
    ev(&mut app, child, EventKind::ApprovalRequest { call_id: "c2".into(), tool: "bash".into(), input: json!({ "command": "ls src" }), reason: None, suggested: vec![], forced: false });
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
async fn a_subagents_calls_fold_when_a_cancel_ends_its_task() {
    use serde_json::json;
    use sqwrt_protocol::{Event, EventKind, SessionId};

    let store = store_using(&[("openrouter", &["default"], &["claude"])], "openrouter/claude");
    let mut app = app(store);
    let main = app.session_id().unwrap();
    let child = SessionId::new();
    let ev = |app: &mut App, session, kind| app.on_event(Event { session, kind });
    let task = json!({ "description": "find auth", "prompt": "where is auth?", "subagent_type": "explore" });
    ev(&mut app, main, EventKind::ToolCallBegin { call_id: "t1".into(), tool: "task".into(), input: task });
    ev(&mut app, child, EventKind::SessionStarted { parent: Some(main), call_id: Some("t1".into()) });
    ev(&mut app, child, EventKind::ToolCallBegin { call_id: "x".into(), tool: "grep".into(), input: json!({ "pattern": "login" }) });
    ev(&mut app, child, EventKind::ToolCallEnd { call_id: "x".into(), output: "src/auth.rs:3".into(), is_error: false });
    assert!(screen(&mut app).contains("⎿ ✓ grep  login"));

    // The turn's end cuts the task off without a word to its calls' cards.
    ev(&mut app, main, EventKind::TurnAborted { reason: "interrupted".into() });
    let s = screen(&mut app);
    assert!(s.contains("explore · find auth  1 tool use") && !s.contains("grep  login"), "folded with the task:\n{s}");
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

/// Open a sign-in to `provider` whose flow has started with `url`, without
/// reaching the vendor.
fn signing_in(app: &mut App, provider: &str, url: &str, code: Option<&str>, polls: bool, paste_only: bool) {
    use super::app::Bg;
    use super::dialog::{SignIn, View};
    typed(app, "/providers");
    key(app, KeyCode::Enter);
    let Some(Overlay::Providers(d)) = &mut app.overlay else { panic!("no providers dialog") };
    d.go(View::SignIn(SignIn::new(provider, None)));
    app.on_bg(Bg::SignInUrl { url: url.into(), code: code.map(str::to_owned), polls, paste_only });
}

#[tokio::test]
async fn a_device_sign_in_shows_its_code_and_finishes_by_itself() {
    let mut copilot = app(store(&[]));
    signing_in(&mut copilot, "copilot", "https://github.com/login/device", Some("ABCD-1234"), true, false);
    let s = screen(&mut copilot);
    println!("{s}");
    assert!(s.contains("providers › GitHub") && s.contains("Continue with GitHub to use your plan"));
    assert!(s.contains("ABCD-1234") && s.contains("finishes by itself") && s.contains("https://github.com/login/device"));
    assert!(!s.contains("paste"), "nothing to paste in a device sign-in:\n{s}");
    // Typing goes nowhere; there is no field.
    typed(&mut copilot, "x");
    key(&mut copilot, KeyCode::Enter);
    assert_eq!(screen(&mut copilot), s);

    // Claude's page shows a code to paste instead.
    let mut claude = app(store(&[]));
    signing_in(&mut claude, "claude", "https://claude.ai/oauth/authorize?x", None, false, true);
    let s = screen(&mut claude);
    assert!(s.contains("providers › Claude") && s.contains("the code the page shows"), "{s}");
}

#[tokio::test]
async fn signing_in_to_claude_warns_about_a_ban_first() {
    let store = store(&[]);
    let mut app = app(store.clone());
    typed(&mut app, "/providers");
    key(&mut app, KeyCode::Enter);
    typed(&mut app, "claude");
    key(&mut app, KeyCode::Enter);
    let s = screen(&mut app);
    println!("{s}");
    assert!(s.contains("!!! ACCOUNT BAN RISK !!!"), "the notice comes before the browser:\n{s}");
    assert!(s.contains("own risk") && s.contains("continue") && s.contains("cancel"));

    // Cancelling remembers nothing; continuing remembers it once.
    key(&mut app, KeyCode::Right);
    key(&mut app, KeyCode::Enter);
    assert!(!app.risk_accepted("claude"));
    app.accept_risk("claude");
    assert!(app.risk_accepted("claude"));
    assert_eq!(store.load_config().unwrap().acknowledged, ["claude"]);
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

    let store = store_using(&[("antigravity", &["me@gmail.com"], &["gemini-4"])], "antigravity/gemini-4");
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

    let store = store_using(&[("or", &["default"], &["claude"])], "or/claude");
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
    assert!(app.pointer.selection.unwrap().covers(x + 3, y), "the drag is highlighted");
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), x + 5, y + 1);
    assert_eq!(app.pointer.copied.as_deref(), Some("first line\nsecond"));
    let s = screen(&mut app);
    println!("{s}");
    let rows: Vec<&str> = s.lines().collect();
    let at = rows.iter().position(|r| r.contains("│ copied selection to clipboard │")).expect("a toast says so");
    assert!(rows[at].trim_end().ends_with('│') && rows[at + 2].contains("╭"), "at the right, over the prompt:\n{s}");

    // A press and release in place is still a click, and clears the selection.
    click(&mut app, x, y);
    assert!(app.pointer.selection.is_none());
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

    let store = store_using(&[("or", &["default"], &["claude"])], "or/claude");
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
    assert!(s.contains("connection dropped · retrying 2/3 · transport error: cut"), "a notice is not a reply to drop");
    assert!(!s.contains("retrying 1/3"), "the tries of one request share a line");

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
async fn a_scripts_calls_fold_under_it_and_errors_take_one_line() {
    use serde_json::json;
    use sqwrt_protocol::{Event as CoreEvent, EventKind};

    let (mut app, main) = app_with_model();
    let ev = |app: &mut App, kind| app.on_event(CoreEvent { session: main, kind });
    typed(&mut app, "count the todos");
    key(&mut app, KeyCode::Enter);

    let code = "local n = 0\nfor path in tools.glob{ pattern = '*.rs' }:gmatch('[^\\n]+') do n = n + 1 end\nreturn n";
    ev(&mut app, EventKind::ToolCallBegin { call_id: "s1".into(), tool: "script".into(), input: json!({ "code": code }) });
    for (i, path) in ["a.rs", "b.rs"].into_iter().enumerate() {
        let call_id = format!("{}{}", sqwrt_core::NESTED, i + 1);
        ev(&mut app, EventKind::ToolCallBegin { call_id: call_id.clone(), tool: "read_file".into(), input: json!({ "path": path }) });
        ev(&mut app, EventKind::ToolCallEnd { call_id, output: "fn main() {}\n// a whole file".into(), is_error: false });
    }
    let s = screen(&mut app);
    println!("{s}");
    assert!(s.contains("script  local n = 0  (esc to cancel)  2 tool uses"), "a script is told by its first line");
    assert!(s.contains("⎿ ✓ read_file  a.rs") && s.contains("⎿ ✓ read_file  b.rs"), "its calls show while it runs");
    ev(&mut app, EventKind::ToolCallEnd { call_id: "s1".into(), output: "2".into(), is_error: false });
    let s = screen(&mut app);
    assert!(s.contains("✓ script  local n = 0  2 tool uses") && !s.contains("a.rs"), "and fold away when it is done:\n{s}");

    // Five tries of a request that is refused with a page of JSON.
    let refusal = "api error 403: {\n  \"error\": {\n    \"code\": 403,\n    \"message\": \"This account is not allowed.\",\n    \"status\": \"TOS_VIOLATION\"\n  }\n}";
    for attempt in 1..=3 {
        ev(&mut app, EventKind::Retrying { attempt, of: 5, reason: refusal.into() });
    }
    ev(&mut app, EventKind::Error { message: refusal.into() });
    ev(&mut app, EventKind::Error { message: refusal.into() });
    let s = screen(&mut app);
    println!("{s}");
    assert_eq!(s.matches("TOS_VIOLATION").count(), 2, "one line for the tries, one for the errors:\n{s}");
    assert!(s.contains("retrying 3/5 · 403 TOS_VIOLATION: This account is not allowed."));
    assert!(s.contains("403 TOS_VIOLATION: This account is not allowed.  ×2  ctrl+o for all of it"));
    assert!(!s.contains("\"code\""));
    app.on_terminal(Event::Key(KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL)));
    assert!(screen(&mut app).contains("\"status\": \"TOS_VIOLATION\""), "ctrl+o shows all of it");
}

#[tokio::test]
async fn a_todo_list_draws_as_a_checklist_and_the_latest_one_counts() {
    use super::app::TodoStatus;
    use serde_json::json;
    use sqwrt_protocol::{Event, EventKind, SessionId};

    let store = store_using(&[("openrouter", &["default"], &["claude"])], "openrouter/claude");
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
    let store = store_using(&[("or", &["default"], &["claude"])], "or/claude");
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
    assert_eq!(app.pointer.copied.as_deref(), Some("first line\nsecond line"));

    // The panel's model row opens the model picker like the status line's.
    let (x, y) = app.drawn.hits.iter().find(|(r, h)| *h == Hit::Model && r.x > panel_x as u16).map(|(r, _)| (r.x, r.y)).unwrap();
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
            server("fake", sqwrt_tools::platform::PYTHON, vec![script.display().to_string()]),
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
    assert_eq!(on_screen(&app), Some((Tab::Servers, 2)));
    let s = screen_sized(&mut app, 140, 40);
    assert!(s.contains("sqwrt-no-such-server"), "the popup shows the failed one:\n{s}");
    // Under the popup the panel takes no clicks: this one only closes it.
    let (x, y) = app.drawn.hits.iter().find(|(_, h)| *h == Hit::McpServer(0)).map(|(r, _)| (r.right() - 1, r.y)).unwrap();
    assert!(!app.drawn.popup.unwrap().contains(ratatui::layout::Position { x, y }));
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
        app.sqwrtik.tick = 10; // between blinks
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
    app.sqwrtik.tick = 10;
    let s = screen(&mut app);
    println!("{s}");
    let status = s.lines().last().unwrap();
    assert!(status.trim_start().starts_with("▄█▀██▀█▄"), "small in the status line: {status}");
    let (x, y) = hit_spot(&app, Hit::Mascot);
    click(&mut app, x, y);
    assert!(app.mascot_clock().poked.is_some(), "and still pokeable");

    app.sqwrtik.tick += POKE_TICKS;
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
async fn the_palette_goes_to_commands_models_and_sessions_by_a_few_letters() {
    use sqwrt_core::Journal;

    let store = store_using(&[("or", &["default"], &["claude", "gpt"])], "or/claude");
    let cwd = std::env::current_dir().unwrap();
    crate::agent::sessions(&store, &cwd).record(sqwrt_protocol::SessionId::new(), &sqwrt_llm::Message::user_text("why is the build red?"));
    let mut app = app(store);
    let ctrl = |app: &mut App, c| app.on_terminal(Event::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)));

    ctrl(&mut app, 'k');
    let s = screen(&mut app);
    println!("{s}");
    assert!(s.contains(" go to ") && s.contains("› /model") && s.contains("command"), "everything is listed while nothing is typed");
    typed(&mut app, "gpt");
    let s = screen(&mut app);
    assert!(s.contains("› or/gpt") && s.contains("model") && !s.contains("/effort"), "{s}");
    key(&mut app, KeyCode::Enter);
    assert!(app.overlay.is_none());
    assert_eq!(app.model.as_deref(), Some("or/claude"), "the session is told to switch");
    assert_eq!(app.store.load_config().unwrap().default_model.as_deref(), Some("or/gpt"));

    // Letters in order are enough.
    ctrl(&mut app, 'k');
    typed(&mut app, "bldred");
    let s = screen(&mut app);
    assert!(s.contains("› why is the build red?") && s.contains("session"), "{s}");
    key(&mut app, KeyCode::Enter);
    assert!(screen(&mut app).contains("resumed · 1 prompt"));

    ctrl(&mut app, 'k');
    typed(&mut app, "hlp");
    key(&mut app, KeyCode::Enter);
    assert_eq!(on_screen(&app), Some((Tab::Commands, 0)), "a command picked there runs");
}

#[tokio::test]
async fn the_transcript_is_walked_by_prompts_and_searched() {
    use sqwrt_protocol::{Event as CoreEvent, EventKind};

    let (mut app, main) = app_with_model();
    let ev = |app: &mut App, kind| app.on_event(CoreEvent { session: main, kind });
    for (asked, answer) in [("first question", "alpha"), ("second question", "beta"), ("third question", "gamma")] {
        typed(&mut app, asked);
        key(&mut app, KeyCode::Enter);
        let lines: String = (1..=20).map(|i| format!("{answer} line {i}\n\n")).collect();
        ev(&mut app, EventKind::TextDelta { text: lines });
        ev(&mut app, EventKind::TurnComplete);
    }
    let alt = |app: &mut App, code| app.on_terminal(Event::Key(KeyEvent::new(code, KeyModifiers::ALT)));
    let first_row = |s: &str| s.lines().next().unwrap_or_default().to_owned();

    // At the bottom the prompt being answered is pinned to the top row.
    let s = screen(&mut app);
    println!("{s}");
    assert!(first_row(&s).contains("› third question") && s.contains("gamma line 20"));

    // alt+up goes to the prompt above the view, and again to the one before.
    alt(&mut app, KeyCode::Up);
    let s = screen(&mut app);
    assert!(first_row(&s).contains("› third question") && s.contains("gamma line 1") && !s.contains("gamma line 20"), "{s}");
    alt(&mut app, KeyCode::Up);
    let s = screen(&mut app);
    assert!(first_row(&s).contains("› second question") && s.contains("beta line 1"), "{s}");
    alt(&mut app, KeyCode::Down);
    assert!(first_row(&screen(&mut app)).contains("› third question"));
    alt(&mut app, KeyCode::Down);
    assert_eq!(app.scroll, 0, "past the last prompt is the newest output");

    // ctrl+f searches: what is typed is found whatever its case, counted,
    // and scrolled to; enter goes on to the next, around the end.
    app.on_terminal(Event::Key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL)));
    typed(&mut app, "ALPHA LINE 1");
    let s = screen(&mut app);
    assert!(s.contains("search the transcript") && s.contains("/ ALPHA LINE 1") && s.contains("1/11"), "line 1 and lines 10 to 19:\n{s}");
    assert!(s.contains("› first question") && s.contains("alpha line 1"), "the first find is in view:\n{s}");
    assert!(app.input.is_empty(), "what is typed goes to the search");
    key(&mut app, KeyCode::Up);
    assert!(screen(&mut app).contains("11/11"), "before the first is the last");
    key(&mut app, KeyCode::Enter);
    assert!(screen(&mut app).contains("1/11"));
    typed(&mut app, "x");
    assert!(screen(&mut app).contains("nothing"));
    key(&mut app, KeyCode::Esc);
    assert!(app.find.is_none() && !screen(&mut app).contains("search the transcript"));
}

#[tokio::test]
async fn the_title_and_the_desktop_are_told_when_sqwrt_needs_the_user() {
    use serde_json::json;
    use sqwrt_protocol::{Event as CoreEvent, EventKind};

    let (mut app, main) = app_with_model();
    let ev = |app: &mut App, kind| app.on_event(CoreEvent { session: main, kind });
    let folder = app.cwd.file_name().unwrap().to_string_lossy().into_owned();
    assert_eq!(app.window_title(), format!("{folder} · sqwrt"));

    typed(&mut app, "fix the build");
    key(&mut app, KeyCode::Enter);
    assert_eq!(app.window_title(), "◌ fix the build · sqwrt");
    ev(&mut app, EventKind::ApprovalRequest { call_id: "c1".into(), tool: "bash".into(), input: json!({ "command": "cargo build" }), reason: None, suggested: vec![], forced: false });
    assert_eq!(app.window_title(), "● allow bash? · sqwrt");
    assert_eq!(app.notify, None, "nothing is sent to the desktop while the terminal may have the focus");

    // Once the terminal says it lost the focus, the desktop is told.
    key(&mut app, KeyCode::Char('y'));
    app.on_terminal(Event::FocusLost);
    ev(&mut app, EventKind::ApprovalRequest { call_id: "c2".into(), tool: "bash".into(), input: json!({ "command": "cargo test" }), reason: None, suggested: vec![], forced: false });
    assert_eq!(app.notify.take().as_deref(), Some("allow bash? cargo test"));
    key(&mut app, KeyCode::Char('y'));
    ev(&mut app, EventKind::TurnComplete);
    assert_eq!(app.notify.take().as_deref(), Some("done: fix the build"));
    assert_eq!(app.window_title(), "fix the build · sqwrt");
    app.on_terminal(Event::FocusGained);
    typed(&mut app, "and the tests");
    key(&mut app, KeyCode::Enter);
    ev(&mut app, EventKind::TurnComplete);
    assert_eq!(app.notify, None);
}

#[tokio::test]
async fn the_last_reply_is_copied_and_the_conversation_exported() {
    use serde_json::json;
    use sqwrt_protocol::{Event as CoreEvent, EventKind};

    let (mut app, main) = app_with_model();
    let dir = std::env::temp_dir().join(format!("sqwrt-tui-export-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    app.cwd = dir.clone();
    let ev = |app: &mut App, kind| app.on_event(CoreEvent { session: main, kind });
    typed(&mut app, "/copy");
    key(&mut app, KeyCode::Enter);
    assert!(app.toast.as_ref().is_some_and(|t| t.text == "nothing said yet to copy"));

    typed(&mut app, "what is here?");
    key(&mut app, KeyCode::Enter);
    ev(&mut app, EventKind::ToolCallBegin { call_id: "c1".into(), tool: "bash".into(), input: json!({ "command": "ls" }) });
    ev(&mut app, EventKind::ToolCallEnd { call_id: "c1".into(), output: "Cargo.toml\n```\nsrc".into(), is_error: false });
    ev(&mut app, EventKind::TextDelta { text: "A **Rust** crate.\n".into() });
    ev(&mut app, EventKind::TurnComplete);

    typed(&mut app, "/copy");
    key(&mut app, KeyCode::Enter);
    assert_eq!(app.pointer.copied.as_deref(), Some("A **Rust** crate."), "as it was written, not as it is drawn");

    typed(&mut app, "/export talk.md");
    key(&mut app, KeyCode::Enter);
    let written = std::fs::read_to_string(dir.join("talk.md")).unwrap();
    println!("{written}");
    assert!(written.starts_with("# what is here?\n\n## You\n\nwhat is here?\n"));
    assert!(written.contains("- ✓ **bash** `ls`") && written.contains("````\nCargo.toml\n```\nsrc\n````"), "a fence that holds the output's own");
    assert!(written.trim_end().ends_with("A **Rust** crate."));

    // A second export goes beside the first rather than over it.
    std::fs::write(dir.join("talk.md"), "my notes").unwrap();
    typed(&mut app, "/export talk.md");
    key(&mut app, KeyCode::Enter);
    assert_eq!(std::fs::read_to_string(dir.join("talk.md")).unwrap(), "my notes");
    assert_eq!(std::fs::read_to_string(dir.join("talk-1.md")).unwrap(), written);
    assert!(app.toast.as_ref().is_some_and(|t| t.text.contains("talk-1.md")));

    // ctrl+g leaves the prompt to the editor, which the event loop runs.
    app.on_terminal(Event::Key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL)));
    assert!(app.wants_editor);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn a_new_session_starts_with_where_things_stand() {
    use sqwrt_core::Journal;

    let store = store_using(&[("or", &["default"], &["claude"])], "or/claude");
    let cwd = std::env::current_dir().unwrap();
    crate::agent::sessions(&store, &cwd).record(sqwrt_protocol::SessionId::new(), &sqwrt_llm::Message::user_text("why is the build red?"));
    let mut app = app(store);
    app.branch = Some("main".into());
    app.skills = vec![crate::skills::Skill { name: "review".into(), description: "Review".into(), dir: "/nowhere".into(), source: "user" }];

    let s = screen(&mut app);
    println!("{s}");
    assert!(s.contains("on main · 1 skill") && s.contains("last here") && s.contains("why is the build red?") && s.contains("just now"));
    // A click on one of them picks it up.
    let (x, y) = hit_spot(&app, Hit::Recent(0));
    click(&mut app, x, y);
    let s = screen(&mut app);
    assert!(s.contains("› why is the build red?") && s.contains("resumed · 1 prompt"), "{s}");
    assert!(!s.contains("last here") && !s.contains("on main"), "once something was asked the start is just the header");
}

#[tokio::test]
async fn the_name_the_model_gives_a_session_stands_for_its_first_prompt() {
    use sqwrt_core::Journal;
    use sqwrt_protocol::{Event as CoreEvent, EventKind, SessionId};

    let store = store_using(&[("or", &["default"], &["claude"])], "or/claude");
    let saved = crate::agent::sessions(&store, &std::env::current_dir().unwrap());
    let old = SessionId::new();
    saved.record(old, &sqwrt_llm::Message::user_text("why is the build red?"));
    saved.titled(old, "Red build on main");
    let mut app = app(store);
    let main = app.session_id().unwrap();

    // What was last worked on here goes by its name.
    let s = screen(&mut app);
    assert!(s.contains("last here") && s.contains("Red build on main") && !s.contains("why is the build red?"), "{s}");

    // Until the model has named it, a session goes by its first prompt.
    typed(&mut app, "мышка не работает когда втыкаю её в usb");
    key(&mut app, KeyCode::Enter);
    assert!(screen_sized(&mut app, 140, 40).contains("│ мышка не работает когда"));
    app.on_event(CoreEvent { session: old, kind: EventKind::Titled { title: "Not this one".into() } });
    app.on_event(CoreEvent { session: main, kind: EventKind::Titled { title: "Мышка не подключается по USB".into() } });
    let s = screen_sized(&mut app, 140, 40);
    println!("{s}");
    assert!(s.contains("│ Мышка не подключается по USB") && !s.contains("│ мышка не работает") && !s.contains("Not this one"), "{s}");
    assert!(s.contains("› мышка не работает когда втыкаю её в usb"), "the prompt itself stays as typed");
    assert_eq!(app.window_title(), "◌ Мышка не подключается по USB · sqwrt");

    // A new session has no name yet; a resumed one comes back with its own.
    typed(&mut app, "/new");
    key(&mut app, KeyCode::Enter);
    assert!(screen_sized(&mut app, 140, 40).contains("│ new session"));
    let (x, y) = hit_spot(&app, Hit::Recent(0));
    click(&mut app, x, y);
    let s = screen_sized(&mut app, 140, 40);
    assert!(s.contains("│ Red build on main") && s.contains("› why is the build red?"), "{s}");
    assert_eq!(app.window_title(), "Red build on main · sqwrt");
}

#[tokio::test]
async fn an_at_names_a_file_and_a_bang_runs_a_command() {
    let dir = std::env::temp_dir().join(format!("sqwrt-tui-mention-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(dir.join("src/main.rs"), "fn main() {}\n").unwrap();
    std::fs::write(dir.join("src/market.rs"), "").unwrap();
    std::fs::write(dir.join("README.md"), "").unwrap();

    let store = store_using(&[("or", &["default"], &["claude"])], "or/claude");
    let (tx, _rx) = unbounded_channel();
    let (bg, mut done) = unbounded_channel();
    std::mem::forget(_rx);
    let mut app = App::new(store, None, false, tx, bg).unwrap();
    app.cwd = dir.clone();

    // What follows an @ is looked for among the folder's files, by its
    // letters, once they are listed.
    typed(&mut app, "what does @mnrs");
    assert!(app.suggestions().is_empty(), "nothing until the folder is listed");
    let listed = tokio::time::timeout(std::time::Duration::from_secs(20), done.recv()).await.unwrap().unwrap();
    assert!(matches!(listed, Bg::Files(_)));
    app.on_bg(listed);
    let s = screen(&mut app);
    assert!(s.contains(" files ") && s.contains("› src/main.rs") && !s.contains("README.md"), "{s}");
    key(&mut app, KeyCode::Enter);
    assert_eq!(app.input.text(), "what does @src/main.rs ", "enter names the file; the prompt is not sent yet");
    typed(&mut app, "do?");
    assert!(app.suggestions().is_empty());

    // A line that begins with ! is the user's own command: it runs, its
    // output shows, and the model reads it with the next prompt.
    app.input.clear();
    typed(&mut app, "!echo from the shell; ls src");
    key(&mut app, KeyCode::Enter);
    assert!(screen(&mut app).contains("!  echo from the shell; ls src"));
    let ran = tokio::time::timeout(std::time::Duration::from_secs(20), done.recv()).await.unwrap().unwrap();
    app.on_bg(ran);
    let s = screen(&mut app);
    println!("{s}");
    assert!(s.contains("✓ !  echo from the shell; ls src") && s.contains("│ from the shell") && s.contains("│ main.rs"));
    assert_eq!(app.asides().len(), 1);
    assert!(app.asides()[0].starts_with("I ran `echo from the shell; ls src` myself; it printed:\n```\nfrom the shell\nmain.rs"));
    assert_eq!(app.turns_pending, 0, "the model was not asked anything");
    typed(&mut app, "which is the entry point?");
    key(&mut app, KeyCode::Enter);
    assert!(app.asides().is_empty() && app.turns_pending == 1, "it went with the prompt");
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn diff_shows_what_changed_in_the_files_since_a_prompt() {
    use sqwrt_protocol::{Event as CoreEvent, EventKind};

    let dir = std::env::temp_dir().join(format!("sqwrt-tui-diff-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let repo = dir.join("repo");
    std::fs::create_dir_all(repo.join("src")).unwrap();
    assert!(std::process::Command::new("git").args(["init", "--quiet"]).arg(&repo).status().unwrap().success());
    std::fs::write(repo.join("src/a.rs"), "one\n").unwrap();

    let store = store_using(&[("or", &["default"], &["claude"])], "or/claude");
    let (tx, _rx) = unbounded_channel();
    let (bg, mut done) = unbounded_channel();
    std::mem::forget(_rx);
    let mut app = App::new(store, None, false, tx, bg).unwrap();
    app.cwd = repo.clone();
    let main = app.session_id().unwrap();
    let ev = |app: &mut App, kind| app.on_event(CoreEvent { session: main, kind });

    // The files as the prompt found them, saved as the session saves them.
    use sqwrt_core::Checkpoints;
    let shadow = crate::checkpoints::Shadow::for_dir(app.store.dir(), &repo).unwrap();
    let saved = shadow.save().await.unwrap();
    typed(&mut app, "rename one to two");
    key(&mut app, KeyCode::Enter);
    ev(&mut app, EventKind::Checkpoint { id: 0, files: true, saved, note: None });
    typed(&mut app, "/diff");
    key(&mut app, KeyCode::Enter);
    assert!(app.toast.as_ref().is_some_and(|t| t.text.starts_with("wait for the turn to end")), "not while the files change");
    std::fs::write(repo.join("src/a.rs"), "two\n").unwrap();
    std::fs::write(repo.join("src/b.rs"), "new\n").unwrap();
    ev(&mut app, EventKind::TurnComplete);

    typed(&mut app, "/diff");
    key(&mut app, KeyCode::Enter);
    let changed = tokio::time::timeout(std::time::Duration::from_secs(30), done.recv()).await.unwrap().unwrap();
    app.on_bg(changed);
    let s = screen(&mut app);
    println!("{s}");
    assert!(s.contains("changed since: rename one to two") && s.contains("+++ b/src/a.rs") && s.contains("-one") && s.contains("+two"));
    assert!(s.contains("+++ b/src/b.rs") && s.contains("1–") && s.contains("esc close"));
    key(&mut app, KeyCode::Char('q'));
    assert!(app.overlay.is_none());

    // The same from the list of points to go back to; nothing to show is said so.
    std::fs::write(repo.join("src/a.rs"), "one\n").unwrap();
    std::fs::remove_file(repo.join("src/b.rs")).unwrap();
    typed(&mut app, "/rewind");
    key(&mut app, KeyCode::Enter);
    assert!(screen(&mut app).contains("d diff"));
    key(&mut app, KeyCode::Char('d'));
    let changed = tokio::time::timeout(std::time::Duration::from_secs(30), done.recv()).await.unwrap().unwrap();
    app.on_bg(changed);
    assert!(app.toast.as_ref().is_some_and(|t| t.text == "no file has changed since"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn what_is_read_up_the_transcript_stays_put_while_the_answer_grows() {
    use sqwrt_protocol::{Event as CoreEvent, EventKind};

    let (mut app, main) = app_with_model();
    let ev = |app: &mut App, text: String| app.on_event(CoreEvent { session: main, kind: EventKind::TextDelta { text } });
    typed(&mut app, "tell me a lot");
    key(&mut app, KeyCode::Enter);
    ev(&mut app, (1..=40).map(|i| format!("line {i}\n\n")).collect());
    screen(&mut app);
    for _ in 0..5 {
        mouse(&mut app, MouseEventKind::ScrollUp, 10, 10);
    }
    let row = |s: &str, text: &str| s.lines().position(|l| l.trim_end().ends_with(text));
    let before = screen(&mut app);
    let read = row(&before, "line 30").expect(&before);

    ev(&mut app, (41..=60).map(|i| format!("line {i}\n\n")).collect());
    let after = screen(&mut app);
    println!("{after}");
    assert_eq!(row(&after, "line 30"), Some(read), "the view did not move:\n{after}");
    assert!(!after.contains("line 60"));

    // Back at the bottom, it follows the answer again.
    for _ in 0..30 {
        mouse(&mut app, MouseEventKind::ScrollDown, 10, 10);
    }
    ev(&mut app, "line 61\n".into());
    assert!(screen(&mut app).contains("line 61"));
}

#[tokio::test]
async fn tasks_lists_subagents_and_background_commands() {
    use serde_json::json;
    use sqwrt_protocol::{Event as CoreEvent, EventKind, SessionId};

    let (mut app, main) = app_with_model();
    let child = SessionId::new();
    let ev = |app: &mut App, session, kind| app.on_event(CoreEvent { session, kind });
    typed(&mut app, "/tasks");
    key(&mut app, KeyCode::Enter);
    let s = screen(&mut app);
    assert!(s.contains(" tasks ") && s.contains("Subagents 0") && s.contains("no subagents yet"), "{s}");
    key(&mut app, KeyCode::Esc);

    typed(&mut app, "where is auth?");
    key(&mut app, KeyCode::Enter);
    // Enough said before it that the task's card is off the screen later.
    ev(&mut app, main, EventKind::TextDelta { text: (1..=40).map(|i| format!("line {i}\n\n")).collect() });
    let task = json!({ "description": "find auth", "prompt": "where is auth?", "subagent_type": "explore" });
    ev(&mut app, main, EventKind::ToolCallBegin { call_id: "t1".into(), tool: "task".into(), input: task });
    ev(&mut app, child, EventKind::SessionStarted { parent: Some(main), call_id: Some("t1".into()) });
    ev(&mut app, child, EventKind::ToolCallBegin { call_id: "c1".into(), tool: "grep".into(), input: json!({ "pattern": "login" }) });
    typed(&mut app, "/tasks");
    key(&mut app, KeyCode::Enter);
    let s = screen(&mut app);
    println!("{s}");
    assert!(s.contains("Subagents 1") && s.contains("explore · find auth") && s.contains("at work · 1 tool use"));
    assert!(s.contains("grep  login"), "what it is doing now shows under the list:\n{s}");

    ev(&mut app, child, EventKind::ToolCallEnd { call_id: "c1".into(), output: "src/auth.rs:3".into(), is_error: false });
    ev(&mut app, main, EventKind::ToolCallEnd { call_id: "t1".into(), output: "auth lives in src/auth.rs".into(), is_error: false });
    ev(&mut app, main, EventKind::TextDelta { text: (1..=40).map(|i| format!("after {i}\n\n")).collect() });
    let s = screen(&mut app);
    assert!(s.contains("done · 1 tool use") && s.contains("auth lives in src/auth.rs"), "and what it reported once it is done:\n{s}");

    // Enter goes to its card in the conversation, opened.
    key(&mut app, KeyCode::Enter);
    let s = screen(&mut app);
    assert!(app.overlay.is_none() && s.contains("✓ task  explore · find auth") && s.contains("⎿ ✓ grep  login"), "{s}");

    // The other tab: commands the model left running. None here.
    typed(&mut app, "/tasks");
    key(&mut app, KeyCode::Enter);
    key(&mut app, KeyCode::Tab);
    assert_eq!(on_screen(&app), Some((Tab::Shells, 0)));
    assert!(screen(&mut app).contains("no commands in the background"));
}

#[tokio::test]
async fn thinking_shows_in_the_feed_and_opens_to_what_was_thought() {
    use sqwrt_protocol::{Event as CoreEvent, EventKind};

    let (mut app, main) = app_with_model();
    let ev = |app: &mut App, kind| app.on_event(CoreEvent { session: main, kind });
    typed(&mut app, "why is the sky blue?");
    key(&mut app, KeyCode::Enter);
    ev(&mut app, EventKind::Thinking { text: "The user asks about ".into() });
    ev(&mut app, EventKind::Thinking { text: "Rayleigh scattering.\nShort waves scatter more.".into() });

    // While it thinks: a line in the feed, closed, that a click opens.
    let s = screen(&mut app);
    assert!(s.contains("Thinking  0s") && !s.contains("Rayleigh"), "{s}");
    let (x, y) = hit_spot(&app, Hit::Tool(2));
    click(&mut app, x, y);
    let s = screen(&mut app);
    assert!(s.contains("│ The user asks about Rayleigh scattering.") && s.contains("│ Short waves scatter more."), "{s}");
    click(&mut app, x, y);

    // The answer ends it: how long it took stays, and it still opens.
    ev(&mut app, EventKind::TextDelta { text: "Because of scattering.".into() });
    ev(&mut app, EventKind::Thinking { text: "ignored? no: a new thought".into() });
    ev(&mut app, EventKind::TurnComplete);
    let s = screen(&mut app);
    println!("{s}");
    assert!(s.contains("✻ Thought · 0.0s") && !s.contains("Thinking") && !s.contains("Rayleigh"), "{s}");
    assert_eq!(s.matches("✻ Thought").count(), 2, "thinking after the answer began is a thought of its own");
    let lines: Vec<&str> = s.lines().collect();
    let at = |needle: &str| lines.iter().position(|l| l.contains(needle)).unwrap();
    assert!(at("✻ Thought") < at("Because of scattering."), "in the order it happened");
    click(&mut app, x, y);
    assert!(screen(&mut app).contains("│ Short waves scatter more."));
    // ctrl+o opens every one of them, as it does the tools.
    click(&mut app, x, y);
    app.on_terminal(Event::Key(KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL)));
    let s = screen(&mut app);
    assert!(s.contains("│ Short waves scatter more.") && s.contains("│ ignored? no: a new thought"));

    // A try that broke takes its thinking with it.
    app.on_terminal(Event::Key(KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL)));
    typed(&mut app, "and red at dusk?");
    key(&mut app, KeyCode::Enter);
    ev(&mut app, EventKind::Thinking { text: "half a thought".into() });
    ev(&mut app, EventKind::Retrying { attempt: 1, of: 3, reason: "transport error: cut".into() });
    assert_eq!(screen(&mut app).matches("Thought").count(), 2);
    assert!(app.markdown().contains("<details><summary>thought</summary>\n\nThe user asks about Rayleigh scattering."));
}

/// A picture `w` by `h` pixels in red and blue stripes, each half a cell
/// tall, so that every cell of it draws as a half block.
fn picture(w: u32, h: u32) -> sqwrt_llm::Image {
    let pixels = image::RgbImage::from_fn(w, h, |_, y| image::Rgb(if (y / 10) % 2 == 0 { [220, 40, 40] } else { [40, 40, 220] }));
    let mut png = std::io::Cursor::new(Vec::new());
    pixels.write_to(&mut png, image::ImageFormat::Png).unwrap();
    sqwrt_llm::Image::from_bytes(png.get_ref()).unwrap()
}

#[tokio::test]
async fn pictures_show_in_tool_cards_over_the_prompt_and_big_on_a_click() {
    use serde_json::json;
    use sqwrt_protocol::{Event as CoreEvent, EventKind};

    let (mut app, main) = app_with_model();
    let ev = |app: &mut App, kind| app.on_event(CoreEvent { session: main, kind });
    typed(&mut app, "what is on the screen?");
    key(&mut app, KeyCode::Enter);
    ev(&mut app, EventKind::ToolCallBegin { call_id: "c1".into(), tool: "screenshot".into(), input: json!({}) });
    ev(&mut app, EventKind::ToolImages { call_id: "c1".into(), images: vec![picture(320, 160)] });
    ev(&mut app, EventKind::ToolCallEnd { call_id: "c1".into(), output: "a 320×160 picture".into(), is_error: false });
    ev(&mut app, EventKind::TurnComplete);

    // Half blocks stand in for the terminal's graphics here: the card
    // shows what the tool saw, under its line.
    let s = screen(&mut app);
    println!("{s}");
    let lines: Vec<&str> = s.lines().collect();
    let card = lines.iter().position(|l| l.contains("✓ screenshot")).unwrap();
    assert!(lines[card].ends_with("✓ screenshot  1 line") && lines[card + 1].starts_with("        ▀▀▀▀"), "the picture begins under the card's line:\n{s}");
    // Rows that are picture and nothing else but a frame around it.
    let pictured = |s: &str| s.lines().filter(|l| l.contains("▀▀▀▀▀▀▀▀") && l.chars().all(|c| "▀ │".contains(c))).count();
    let rows = pictured(&s);
    assert_eq!(rows, 8, "it is a thumbnail, not the whole screen");

    // A click on it shows it big; any key puts it away.
    let (x, y) = hit_spot(&app, Hit::Picture(2, 0));
    click(&mut app, x, y);
    assert!(matches!(app.overlay, Some(Overlay::Picture(_))));
    let big = screen(&mut app);
    println!("{big}");
    assert!(big.contains(" picture ") && pictured(&big) > rows, "{} rows of it", pictured(&big));
    key(&mut app, KeyCode::Char('x'));
    assert!(app.overlay.is_none() && app.input.is_empty(), "the key closed it and was not typed");

    // One that is waiting to go with the prompt stands over its name.
    app.attachments.push((super::app::image_label(1), picture(100, 60)));
    let s = screen(&mut app);
    println!("{s}");
    let lines: Vec<&str> = s.lines().collect();
    let name = lines.iter().position(|l| l.contains("[Image #1]")).unwrap();
    assert!(lines[name - 2].contains('▀') && lines[name - 4].contains('▀'), "three rows of it over the name:\n{s}");
    assert!(!lines[name - 1].contains('▀'), "and a line of air between them:\n{s}");
    let (x, y) = hit_spot(&app, Hit::Attachment(0));
    click(&mut app, x, y);
    assert!(matches!(app.overlay, Some(Overlay::Picture(_))));

    // What cannot be read as a picture is passed over, not drawn as noise.
    app.overlay = None;
    app.attachments[0].1.data = "bm90IGEgcGljdHVyZQ==".into();
    let s = screen(&mut app);
    assert!(s.contains("[Image #1]") && !s.lines().any(|l| l.contains("▀▀▀▀▀▀▀▀") && l.contains('│')), "{s}");
}

#[tokio::test]
async fn a_dropped_screenshot_is_attached_and_goes_with_the_prompt() {
    let store = store_using(&[("or", &["default"], &["claude"])], "or/claude");
    let mut app = app(store.clone());

    // A file manager drops a file:// URL with an escaped space.
    let png = store.dir().join("my shot.png");
    std::fs::write(&png, [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0]).unwrap();
    let url = format!("file://{}", png.display().to_string().replace(' ', "%20"));
    app.on_terminal(Event::Paste(url));
    assert_eq!(app.attachments.len(), 1);
    assert_eq!(app.input.text(), "[Image #1] ", "not the path but the picture's name is typed in");
    let s = screen(&mut app);
    println!("{s}");
    assert!(s.contains("attached my shot.png as [Image #1]"));

    // Not an image: the paste is text after all.
    let notes = store.dir().join("notes.txt");
    std::fs::write(&notes, "hi").unwrap();
    app.on_terminal(Event::Paste(notes.display().to_string()));
    assert_eq!(app.attachments.len(), 1);
    assert!(app.input.text().ends_with("notes.txt"));
    app.input.clear();
    key(&mut app, KeyCode::Char('x'));
    assert!(app.attachments.is_empty(), "its name went with the text, and the picture with its name");
    key(&mut app, KeyCode::Backspace);

    // Two in the middle of a prompt; backspace over the first's name takes
    // that one off, and the other goes as the first.
    typed(&mut app, "compare");
    app.on_terminal(Event::Paste(format!("'{}'", png.display())));
    typed(&mut app, "with");
    app.on_terminal(Event::Paste(png.display().to_string()));
    typed(&mut app, "please");
    assert_eq!(app.input.text(), "compare [Image #1] with [Image #2] please");
    assert_eq!(app.attachments.len(), 2);
    key(&mut app, KeyCode::Home);
    (0.."compare ".len() + 1).for_each(|_| key(&mut app, KeyCode::Right));
    key(&mut app, KeyCode::Backspace);
    assert_eq!(app.input.text(), "compare  with [Image #2] please");
    assert_eq!(app.attachments.iter().map(|(l, _)| l.as_str()).collect::<Vec<_>>(), ["[Image #2]"]);
    assert!(app.toast.as_ref().is_some_and(|t| t.text == "picture taken off"));
    key(&mut app, KeyCode::Enter);
    assert!(app.attachments.is_empty());
    let s = screen(&mut app);
    assert!(s.contains("› compare  with [Image #1] please"), "numbered as it goes: {s}");
}

#[tokio::test]
async fn a_tab_is_not_typed_into_the_prompt() {
    let mut app = app(store(&[]));
    typed(&mut app, "a");
    key(&mut app, KeyCode::Tab);
    assert_eq!(app.input.text(), "a");
}

#[tokio::test]
async fn a_long_search_keeps_the_cursor_in_its_box() {
    let mut app = app(store(&[]));
    app.on_terminal(Event::Key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL)));
    typed(&mut app, &"x".repeat(100));
    let mut term = Terminal::new(TestBackend::new(60, 20)).unwrap();
    term.draw(|f| view::draw(f, &mut app)).unwrap();
    // The box's border is at column 58, with a cell of padding inside it.
    let at = term.get_cursor_position().unwrap();
    assert_eq!(at.x, 56, "{at:?}");
}

// ── the language ────────────────────────────────────────────────────────

use crate::i18n::{self, Lang};

fn run(app: &mut App, line: &str) {
    typed(app, line);
    key(app, KeyCode::Enter);
}

fn settings_of(app: &App) -> String {
    std::fs::read_to_string(app.store.dir().join("settings.json")).unwrap_or_default()
}

#[tokio::test]
async fn lang_lists_the_languages_switches_the_screen_and_keeps_the_choice() {
    let _lang = i18n::scoped(Lang::En);
    let mut app = app(store(&[]));
    typed(&mut app, "/lang");
    key(&mut app, KeyCode::Enter);
    let s = screen(&mut app);
    assert!(matches!(app.overlay, Some(Overlay::Palette(_))), "{s}");
    assert!(s.contains("English  ●") && s.contains("Русский"), "each by its own name, the current one marked: {s}");
    assert!(s.contains(" Язык / Language ") && s.contains("a language…") && !s.contains("go to"), "a chooser of its own: {s}");

    key(&mut app, KeyCode::Down);
    key(&mut app, KeyCode::Enter);
    assert_eq!(i18n::get(), Lang::Ru);
    assert!(app.overlay.is_none());
    assert!(app.toast.as_ref().is_some_and(|t| t.text == "Язык: Русский"), "said in the new language");
    assert!(settings_of(&app).contains(r#""lang": "ru""#), "{}", settings_of(&app));
    // What is drawn from now on is Russian.
    typed(&mut app, "/");
    let s = screen(&mut app);
    assert!(s.contains("сменить модель") && !s.contains("switch model"), "{s}");
    app.input.clear();

    typed(&mut app, "/lang en");
    key(&mut app, KeyCode::Enter);
    assert_eq!(i18n::get(), Lang::En);
    assert!(app.toast.as_ref().is_some_and(|t| t.text == "Language: English"));
    assert!(settings_of(&app).contains(r#""lang": "en""#));
    typed(&mut app, "/");
    assert!(screen(&mut app).contains("switch model"));
}

#[tokio::test]
async fn lang_keeps_other_settings_and_switches_for_the_run_when_the_file_is_broken() {
    let _lang = i18n::scoped(Lang::En);
    let mut app = app(store(&[]));
    let path = app.store.dir().join("settings.json");
    std::fs::write(&path, r#"{ "lsp": { "enabled": false } }"#).unwrap();
    run(&mut app, "/lang Русский");
    assert_eq!(i18n::get(), Lang::Ru, "by its name too");
    let saved = settings_of(&app);
    assert!(saved.contains(r#""lang": "ru""#) && saved.contains(r#""enabled": false"#), "{saved}");

    std::fs::write(&path, "{ oops").unwrap();
    run(&mut app, "/lang en");
    assert_eq!(i18n::get(), Lang::En);
    assert!(app.toast.as_ref().is_some_and(|t| t.level == super::app::Level::Error && t.text.starts_with("Language: English for this run · not saved: ")));
    assert_eq!(settings_of(&app), "{ oops", "left as it was");

    run(&mut app, "/lang klingon");
    assert!(app.toast.as_ref().is_some_and(|t| t.text == "no language `klingon` · en (English), ru (Русский)"));
    assert_eq!(i18n::get(), Lang::En);
}

#[tokio::test]
async fn russian_toasts_notices_and_counts() {
    let _ru = i18n::scoped(Lang::Ru);
    let mut app = app(store(&[]));
    typed(&mut app, "hello");
    key(&mut app, KeyCode::Enter);
    assert!(screen(&mut app).contains("сначала добавьте провайдера — /providers"));
    app.input.clear();
    typed(&mut app, "/zzz");
    key(&mut app, KeyCode::Enter);
    assert!(app.toast.as_ref().is_some_and(|t| t.text == "неизвестная команда /zzz — /help"));
    key(&mut app, KeyCode::BackTab);
    assert!(app.toast.as_ref().is_some_and(|t| t.text.starts_with("авто-режим · выполняет безопасное")));
    let counts = [1, 2, 5, 11, 21, 104].map(|n| i18n::plural(n, "{} tool use", "{} tool uses"));
    assert_eq!(counts, [
        "1 вызов инструмента",
        "2 вызова инструментов",
        "5 вызовов инструментов",
        "11 вызовов инструментов",
        "21 вызов инструмента",
        "104 вызова инструментов"
    ]);
    assert_eq!(i18n::plural(3, "{} model", "{} models"), "3 модели");
    assert_eq!(crate::text::age(3 * 3600), "3 ч назад");
    assert_eq!(crate::front::question("edit"), "разрешить edit?");
    run(&mut app, "/rewind");
    let s = screen(&mut app);
    assert!(s.contains("эта сессия") && s.contains("пока некуда откатываться"), "{s}");
}

#[tokio::test]
async fn always_saves_the_suggested_rules_for_the_project() {
    use serde_json::json;
    use sqwrt_protocol::{Event as CoreEvent, EventKind};

    let (mut app, main) = app_with_model();
    let suggested = vec!["bash(cargo build *)".to_owned()];
    let kind = EventKind::ApprovalRequest { call_id: "c1".into(), tool: "bash".into(), input: json!({ "command": "cargo build" }), reason: None, suggested, forced: false };
    app.on_event(CoreEvent { session: main, kind });
    key(&mut app, KeyCode::Char('a'));
    assert!(matches!(app.entries.last().unwrap().kind, EntryKind::Tool { state: ToolState::Running, .. }));
    assert_eq!(app.toast.as_ref().map(|t| t.text.as_str()), Some("always allowed: bash(cargo build *)"));
    assert_eq!(app.rules.shared().read().unwrap().allow[0].text(), "bash(cargo build *)", "running sessions have it at once");
    let settings = crate::settings::load(app.store.dir()).unwrap();
    let root = crate::settings::project_key(app.rules.root());
    assert_eq!(settings.permissions.projects[&root].allow, ["bash(cargo build *)"]);
}

// ── /permissions ────────────────────────────────────────────────────────

/// What the settings hold now.
fn saved(app: &App) -> crate::settings::Settings {
    crate::settings::read(app.store.dir()).unwrap()
}

/// The verdict a session's policy gives a command in default mode.
fn verdict(app: &App, command: &str) -> sqwrt_core::Verdict {
    let tools = sqwrt_tools::ToolRegistry::builtins();
    let bash = tools.get("bash").unwrap();
    let policy = sqwrt_core::Policy::with_rules(app.rules.shared());
    let input = serde_json::json!({ "command": command });
    let decision = policy.decide(bash.as_ref(), &input, sqwrt_protocol::Mode::Default, &app.cwd, &Default::default(), &Default::default());
    decision.verdict
}

#[tokio::test]
async fn rules_are_added_moved_and_deleted_and_the_next_call_finds_them() {
    use sqwrt_core::Verdict;
    let mut app = app(store(&[]));
    let root = crate::settings::project_key(app.rules.root());
    assert_eq!(verdict(&app, "npm test -w"), Verdict::Ask);
    run(&mut app, "/permissions");
    assert_eq!(on_screen(&app).map(|(t, _)| t), Some(Tab::Rules));
    let s = screen(&mut app);
    assert!(s.contains("this project") && s.contains("all projects") && s.contains("a adds one"), "{s}");

    // Written, read, refused while it does not read, then kept.
    key(&mut app, KeyCode::Char('a'));
    typed(&mut app, "bash(npm test");
    key(&mut app, KeyCode::Enter);
    let s = screen(&mut app);
    println!("{s}");
    assert!(s.contains("allow · this project › bash(npm test") && s.contains("the pattern must end with `)`"), "{s}");
    typed(&mut app, " *)");
    key(&mut app, KeyCode::Enter);
    assert_eq!(saved(&app).permissions.projects[&root].allow, ["bash(npm test *)"]);
    assert_eq!(verdict(&app, "npm test -w"), Verdict::Allow, "the next call runs without asking");
    let s = screen(&mut app);
    println!("{s}");
    assert!(s.contains("› allow  bash(npm test *)") && s.contains("commands that start with npm test"), "selected, and said in words:\n{s}");

    // m moves it to the next list, p to every project.
    key(&mut app, KeyCode::Char('m'));
    let p = saved(&app).permissions;
    assert_eq!((p.projects[&root].allow.len(), p.projects[&root].ask.as_slice()), (0, &["bash(npm test *)".to_owned()][..]));
    assert_eq!(verdict(&app, "npm test -w"), Verdict::Ask);
    key(&mut app, KeyCode::Char('p'));
    let p = saved(&app).permissions;
    assert_eq!((p.ask.as_slice(), p.projects[&root].ask.len()), (&["bash(npm test *)".to_owned()][..], 0));
    assert!(screen(&mut app).contains("› ask  bash(npm test *)"), "the selection follows it");

    // d asks once, the second d deletes.
    key(&mut app, KeyCode::Char('d'));
    assert!(screen(&mut app).contains("press d again to delete it"));
    assert!(!saved(&app).permissions.ask.is_empty());
    key(&mut app, KeyCode::Char('d'));
    assert!(saved(&app).permissions.ask.is_empty() && app.rules.shared().read().unwrap().is_empty());

    // In the box tab picks the list and shift+tab the place.
    key(&mut app, KeyCode::Char('a'));
    key(&mut app, KeyCode::Tab);
    key(&mut app, KeyCode::Tab);
    app.on_terminal(Event::Key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT)));
    assert!(screen(&mut app).contains("deny · all projects ›"));
    app.on_terminal(Event::Paste("bash(rm -rf *)".into()));
    key(&mut app, KeyCode::Enter);
    assert_eq!(saved(&app).permissions.deny, ["bash(rm -rf *)"]);
    assert_eq!(verdict(&app, "rm -rf /tmp/x"), Verdict::Deny);
    // Esc lets the box go without keeping anything, and then the screen.
    key(&mut app, KeyCode::Char('a'));
    typed(&mut app, "web_search");
    key(&mut app, KeyCode::Esc);
    assert!(saved(&app).permissions.projects[&root].allow.is_empty() && app.overlay.is_some());
    key(&mut app, KeyCode::Esc);
    assert!(app.overlay.is_none());
}

#[tokio::test]
async fn this_sessions_rules_show_with_the_saved_ones() {
    let (mut app, _) = app_with_model();
    asked(&mut app, "c1", "cargo test", &["bash(cargo test *)"], false);
    key(&mut app, KeyCode::Char('s'));
    run(&mut app, "/permissions");
    let s = screen(&mut app);
    println!("{s}");
    assert!(s.contains("this session · 1") && s.contains("bash(cargo test *)"), "{s}");
    // They are not the settings': d leaves them, a click twice says why.
    key(&mut app, KeyCode::Char('d'));
    key(&mut app, KeyCode::Char('d'));
    let (x, y) = hit_spot(&app, Hit::Row(0));
    click(&mut app, x, y);
    click(&mut app, x, y);
    assert!(app.toast.as_ref().is_some_and(|t| t.text.contains("end with it")));
    assert_eq!(app.session_rules, ["bash(cargo test *)"]);
}

#[tokio::test]
async fn sandbox_switches_and_lists_write_the_settings() {
    let mut app = app(store(&[]));
    run(&mut app, "/sandbox");
    assert_eq!(on_screen(&app), Some((Tab::Sandbox, 0)), "the sandbox is a tab of /permissions");
    let s = screen(&mut app);
    println!("{s}");
    assert!(s.contains("● sandbox for commands") && s.contains("● network for commands"), "{s}");
    assert!(s.contains("Linux, with Landlock"), "what it is, under it:\n{s}");

    key(&mut app, KeyCode::Down);
    assert!(screen(&mut app).contains("localhost included"));
    key(&mut app, KeyCode::Char(' '));
    assert!(!saved(&app).sandbox.network);
    assert!(app.toast.as_ref().is_some_and(|t| t.text.starts_with("saved · ")));
    assert!(screen(&mut app).contains("○ network for commands"));
    // A click switches too.
    let (x, y) = hit_spot(&app, Hit::Row(3));
    click(&mut app, x, y);
    assert!(!saved(&app).lsp.enabled);

    // The row under a list adds to it.
    key(&mut app, KeyCode::Down);
    assert!(screen(&mut app).contains("› + add a folder"));
    key(&mut app, KeyCode::Enter);
    key(&mut app, KeyCode::Enter);
    assert!(screen(&mut app).contains("write it first"));
    typed(&mut app, "~/notes");
    key(&mut app, KeyCode::Enter);
    assert_eq!(saved(&app).sandbox.writable, ["~/notes"]);
    assert!(screen(&mut app).contains("› ~/notes"));
    key(&mut app, KeyCode::Delete);
    key(&mut app, KeyCode::Delete);
    assert!(saved(&app).sandbox.writable.is_empty());
}

#[tokio::test]
async fn a_system_without_a_sandbox_says_so_and_still_keeps_the_settings() {
    let mut app = app(store(&[]));
    app.sandbox = Err(crate::sandbox::Off::System);
    run(&mut app, "/sandbox");
    let s = screen(&mut app);
    println!("{s}");
    assert!(s.contains("⚠ there is no sandbox on this system — the settings are kept and") && s.contains("take effect on Linux"), "{s}");
    key(&mut app, KeyCode::Enter);
    assert!(!saved(&app).sandbox.enabled);
    assert_eq!(app.toast.as_ref().map(|t| t.text.as_str()), Some("saved · there is no sandbox on this system: it takes effect on Linux"));
}

#[tokio::test]
async fn broken_settings_are_shown_and_nothing_is_changed() {
    let mut app = app(store(&[]));
    std::fs::create_dir_all(app.store.dir()).unwrap();
    std::fs::write(app.store.dir().join("settings.json"), "{ \"sandbox\": { \"netwrk\": false } }").unwrap();
    run(&mut app, "/permissions");
    let s = screen(&mut app);
    println!("{s}");
    assert!(s.contains("settings.json is broken, so nothing here can be changed"), "{s}");
    key(&mut app, KeyCode::Char('a'));
    let editing = matches!(&app.overlay, Some(Overlay::Screen(s)) if s.editing.is_some());
    assert!(!editing && app.toast.as_ref().is_some_and(|t| t.level == super::app::Level::Error));
    key(&mut app, KeyCode::Right);
    key(&mut app, KeyCode::Char(' '));
    assert_eq!(settings_of(&app), "{ \"sandbox\": { \"netwrk\": false } }", "left as it was");
}
