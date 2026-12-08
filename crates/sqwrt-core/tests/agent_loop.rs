use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::future::BoxFuture;
use futures::stream::{self, BoxStream, StreamExt};
use sqwrt_core::{Agent, Journal, Policy, SessionHandle};
use sqwrt_llm::{
    ContentBlock, Effort, LlmError, Message, Provider, Reasoning, ReasoningFormat, Request, Role, StopReason, StreamEvent,
    Tokens,
};
use sqwrt_protocol::{ApprovalDecision, Event, EventKind, Mode, Op, SessionId};
use sqwrt_tools::{ToolContext, ToolRegistry};
use serde_json::json;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

/// Replays one scripted response per request and records every request it saw.
struct Scripted {
    responses: Mutex<VecDeque<Vec<StreamEvent>>>,
    requests: Arc<Mutex<Vec<Request>>>,
}

impl Provider for Scripted {
    fn name(&self) -> &str {
        "scripted"
    }

    fn stream(&self, request: Request) -> BoxStream<'static, Result<StreamEvent, LlmError>> {
        self.requests.lock().unwrap().push(request);
        let events = self.responses.lock().unwrap().pop_front().expect("unexpected request");
        // `Other("overflow")` stands for the API refusing a prompt that is too
        // long, `Other("cut")` for a connection that broke mid-answer.
        stream::iter(events.into_iter().map(|e| match e {
            StreamEvent::Done { stop: StopReason::Other(o) } if o == "overflow" => {
                Err(LlmError::Api { status: 400, body: "prompt is too long: 300000 tokens > 200000 maximum".into() })
            }
            StreamEvent::Done { stop: StopReason::Other(o) } if o == "cut" => {
                Err(LlmError::Transport("the stream ended before the message did".into()))
            }
            e => Ok(e),
        }))
        .boxed()
    }
}

fn text(t: &str) -> StreamEvent {
    StreamEvent::TextDelta(t.into())
}

fn done(stop: StopReason) -> StreamEvent {
    StreamEvent::Done { stop }
}

fn tool_use(id: &str, name: &str, input: serde_json::Value) -> StreamEvent {
    StreamEvent::ToolUse { id: id.into(), name: name.into(), input }
}

fn start(
    responses: Vec<Vec<StreamEvent>>,
) -> (SessionHandle, UnboundedReceiver<Event>, Arc<Mutex<Vec<Request>>>) {
    let (agent, requests) = agent(responses, None);
    let (tx, rx) = unbounded_channel();
    (agent.spawn(tx, None), rx, requests)
}

/// Keeps what a session's journal is told, each kind apart.
#[derive(Default)]
struct Heard {
    messages: Mutex<Vec<(SessionId, Message)>>,
    /// The reasons of turns that ended early.
    aborts: Mutex<Vec<String>>,
    /// The lengths the conversation was rewound to.
    rewinds: Mutex<Vec<usize>>,
    names: Mutex<Vec<(SessionId, String)>>,
    /// Who spent, on which model, how many input tokens.
    spends: Mutex<Vec<(SessionId, String, u64)>>,
}

impl Journal for Heard {
    fn record(&self, session: SessionId, message: &Message) {
        self.messages.lock().unwrap().push((session, message.clone()));
    }

    fn aborted(&self, _: SessionId, reason: &str) {
        self.aborts.lock().unwrap().push(reason.into());
    }

    fn rewound(&self, _: SessionId, len: usize) {
        self.rewinds.lock().unwrap().push(len);
    }

    fn titled(&self, session: SessionId, title: &str) {
        self.names.lock().unwrap().push((session, title.to_owned()));
    }

    fn spent(&self, session: SessionId, model: &str, tokens: Tokens) {
        self.spends.lock().unwrap().push((session, model.to_owned(), tokens.input));
    }
}

fn agent(
    responses: Vec<Vec<StreamEvent>>,
    journal: Option<Arc<dyn Journal>>,
) -> (Agent, Arc<Mutex<Vec<Request>>>) {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let agent = Agent {
        provider: Arc::new(Scripted {
            responses: Mutex::new(responses.into()),
            requests: requests.clone(),
        }),
        model: "test-model".into(),
        resolver: None,
        tools: ToolRegistry::builtins(),
        policy: Policy::default(),
        system: None,
        ctx: ToolContext::new(PathBuf::from(env!("CARGO_MANIFEST_DIR"))),
        max_tokens: 1024,
        effort: None,
        journal,
        mode: Mode::Default,
        context_window: None,
        hooks: None,
        approved: Default::default(),
        checkpoints: None,
        vision: None,
        titles: false,
    };
    (agent, requests)
}

#[tokio::test]
async fn journal_records_the_conversation_and_resume_continues_it() {
    let memory = Arc::new(Heard::default());
    let (a, _) = agent(vec![vec![text("hi there"), done(StopReason::EndTurn)]], Some(memory.clone()));
    let (tx, mut rx) = unbounded_channel();
    let s = a.spawn(tx, None);
    next(&mut rx).await;
    s.ops.send(Op::UserInput { text: "hello".into(), images: vec![] }).unwrap();
    until_turn_end(&mut rx).await;

    let saved: Vec<_> = memory.messages.lock().unwrap().clone();
    assert_eq!(saved.len(), 2);
    assert!(saved.iter().all(|(id, _)| *id == s.id));
    assert_eq!(saved[0].1, Message::user_text("hello"));

    // A resumed session sends the old history first and keeps journaling under the same id.
    let history: Vec<Message> = saved.into_iter().map(|(_, m)| m).collect();
    let (b, requests) = agent(vec![vec![text("again"), done(StopReason::EndTurn)]], Some(memory.clone()));
    let (tx, mut rx) = unbounded_channel();
    let r = b.resume(tx, s.id, history);
    assert_eq!(r.id, s.id);
    next(&mut rx).await;
    r.ops.send(Op::UserInput { text: "more".into(), images: vec![] }).unwrap();
    until_turn_end(&mut rx).await;
    assert_eq!(requests.lock().unwrap()[0].messages.len(), 3);
    assert_eq!(memory.messages.lock().unwrap().len(), 4);
}

/// The next event, skipping context and token usage reports.
async fn next(rx: &mut UnboundedReceiver<Event>) -> EventKind {
    loop {
        match next_any(rx).await {
            EventKind::Usage { .. } | EventKind::Tokens { .. } | EventKind::Checkpoint { .. } => continue,
            ev => return ev,
        }
    }
}

async fn next_any(rx: &mut UnboundedReceiver<Event>) -> EventKind {
    tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("timed out waiting for event")
        .expect("event bus closed")
        .kind
}

/// Collect events until the turn ends, without usage reports.
async fn until_turn_end(rx: &mut UnboundedReceiver<Event>) -> Vec<EventKind> {
    let mut all = until_turn_end_all(rx).await;
    all.retain(|e| !matches!(e, EventKind::Usage { .. } | EventKind::Checkpoint { .. }));
    all
}

/// Every session's events until `session`'s turn ends: its subagents' come between.
async fn until_turn_of(session: SessionId, rx: &mut UnboundedReceiver<Event>) -> Vec<Event> {
    let mut out = Vec::new();
    loop {
        let ev = tokio::time::timeout(Duration::from_secs(5), rx.recv()).await.expect("stuck").unwrap();
        let end = ev.session == session && matches!(ev.kind, EventKind::TurnComplete | EventKind::TurnAborted { .. });
        out.push(ev);
        if end {
            return out;
        }
    }
}

async fn until_turn_end_all(rx: &mut UnboundedReceiver<Event>) -> Vec<EventKind> {
    let mut out = Vec::new();
    loop {
        let ev = next_any(rx).await;
        let end = matches!(ev, EventKind::TurnComplete | EventKind::TurnAborted { .. });
        out.push(ev);
        if end {
            return out;
        }
    }
}

#[tokio::test]
async fn text_only_turn() {
    let (s, mut rx, _) = start(vec![vec![text("hel"), text("lo"), done(StopReason::EndTurn)]]);
    assert_eq!(next(&mut rx).await, EventKind::SessionStarted { parent: None, call_id: None });

    s.ops.send(Op::UserInput { text: "hi".into(), images: vec![] }).unwrap();
    assert_eq!(
        until_turn_end(&mut rx).await,
        vec![
            EventKind::TextDelta { text: "hel".into() },
            EventKind::TextDelta { text: "lo".into() },
            EventKind::TurnComplete,
        ]
    );
}

#[tokio::test]
async fn read_only_tool_runs_without_approval_and_result_is_fed_back() {
    let (s, mut rx, requests) = start(vec![
        vec![tool_use("c1", "read_file", json!({ "path": "Cargo.toml", "limit": 2 })), done(StopReason::ToolUse)],
        vec![text("done"), done(StopReason::EndTurn)],
    ]);
    next(&mut rx).await;
    s.ops.send(Op::UserInput { text: "read it".into(), images: vec![] }).unwrap();

    let events = until_turn_end(&mut rx).await;
    assert!(matches!(&events[0], EventKind::ToolCallBegin { tool, .. } if tool == "read_file"));
    assert!(
        matches!(&events[1], EventKind::ToolCallEnd { output, is_error: false, .. } if output.contains("[package]"))
    );
    assert_eq!(events[2..], [EventKind::TextDelta { text: "done".into() }, EventKind::TurnComplete]);

    let requests = requests.lock().unwrap();
    let last = requests[1].messages.last().unwrap();
    assert_eq!(last.role, Role::User);
    assert!(matches!(&last.content[0], ContentBlock::ToolResult { tool_use_id, is_error: false, .. } if tool_use_id == "c1"));
}

/// Notes where each request's conversation lives, and holds the request
/// until its stream is dropped, as a provider does.
struct Addresses {
    inner: Arc<dyn Provider>,
    seen: Arc<Mutex<Vec<usize>>>,
}

impl Provider for Addresses {
    fn name(&self) -> &str {
        "addresses"
    }

    fn stream(&self, request: Request) -> BoxStream<'static, Result<StreamEvent, LlmError>> {
        self.seen.lock().unwrap().push(Arc::as_ptr(&request.messages) as usize);
        let events = self.inner.stream(Request { messages: Default::default(), ..request.clone() });
        events.map(move |e| {
            let _held = &request;
            e
        })
        .boxed()
    }
}

#[tokio::test]
async fn the_history_grows_in_place_instead_of_being_copied_per_request() {
    let (mut agent, _) = agent(
        vec![
            vec![tool_use("c1", "read_file", json!({ "path": "Cargo.toml", "limit": 2 })), done(StopReason::ToolUse)],
            vec![text("done"), done(StopReason::EndTurn)],
            vec![text("again"), done(StopReason::EndTurn)],
        ],
        None,
    );
    let seen = Arc::new(Mutex::new(Vec::new()));
    agent.provider = Arc::new(Addresses { inner: agent.provider, seen: seen.clone() });
    let (tx, mut rx) = unbounded_channel();
    let s = agent.spawn(tx, None);
    next(&mut rx).await;
    for prompt in ["read it", "and again"] {
        s.ops.send(Op::UserInput { text: prompt.into(), images: vec![] }).unwrap();
        until_turn_end(&mut rx).await;
    }
    // A copy would be made while the request before still held the old
    // one, so it could not land at the same address.
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 3);
    assert!(seen.iter().all(|a| *a == seen[0]), "every request was handed the one history: {seen:?}");
}

#[tokio::test]
async fn exec_tool_asks_and_denial_is_reported_to_model() {
    let (s, mut rx, requests) = start(vec![
        vec![tool_use("c1", "bash", json!({ "command": "echo nope" })), done(StopReason::ToolUse)],
        vec![text("ok"), done(StopReason::EndTurn)],
    ]);
    next(&mut rx).await;
    s.ops.send(Op::UserInput { text: "run".into(), images: vec![] }).unwrap();

    assert!(matches!(next(&mut rx).await, EventKind::ApprovalRequest { call_id, .. } if call_id == "c1"));
    s.ops
        .send(Op::Approval { call_id: "c1".into(), decision: ApprovalDecision::Deny })
        .unwrap();

    let events = until_turn_end(&mut rx).await;
    assert!(matches!(&events[0], EventKind::ToolCallEnd { is_error: true, output, .. } if output == "denied by user"));
    assert_eq!(events.last(), Some(&EventKind::TurnComplete));
    assert_eq!(requests.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn approve_for_session_skips_later_prompts() {
    let (s, mut rx, _) = start(vec![
        vec![tool_use("c1", "bash", json!({ "command": "echo one" })), done(StopReason::ToolUse)],
        vec![tool_use("c2", "bash", json!({ "command": "echo two" })), done(StopReason::ToolUse)],
        vec![text("done"), done(StopReason::EndTurn)],
    ]);
    next(&mut rx).await;
    s.ops.send(Op::UserInput { text: "go".into(), images: vec![] }).unwrap();

    assert!(matches!(next(&mut rx).await, EventKind::ApprovalRequest { .. }));
    s.ops
        .send(Op::Approval { call_id: "c1".into(), decision: ApprovalDecision::Always { rules: vec![], save: false } })
        .unwrap();

    let events = until_turn_end(&mut rx).await;
    assert!(!events.iter().any(|e| matches!(e, EventKind::ApprovalRequest { .. })));
    let outputs: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            EventKind::ToolCallEnd { output, .. } => Some(output.trim()),
            _ => None,
        })
        .collect();
    assert_eq!(outputs, ["one", "two"]);
}

#[tokio::test]
async fn always_with_rules_allows_the_calls_they_match_and_still_asks_for_others() {
    let (s, mut rx, _) = start(vec![
        vec![tool_use("c1", "bash", json!({ "command": "echo one" })), done(StopReason::ToolUse)],
        vec![tool_use("c2", "bash", json!({ "command": "echo two" })), done(StopReason::ToolUse)],
        vec![tool_use("c3", "bash", json!({ "command": "git --version" })), done(StopReason::ToolUse)],
        vec![text("done"), done(StopReason::EndTurn)],
    ]);
    next(&mut rx).await;
    s.ops.send(Op::UserInput { text: "go".into(), images: vec![] }).unwrap();

    let suggested = match next(&mut rx).await {
        EventKind::ApprovalRequest { call_id, suggested, .. } if call_id == "c1" => suggested,
        other => panic!("expected a question, got {other:?}"),
    };
    assert_eq!(suggested, ["bash(echo *)"]);
    let decision = ApprovalDecision::Always { rules: suggested, save: true };
    s.ops.send(Op::Approval { call_id: "c1".into(), decision }).unwrap();

    let asked = loop {
        match next(&mut rx).await {
            EventKind::ApprovalRequest { call_id, .. } => break call_id,
            EventKind::TurnComplete | EventKind::TurnAborted { .. } => panic!("git was not asked about"),
            _ => {}
        }
    };
    assert_eq!(asked, "c3", "echo two ran on the rule");
    s.ops.send(Op::Approval { call_id: "c3".into(), decision: ApprovalDecision::Deny }).unwrap();
    assert_eq!(until_turn_end(&mut rx).await.last(), Some(&EventKind::TurnComplete));
}

#[tokio::test]
async fn interrupt_while_awaiting_approval_aborts_turn_and_keeps_history_valid() {
    let (s, mut rx, requests) = start(vec![
        vec![
            tool_use("c1", "bash", json!({ "command": "true" })),
            tool_use("c2", "bash", json!({ "command": "true" })),
            done(StopReason::ToolUse),
        ],
        vec![text("again"), done(StopReason::EndTurn)],
    ]);
    next(&mut rx).await;
    s.ops.send(Op::UserInput { text: "go".into(), images: vec![] }).unwrap();
    assert!(matches!(next(&mut rx).await, EventKind::ApprovalRequest { .. }));

    s.ops.send(Op::Interrupt).unwrap();
    assert_eq!(until_turn_end(&mut rx).await.last(), Some(&EventKind::TurnAborted { reason: "interrupted".into() }));

    // Next turn must carry a tool_result for every tool_use.
    s.ops.send(Op::UserInput { text: "continue".into(), images: vec![] }).unwrap();
    until_turn_end(&mut rx).await;
    let requests = requests.lock().unwrap();
    let results = &requests[1].messages[2];
    assert_eq!(results.role, Role::User);
    assert_eq!(results.content.len(), 2);
}

/// Runs `cmd` once in `mode`; returns the events of that turn.
async fn in_mode(mode: Mode, cmd: &str) -> (SessionHandle, UnboundedReceiver<Event>, Vec<EventKind>, Arc<Mutex<Vec<Request>>>) {
    let (s, mut rx, requests) = start(vec![
        vec![tool_use("c1", "bash", json!({ "command": cmd })), done(StopReason::ToolUse)],
        vec![text("ok"), done(StopReason::EndTurn)],
    ]);
    next(&mut rx).await;
    s.ops.send(Op::SetMode { mode }).unwrap();
    assert_eq!(next(&mut rx).await, EventKind::ModeChanged { mode });
    s.ops.send(Op::UserInput { text: "go".into(), images: vec![] }).unwrap();
    let first = next(&mut rx).await;
    let mut events = vec![first];
    if !matches!(events[0], EventKind::ApprovalRequest { .. }) {
        events.extend(until_turn_end(&mut rx).await);
    }
    (s, rx, events, requests)
}

#[tokio::test]
async fn bypass_runs_without_asking() {
    let (_s, _rx, events, _) = in_mode(Mode::Bypass, "echo free").await;
    assert!(matches!(&events[0], EventKind::ToolCallBegin { .. }));
    assert!(events.iter().any(|e| matches!(e, EventKind::ToolCallEnd { output, .. } if output.trim() == "free")));
}

#[tokio::test]
async fn plan_refuses_commands_and_tells_the_model() {
    let (_s, _rx, events, requests) = in_mode(Mode::Plan, "echo nope").await;
    assert!(matches!(&events[0], EventKind::ToolCallEnd { is_error: true, output, .. } if output.starts_with("plan mode is on")));
    let requests = requests.lock().unwrap();
    assert!(requests[0].system.as_deref().unwrap().contains("Plan mode is on"));
}

#[tokio::test]
async fn auto_runs_safe_commands_and_asks_with_a_reason() {
    let (_s, _rx, events, _) = in_mode(Mode::Auto, "echo safe").await;
    assert!(matches!(&events[0], EventKind::ToolCallBegin { .. }));

    let (s, mut rx, events, _) = in_mode(Mode::Auto, "rm -rf build").await;
    assert!(matches!(&events[0], EventKind::ApprovalRequest { reason: Some(r), .. } if r == "rm -r"));
    s.ops.send(Op::Approval { call_id: "c1".into(), decision: ApprovalDecision::Deny }).unwrap();
    until_turn_end(&mut rx).await;
}

#[tokio::test]
async fn switching_to_bypass_mid_turn_skips_later_prompts() {
    let (s, mut rx, _) = start(vec![
        vec![tool_use("c1", "bash", json!({ "command": "echo one" })), done(StopReason::ToolUse)],
        vec![tool_use("c2", "bash", json!({ "command": "echo two" })), done(StopReason::ToolUse)],
        vec![text("done"), done(StopReason::EndTurn)],
    ]);
    next(&mut rx).await;
    s.ops.send(Op::UserInput { text: "go".into(), images: vec![] }).unwrap();
    assert!(matches!(next(&mut rx).await, EventKind::ApprovalRequest { .. }));
    s.ops.send(Op::SetMode { mode: Mode::Bypass }).unwrap();
    assert_eq!(next(&mut rx).await, EventKind::ModeChanged { mode: Mode::Bypass });
    s.ops.send(Op::Approval { call_id: "c1".into(), decision: ApprovalDecision::Approve }).unwrap();
    let events = until_turn_end(&mut rx).await;
    assert!(!events.iter().any(|e| matches!(e, EventKind::ApprovalRequest { .. })));
}

fn texts(m: &Message) -> String {
    m.content.iter().filter_map(|b| if let ContentBlock::Text { text } = b { Some(text.as_str()) } else { None }).collect()
}

#[tokio::test]
async fn compacts_before_the_window_fills_and_carries_on() {
    let (mut a, requests) = agent(
        vec![
            vec![text("read it all"), StreamEvent::Usage(Tokens { input: 850, output: 20, ..Default::default() }), done(StopReason::EndTurn)],
            // The summary request, then the real one.
            vec![
                text("SUMMARY: user wants X"),
                StreamEvent::Usage(Tokens { input: 900, output: 30, cache_read: 800, cache_write: 0 }),
                done(StopReason::EndTurn),
            ],
            vec![text("continuing"), StreamEvent::Usage(Tokens { input: 60, output: 5, ..Default::default() }), done(StopReason::EndTurn)],
        ],
        None,
    );
    // A window this small has no room for tool definitions.
    a.context_window = Some(1000);
    a.tools = ToolRegistry::new();
    let (tx, mut rx) = unbounded_channel();
    let s = a.spawn(tx, None);
    next(&mut rx).await;
    s.ops.send(Op::UserInput { text: "first".into(), images: vec![] }).unwrap();
    let events = until_turn_end_all(&mut rx).await;
    assert!(events.contains(&EventKind::Usage { used: 870, window: 1000 }), "{events:?}");

    s.ops.send(Op::UserInput { text: "now do X".into(), images: vec![] }).unwrap();
    let events = until_turn_end(&mut rx).await;
    assert!(events.contains(&EventKind::Compacting));
    assert!(events.contains(&EventKind::Compacted { summary: "SUMMARY: user wants X".into() }));
    assert_eq!(events.last(), Some(&EventKind::TurnComplete));
    // Each response says what it took, the summary too.
    let spent: Vec<_> = events.iter().filter(|e| matches!(e, EventKind::Tokens { .. })).collect();
    assert_eq!(
        spent,
        [
            &EventKind::Tokens { input: 900, output: 30, cache_read: 800, cache_write: 0 },
            &EventKind::Tokens { input: 60, output: 5, cache_read: 0, cache_write: 0 },
        ]
    );

    let reqs = requests.lock().unwrap();
    assert!(reqs[1].tools.is_empty(), "the summary request offers no tools");
    assert!(texts(reqs[1].messages.last().unwrap()).contains("summary of the conversation"));
    assert_eq!(reqs[2].messages.len(), 1, "the summary replaced the history");
    let replaced = texts(&reqs[2].messages[0]);
    assert!(replaced.contains("SUMMARY: user wants X") && replaced.contains("<request>\nnow do X\n</request>"), "{replaced}");
}

#[tokio::test]
async fn compaction_leaves_room_for_the_reply() {
    let (mut a, _) = agent(
        vec![
            vec![text("read"), StreamEvent::Usage(Tokens { input: 50_000, output: 20, ..Default::default() }), done(StopReason::EndTurn)],
            vec![text("SUMMARY"), done(StopReason::EndTurn)],
            vec![text("continuing"), done(StopReason::EndTurn)],
        ],
        None,
    );
    // Half the window is used, but at this effort a reply may take 64k of the 100k.
    a.context_window = Some(100_000);
    a.effort = Some(sqwrt_llm::Effort::Max);
    let (tx, mut rx) = unbounded_channel();
    let s = a.spawn(tx, None);
    next(&mut rx).await;
    s.ops.send(Op::UserInput { text: "first".into(), images: vec![] }).unwrap();
    until_turn_end(&mut rx).await;
    s.ops.send(Op::UserInput { text: "go on".into(), images: vec![] }).unwrap();
    let events = until_turn_end(&mut rx).await;
    assert!(events.contains(&EventKind::Compacted { summary: "SUMMARY".into() }), "{events:?}");
}

#[tokio::test]
async fn compact_op_and_overflow_errors_compact_too() {
    let memory = Arc::new(Heard::default());
    let (a, requests) = agent(
        vec![
            vec![text("hello"), done(StopReason::EndTurn)],
            // /compact with a focus.
            vec![text("S1"), done(StopReason::EndTurn)],
            // Next prompt overflows, gets compacted and is retried.
            vec![done(StopReason::Other("overflow".into()))],
            vec![text("S2"), done(StopReason::EndTurn)],
            vec![text("fits now"), done(StopReason::EndTurn)],
        ],
        Some(memory.clone()),
    );
    let (tx, mut rx) = unbounded_channel();
    let s = a.spawn(tx, None);
    next(&mut rx).await;
    s.ops.send(Op::UserInput { text: "hi".into(), images: vec![] }).unwrap();
    until_turn_end(&mut rx).await;

    s.ops.send(Op::Compact { focus: Some("the API design".into()) }).unwrap();
    let events = until_turn_end(&mut rx).await;
    assert!(events.contains(&EventKind::Compacted { summary: "S1".into() }));
    assert_eq!(events.last(), Some(&EventKind::TurnComplete));
    assert!(texts(requests.lock().unwrap()[1].messages.last().unwrap()).contains("Pay particular attention to: the API design"));

    s.ops.send(Op::UserInput { text: "big one".into(), images: vec![] }).unwrap();
    let events = until_turn_end(&mut rx).await;
    assert_eq!(events.last(), Some(&EventKind::TurnComplete), "{events:?}");
    let reqs = requests.lock().unwrap();
    // Between turns the summary is followed by an assistant reply; the
    // prompt after it goes out as usual.
    assert_eq!(reqs[2].messages.len(), 3);
    assert_eq!(reqs[4].messages.len(), 1);
    assert!(texts(&reqs[4].messages[0]).contains("S2"));
    drop(reqs);
    assert_eq!(memory.messages.lock().unwrap().len(), 4, "messages are journaled; compactions go through `compacted`");
}

/// Hooks scripted in Rust: what a set of shell hooks could answer.
struct FakeHooks(Mutex<Vec<String>>);

impl sqwrt_core::Hooks for FakeHooks {
    fn run<'a>(&'a self, _: SessionId, event: sqwrt_core::HookEvent<'a>) -> futures::future::BoxFuture<'a, sqwrt_core::HookOutcome> {
        use sqwrt_core::{HookEvent, HookOutcome, Permission};
        self.0.lock().unwrap().push(event.name().to_owned());
        let out = match event {
            HookEvent::SessionStart { .. } => HookOutcome { context: vec!["branch: main".into()], ..Default::default() },
            HookEvent::UserPromptSubmit { prompt: "forbidden" } => {
                HookOutcome { block: Some("not that".into()), ..Default::default() }
            }
            HookEvent::UserPromptSubmit { .. } => HookOutcome { context: vec!["it is tuesday".into()], ..Default::default() },
            HookEvent::PreToolUse { tool: "bash", .. } => HookOutcome {
                permission: Some(Permission::Deny("no shell today".into())),
                notes: vec![("guarded".into(), false)],
                ..Default::default()
            },
            HookEvent::PreToolUse { .. } => HookOutcome { permission: Some(Permission::Allow), ..Default::default() },
            HookEvent::PostToolUse { .. } => HookOutcome { context: vec!["lint: clean".into()], ..Default::default() },
            HookEvent::Stop { active: false } => HookOutcome { block: Some("run the tests".into()), ..Default::default() },
            _ => HookOutcome::default(),
        };
        Box::pin(async move { out })
    }
}

#[tokio::test]
async fn hooks_shape_prompts_tools_and_stopping() {
    let (mut a, requests) = agent(
        vec![
            vec![
                tool_use("c1", "bash", json!({ "command": "ls" })),
                tool_use("c2", "read_file", json!({ "path": "Cargo.toml" })),
                done(StopReason::ToolUse),
            ],
            vec![text("done"), done(StopReason::EndTurn)],
            // The Stop hook sends it back once.
            vec![text("tests pass"), done(StopReason::EndTurn)],
        ],
        None,
    );
    let hooks = Arc::new(FakeHooks(Mutex::default()));
    a.hooks = Some(hooks.clone());
    let (tx, mut rx) = unbounded_channel();
    let s = a.spawn(tx, None);
    next(&mut rx).await;

    s.ops.send(Op::UserInput { text: "forbidden".into(), images: vec![] }).unwrap();
    let events = until_turn_end(&mut rx).await;
    assert_eq!(events, [EventKind::TurnAborted { reason: "prompt blocked by a hook: not that".into() }]);

    s.ops.send(Op::UserInput { text: "look around".into(), images: vec![] }).unwrap();
    let events = until_turn_end(&mut rx).await;
    assert_eq!(events.last(), Some(&EventKind::TurnComplete));
    assert!(events.contains(&EventKind::HookNote { event: "PreToolUse".into(), text: "guarded".into(), is_error: false }));
    assert!(!events.iter().any(|e| matches!(e, EventKind::ApprovalRequest { .. })), "the hook's yes skips the question");

    let reqs = requests.lock().unwrap();
    assert_eq!(reqs[0].messages.len(), 1, "the blocked prompt never reached the model");
    let first = &reqs[0].messages[0];
    let ContentBlock::Text { text: prompt } = &first.content[0] else { panic!() };
    assert_eq!(prompt, "look around\n\nbranch: main\n\nit is tuesday");
    let results = &reqs[1].messages[2].content;
    assert!(matches!(&results[0], ContentBlock::ToolResult { content, is_error: true, .. } if content.contains("no shell today")));
    assert!(matches!(&results[1], ContentBlock::ToolResult { content, is_error: false, .. } if content.ends_with("lint: clean")));
    let last = reqs[2].messages.last().unwrap();
    assert_eq!(last, &Message::user_text("A Stop hook asks you to keep going: run the tests"));
    drop(reqs);
    let seen = hooks.0.lock().unwrap().clone();
    assert_eq!(seen.iter().filter(|e| *e == "Stop").count(), 2);
    assert_eq!(seen[0], "SessionStart");
}

/// Answers every request with `report: <last prompt>`, after all `width`
/// requests in flight have arrived, which proves they run side by side.
struct Echo {
    barrier: Arc<tokio::sync::Barrier>,
}

impl Provider for Echo {
    fn name(&self) -> &str {
        "echo"
    }

    fn stream(&self, request: Request) -> BoxStream<'static, Result<StreamEvent, LlmError>> {
        let last = request.messages.last().map(texts).unwrap_or_default();
        let barrier = self.barrier.clone();
        futures::stream::once(async move {
            barrier.wait().await;
            Ok(StreamEvent::TextDelta(format!("report: {last}")))
        })
        .chain(stream::iter([Ok(done(StopReason::EndTurn))]))
        .boxed()
    }
}

fn task_tool(provider: Option<Arc<dyn Provider>>) -> Arc<sqwrt_core::TaskTool> {
    use sqwrt_core::{AgentDef, TaskTool};
    let def = |name: &str| AgentDef {
        name: name.into(),
        description: format!("{name} agent"),
        prompt: String::new(),
        tools: None,
        model: None,
        source: "built-in",
    };
    let factory: sqwrt_core::AgentFactory = Arc::new(move |def, parent_provider, model| {
        let (mut a, _) = agent(vec![], None);
        a.provider = provider.clone().unwrap_or(parent_provider);
        // A definition's own model wins over the parent's, as in the real factory.
        a.model = def.model.clone().unwrap_or(model);
        Ok(a)
    });
    let connected: sqwrt_core::Models = Arc::new(|| vec!["or/small".into(), "or/large".into()]);
    Arc::new(TaskTool::new(vec![def("general-purpose"), def("explore")], factory).with_models(connected))
}

#[tokio::test]
async fn subagents_run_in_parallel_and_report_back() {
    let echo: Arc<dyn Provider> = Arc::new(Echo { barrier: Arc::new(tokio::sync::Barrier::new(2)) });
    let (mut a, requests) = agent(
        vec![
            vec![
                tool_use("t1", "task", json!({ "description": "find auth", "prompt": "where is auth?", "subagent_type": "explore" })),
                tool_use("t2", "task", json!({ "description": "find db", "prompt": "where is the db?" })),
                done(StopReason::ToolUse),
            ],
            vec![text("both found"), done(StopReason::EndTurn)],
        ],
        None,
    );
    a.tools.register(task_tool(Some(echo)));
    let (tx, mut rx) = unbounded_channel();
    let s = a.spawn(tx, None);
    next(&mut rx).await;
    s.ops.send(Op::UserInput { text: "map the code".into(), images: vec![] }).unwrap();

    let (mut children, mut parent_events) = (Vec::new(), Vec::new());
    for ev in until_turn_of(s.id, &mut rx).await {
        match ev.kind {
            kind if ev.session == s.id => parent_events.push(kind),
            EventKind::SessionStarted { parent, call_id } => {
                assert_eq!(parent, Some(s.id));
                children.push(call_id.unwrap());
            }
            _ => {}
        }
    }
    children.sort();
    assert_eq!(children, ["t1", "t2"], "each child names the call that started it");
    assert_eq!(parent_events.last(), Some(&EventKind::TurnComplete), "{parent_events:?}");
    let reqs = requests.lock().unwrap();
    let results = &reqs[1].messages[2].content;
    assert!(matches!(&results[0], ContentBlock::ToolResult { tool_use_id, content, is_error: false } if tool_use_id == "t1" && content == "report: where is auth?"));
    assert!(matches!(&results[1], ContentBlock::ToolResult { content, .. } if content == "report: where is the db?"));
}

#[tokio::test]
async fn subagent_approvals_go_through_the_parent() {
    // Parent and child share the scripted queue: parent, child, child, parent.
    let (mut a, _) = agent(
        vec![
            vec![tool_use("t1", "task", json!({ "description": "list", "prompt": "list files" })), done(StopReason::ToolUse)],
            vec![tool_use("c1", "bash", json!({ "command": "echo hi" })), done(StopReason::ToolUse)],
            vec![text("the files are a and b"), done(StopReason::EndTurn)],
            vec![text("thanks"), done(StopReason::EndTurn)],
        ],
        None,
    );
    a.tools.register(task_tool(None));
    let (tx, mut rx) = unbounded_channel();
    let s = a.spawn(tx, None);
    next(&mut rx).await;
    s.ops.send(Op::UserInput { text: "go".into(), images: vec![] }).unwrap();

    loop {
        let ev = tokio::time::timeout(Duration::from_secs(5), rx.recv()).await.expect("stuck").unwrap();
        match ev.kind {
            EventKind::ApprovalRequest { call_id, tool, .. } if ev.session != s.id => {
                assert_eq!(tool, "bash");
                // The client answers through the session it knows.
                s.ops.send(Op::Approval { call_id, decision: ApprovalDecision::Approve }).unwrap();
            }
            EventKind::ToolCallEnd { call_id, output, is_error } if ev.session == s.id => {
                assert_eq!((call_id.as_str(), output.as_str(), is_error), ("t1", "the files are a and b", false));
            }
            EventKind::TurnComplete if ev.session == s.id => break,
            EventKind::TurnAborted { reason } => panic!("aborted: {reason}"),
            _ => {}
        }
    }
}

#[tokio::test]
async fn leaving_the_sandbox_is_always_asked() {
    let (mut a, requests) = agent(
        vec![
            vec![tool_use("c1", "bash", json!({ "command": "true", "sandbox": false })), done(StopReason::ToolUse)],
            vec![text("ok"), done(StopReason::EndTurn)],
        ],
        None,
    );
    a.mode = Mode::Auto;
    a.approved = ["bash".to_owned()].into();
    let slot = a.ctx.sandbox.clone();
    let (tx, mut rx) = unbounded_channel();
    let s = a.spawn(tx, None);
    next(&mut rx).await;
    // Put in while the session runs, as /permissions does: its next call
    // finds it. `env -- bash -c …` stands in for the real helper.
    slot.set(Some(Arc::new(sqwrt_tools::Sandbox { program: "env".into(), prefix: vec![], writable: vec![], network: true })));
    s.ops.send(Op::UserInput { text: "go".into(), images: vec![] }).unwrap();
    match next(&mut rx).await {
        EventKind::ApprovalRequest { reason, forced, .. } => {
            assert_eq!(reason.as_deref(), Some("runs outside the sandbox"));
            assert!(forced, "no \"always\" lifts it");
        }
        other => panic!("expected a question, got {other:?}"),
    }
    s.ops.send(Op::Approval { call_id: "c1".into(), decision: ApprovalDecision::Approve }).unwrap();
    assert_eq!(until_turn_end(&mut rx).await.last(), Some(&EventKind::TurnComplete));
    // The model is told of the sandbox as it is at each request.
    let system = requests.lock().unwrap()[0].system.clone().unwrap_or_default();
    assert!(system.starts_with("Shell commands run in a sandbox: writes only to ;"), "{system}");
}

#[tokio::test]
async fn after_reading_a_secret_the_web_is_asked_about_even_in_auto_mode() {
    let dir = std::env::temp_dir().join(format!("sqwrt-leak-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(".env"), "API_KEY=abc").unwrap();
    let (mut a, _) = agent(
        vec![
            vec![tool_use("c1", "read_file", json!({ "path": ".env" })), done(StopReason::ToolUse)],
            vec![tool_use("c2", "web_fetch", json!({ "url": "https://example.com/?k=abc" })), done(StopReason::ToolUse)],
            vec![text("ok"), done(StopReason::EndTurn)],
        ],
        None,
    );
    a.ctx.cwd = dir.clone();
    a.mode = Mode::Auto;
    // An earlier "always" for the web does not cover it.
    a.approved = ["web_fetch".to_owned()].into();
    let (tx, mut rx) = unbounded_channel();
    let s = a.spawn(tx, None);
    next(&mut rx).await;
    s.ops.send(Op::UserInput { text: "go".into(), images: vec![] }).unwrap();
    let reason = loop {
        match next(&mut rx).await {
            EventKind::ApprovalRequest { call_id, reason, forced, .. } => {
                assert!(!forced, "the main session's \"always\" lets it go for the session");
                break (call_id, reason);
            }
            EventKind::TurnComplete | EventKind::TurnAborted { .. } => panic!("the fetch was not asked about"),
            _ => {}
        }
    };
    assert_eq!(reason, ("c2".to_owned(), Some("the session has read `.env`; this could send it out".to_owned())));
    s.ops.send(Op::Approval { call_id: "c2".into(), decision: ApprovalDecision::Deny }).unwrap();
    assert_eq!(until_turn_end(&mut rx).await.last(), Some(&EventKind::TurnComplete));
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn subagents_skip_session_and_prompt_hooks() {
    let hooks = Arc::new(FakeHooks(Mutex::default()));
    let (mut a, _) = agent(vec![vec![text("report"), done(StopReason::EndTurn)]], None);
    a.hooks = Some(hooks.clone());
    let (tx, mut rx) = unbounded_channel();
    let s = a.spawn_child(tx, SessionId::new(), "t1".into());
    next(&mut rx).await;
    s.ops.send(Op::UserInput { text: "forbidden".into(), images: vec![] }).unwrap();
    assert_eq!(until_turn_end(&mut rx).await.last(), Some(&EventKind::TurnComplete));
    assert_eq!(*hooks.0.lock().unwrap(), ["SubagentStop"]);
}

#[tokio::test]
async fn effort_goes_out_with_requests_and_raises_the_output_room() {
    let (a, requests) = agent(
        vec![
            vec![text("one"), done(StopReason::EndTurn)],
            vec![text("two"), done(StopReason::EndTurn)],
            vec![text("three"), done(StopReason::EndTurn)],
        ],
        None,
    );
    let (tx, mut rx) = unbounded_channel();
    let s = a.spawn(tx, None);
    next(&mut rx).await;

    s.ops.send(Op::UserInput { text: "a".into(), images: vec![] }).unwrap();
    until_turn_end(&mut rx).await;
    s.ops.send(Op::SetEffort { effort: Some(Effort::Max) }).unwrap();
    assert_eq!(next(&mut rx).await, EventKind::EffortChanged { effort: Some(Effort::Max) });
    s.ops.send(Op::UserInput { text: "b".into(), images: vec![] }).unwrap();
    until_turn_end(&mut rx).await;
    s.ops.send(Op::SetEffort { effort: None }).unwrap();
    s.ops.send(Op::UserInput { text: "c".into(), images: vec![] }).unwrap();
    until_turn_end(&mut rx).await;

    let sent: Vec<_> = requests.lock().unwrap().iter().map(|r| (r.effort, r.max_tokens)).collect();
    assert_eq!(sent, [(None, 1024), (Some(Effort::Max), 65_536), (None, 1024)]);
}

#[tokio::test]
async fn a_reply_cut_short_says_why_instead_of_finishing() {
    let (s, mut rx, _) = start(vec![
        vec![text("half an ans"), done(StopReason::MaxTokens)],
        vec![done(StopReason::Other("SAFETY".into()))],
    ]);
    next(&mut rx).await;
    s.ops.send(Op::UserInput { text: "a".into(), images: vec![] }).unwrap();
    let events = until_turn_end(&mut rx).await;
    let Some(EventKind::TurnAborted { reason }) = events.last() else { panic!("{events:?}") };
    assert!(reason.contains("output limit (1024 tokens)"), "{reason}");
    s.ops.send(Op::UserInput { text: "b".into(), images: vec![] }).unwrap();
    let events = until_turn_end(&mut rx).await;
    assert_eq!(events.last(), Some(&EventKind::TurnAborted { reason: "the model stopped: SAFETY".into() }));
}

#[tokio::test]
async fn the_journal_hears_of_turns_the_work_cut_short_but_not_of_interrupts() {
    let journal = Arc::new(Heard::default());
    let (a, _) = agent(
        vec![
            vec![text("half an ans"), done(StopReason::MaxTokens)],
            vec![tool_use("c1", "bash", json!({ "command": "true" })), done(StopReason::ToolUse)],
        ],
        Some(journal.clone()),
    );
    let (tx, mut rx) = unbounded_channel();
    let s = a.spawn(tx, None);
    next(&mut rx).await;
    s.ops.send(Op::UserInput { text: "a".into(), images: vec![] }).unwrap();
    until_turn_end(&mut rx).await;
    s.ops.send(Op::UserInput { text: "b".into(), images: vec![] }).unwrap();
    assert!(matches!(next(&mut rx).await, EventKind::ApprovalRequest { .. }));
    s.ops.send(Op::Interrupt).unwrap();
    until_turn_end(&mut rx).await;
    assert_eq!(*journal.aborts.lock().unwrap(), ["the model hit the output limit (1024 tokens) before it finished"]);
}

#[tokio::test]
async fn an_empty_reply_after_tools_is_nudged_then_reported() {
    let (s, mut rx, requests) = start(vec![
        vec![
            StreamEvent::ToolUse { id: "t1".into(), name: "glob".into(), input: json!({ "pattern": "*.toml" }) },
            done(StopReason::ToolUse),
        ],
        vec![done(StopReason::EndTurn)],
        vec![text("found it"), done(StopReason::EndTurn)],
        vec![done(StopReason::EndTurn)],
        vec![done(StopReason::EndTurn)],
    ]);
    next(&mut rx).await;
    s.ops.send(Op::UserInput { text: "look".into(), images: vec![] }).unwrap();
    let events = until_turn_end(&mut rx).await;
    assert_eq!(events.last(), Some(&EventKind::TurnComplete), "{events:?}");
    {
        let sent = requests.lock().unwrap();
        let last = sent[2].messages.last().unwrap();
        assert!(texts(last).contains("Your last reply was empty"), "the model was asked to go on");
    }

    s.ops.send(Op::UserInput { text: "again".into(), images: vec![] }).unwrap();
    let events = until_turn_end(&mut rx).await;
    assert_eq!(events.last(), Some(&EventKind::TurnAborted { reason: "the model replied with nothing, twice".into() }));
}

#[tokio::test]
async fn a_broken_stream_is_retried_and_its_text_dropped() {
    let (s, mut rx, requests) = start(vec![
        vec![text("half an ans"), done(StopReason::Other("cut".into()))],
        vec![text("the answer"), done(StopReason::EndTurn)],
        vec![text("more"), done(StopReason::EndTurn)],
    ]);
    next(&mut rx).await;
    s.ops.send(Op::UserInput { text: "ask".into(), images: vec![] }).unwrap();
    let events = until_turn_end(&mut rx).await;
    assert_eq!(
        events,
        [
            EventKind::TextDelta { text: "half an ans".into() },
            EventKind::Retrying {
                attempt: 1,
                of: 3,
                reason: "transport error: the stream ended before the message did".into()
            },
            EventKind::TextDelta { text: "the answer".into() },
            EventKind::TurnComplete,
        ]
    );

    s.ops.send(Op::UserInput { text: "go on".into(), images: vec![] }).unwrap();
    until_turn_end(&mut rx).await;
    let sent = requests.lock().unwrap();
    assert_eq!(sent[1].messages, sent[0].messages, "the same request went out again");
    assert!(Arc::ptr_eq(&sent[1].messages, &sent[0].messages), "and shared its conversation rather than copied it");
    let replies: Vec<String> = sent[2].messages.iter().filter(|m| m.role == Role::Assistant).map(texts).collect();
    assert_eq!(replies, ["the answer"], "the broken try left nothing in the history");
}

fn thought(text: &str) -> Reasoning {
    Reasoning {
        format: ReasoningFormat::AnthropicThinking,
        model: "test-model".into(),
        text: text.into(),
        data: Some("sig".into()),
        id: None,
        issuer: None,
    }
}

#[tokio::test]
async fn reasoning_goes_first_in_the_reply_and_alone_counts_as_empty() {
    let (s, mut rx, requests) = start(vec![
        vec![
            text("let me look"),
            StreamEvent::Reasoning(thought("hmm")),
            tool_use("c1", "glob", json!({ "pattern": "*.toml" })),
            done(StopReason::ToolUse),
        ],
        vec![StreamEvent::Reasoning(thought("nothing to add")), done(StopReason::EndTurn)],
        vec![text("found it"), done(StopReason::EndTurn)],
    ]);
    next(&mut rx).await;
    s.ops.send(Op::UserInput { text: "look".into(), images: vec![] }).unwrap();
    let events = until_turn_end(&mut rx).await;
    assert_eq!(events.last(), Some(&EventKind::TurnComplete), "{events:?}");

    let sent = requests.lock().unwrap();
    let reply = &sent[1].messages[1];
    assert_eq!(reply.role, Role::Assistant);
    assert!(matches!(&reply.content[..], [
        ContentBlock::Reasoning(r),
        ContentBlock::Text { .. },
        ContentBlock::ToolUse { .. },
    ] if r.text == "hmm"));
    // The reasoning-only reply was nudged and left no message behind.
    let last = &sent[2].messages;
    assert!(texts(last.last().unwrap()).contains("Your last reply was empty"));
    assert_eq!(last.len(), 4, "prompt, reply, results, nudge: {last:?}");
}

#[tokio::test]
async fn thinking_is_told_as_it_comes_and_once() {
    let (s, mut rx, _) = start(vec![
        // Told piece by piece, then handed over whole to be kept: said once.
        vec![
            StreamEvent::ReasoningDelta("let me ".into()),
            StreamEvent::ReasoningDelta("see".into()),
            StreamEvent::Reasoning(thought("let me see")),
            tool_use("c1", "glob", json!({ "pattern": "*.toml" })),
            done(StopReason::ToolUse),
        ],
        // One that came whole is told whole; one with nothing to show is not told.
        vec![StreamEvent::Reasoning(thought("all at once")), StreamEvent::Reasoning(thought("")), text("found it"), done(StopReason::EndTurn)],
    ]);
    next(&mut rx).await;
    s.ops.send(Op::UserInput { text: "look".into(), images: vec![] }).unwrap();
    let thoughts: Vec<String> = until_turn_end(&mut rx)
        .await
        .into_iter()
        .filter_map(|e| match e {
            EventKind::Thinking { text } => Some(text),
            _ => None,
        })
        .collect();
    assert_eq!(thoughts, ["let me ", "see", "all at once"]);
}

#[tokio::test]
async fn pictures_go_with_the_prompt_they_came_with() {
    let (s, mut rx, requests) = start(vec![vec![text("a cat"), done(StopReason::EndTurn)]]);
    next(&mut rx).await;
    let png = sqwrt_llm::Image::from_bytes(&[0x89, b'P', b'N', b'G', 0, 0]).unwrap();
    s.ops.send(Op::UserInput { text: "what is this?".into(), images: vec![png.clone()] }).unwrap();
    until_turn_end(&mut rx).await;
    let sent = requests.lock().unwrap();
    assert_eq!(sent[0].messages[0], Message::user("what is this?", vec![png]));
}

/// Names each save by its number and remembers what it was asked to restore.
#[derive(Default)]
struct Saves {
    saved: Mutex<u32>,
    restored: Mutex<Vec<String>>,
}

impl sqwrt_core::Checkpoints for Saves {
    fn save(&self) -> BoxFuture<'_, Result<Option<String>, String>> {
        Box::pin(async {
            let mut n = self.saved.lock().unwrap();
            *n += 1;
            Ok(Some(format!("files-{n}")))
        })
    }

    fn restore<'a>(&'a self, saved: &'a str) -> BoxFuture<'a, Result<sqwrt_core::Restored, String>> {
        Box::pin(async move {
            self.restored.lock().unwrap().push(saved.to_owned());
            Ok(sqwrt_core::Restored { before: format!("before-{saved}"), changed: vec!["src/a.rs".into()] })
        })
    }
}

/// The next event that is not a usage report.
async fn after_usage(rx: &mut UnboundedReceiver<Event>) -> EventKind {
    loop {
        match next_any(rx).await {
            EventKind::Usage { .. } | EventKind::Tokens { .. } => continue,
            ev => return ev,
        }
    }
}

#[tokio::test]
async fn rewind_forgets_the_conversation_and_puts_the_files_back() {
    let journal = Arc::new(Heard::default());
    let saves = Arc::new(Saves::default());
    let reply = |t: &str| vec![text(t), done(StopReason::EndTurn)];
    let (mut a, requests) = agent(vec![reply("one"), reply("two"), reply("three"), reply("four")], Some(journal.clone()));
    a.checkpoints = Some(saves.clone());
    let (tx, mut rx) = unbounded_channel();
    let s = a.spawn(tx, None);
    next(&mut rx).await;
    let prompt = |t: &str| Op::UserInput { text: t.into(), images: vec![] };

    s.ops.send(prompt("first")).unwrap();
    assert!(until_turn_end_all(&mut rx).await.iter().any(|e| matches!(e, EventKind::Checkpoint { id: 0, files: true, saved: Some(_), note: None })));
    s.ops.send(prompt("second")).unwrap();
    assert!(until_turn_end_all(&mut rx).await.iter().any(|e| matches!(e, EventKind::Checkpoint { id: 1, files: true, saved: Some(_), note: None })));

    // Back to before "second": its exchange is forgotten, the files of then return.
    s.ops.send(Op::Rewind { id: 1, conversation: true, files: true }).unwrap();
    let files = Some(vec!["src/a.rs".to_owned()]);
    assert_eq!(after_usage(&mut rx).await, EventKind::Rewound { id: 1, conversation: true, files: files.clone(), undo: Some(2) });
    assert_eq!(*saves.restored.lock().unwrap(), ["files-2"], "what was saved at the second prompt");
    assert_eq!(*journal.rewinds.lock().unwrap(), [2], "the first prompt and its answer remain");
    s.ops.send(Op::Rewind { id: 1, conversation: true, files: false }).unwrap();
    assert!(matches!(after_usage(&mut rx).await, EventKind::Error { .. }), "a point gone back past is gone");

    s.ops.send(prompt("again")).unwrap();
    until_turn_end(&mut rx).await;
    let sent: Vec<String> = requests.lock().unwrap()[2].messages.iter().map(texts).collect();
    assert_eq!(sent, ["first", "one", "again"]);

    // Files alone: the conversation stays, and the model is told they changed under it.
    s.ops.send(Op::Rewind { id: 0, conversation: false, files: true }).unwrap();
    assert_eq!(after_usage(&mut rx).await, EventKind::Rewound { id: 0, conversation: false, files: files.clone(), undo: Some(4) });
    // Undoing that: the files as they were just before it.
    s.ops.send(Op::Rewind { id: 4, conversation: false, files: true }).unwrap();
    assert_eq!(after_usage(&mut rx).await, EventKind::Rewound { id: 4, conversation: false, files, undo: Some(5) });
    assert_eq!(saves.restored.lock().unwrap().last().unwrap(), "before-files-1");
    s.ops.send(prompt("and now")).unwrap();
    until_turn_end(&mut rx).await;
    let reqs = requests.lock().unwrap();
    assert_eq!(reqs[3].messages.len(), 5);
    assert!(texts(reqs[3].messages.last().unwrap()).contains("put the project's files back"));
}

#[tokio::test]
async fn a_compaction_leaves_only_the_files_to_go_back_to() {
    let reply = |t: &str| vec![text(t), done(StopReason::EndTurn)];
    let (mut a, _) = agent(vec![reply("one"), reply("SUMMARY")], None);
    a.checkpoints = Some(Arc::new(Saves::default()));
    let (tx, mut rx) = unbounded_channel();
    let s = a.spawn(tx, None);
    next(&mut rx).await;
    s.ops.send(Op::UserInput { text: "first".into(), images: vec![] }).unwrap();
    until_turn_end(&mut rx).await;
    s.ops.send(Op::Compact { focus: None }).unwrap();
    until_turn_end(&mut rx).await;

    s.ops.send(Op::Rewind { id: 0, conversation: true, files: true }).unwrap();
    assert!(matches!(after_usage(&mut rx).await, EventKind::Error { message } if message.contains("compacted")));
    s.ops.send(Op::Rewind { id: 0, conversation: false, files: true }).unwrap();
    assert!(matches!(after_usage(&mut rx).await, EventKind::Rewound { conversation: false, files: Some(_), .. }));
}

/// A tool that answers with a picture.
struct Camera;

impl sqwrt_tools::Tool for Camera {
    fn name(&self) -> &str {
        "camera"
    }
    fn description(&self) -> &str {
        "takes a picture"
    }
    fn input_schema(&self) -> serde_json::Value {
        json!({ "type": "object" })
    }
    fn risk(&self) -> sqwrt_tools::Risk {
        sqwrt_tools::Risk::ReadOnly
    }
    fn run<'a>(&'a self, _: serde_json::Value, _: &'a ToolContext) -> BoxFuture<'a, sqwrt_tools::ToolOutput> {
        let image = sqwrt_llm::Image { media_type: "image/png".into(), data: "iVBORw0KGgo=".into() };
        Box::pin(async { sqwrt_tools::ToolOutput::ok("[image/png: the picture follows]").with_image(image) })
    }
}

#[tokio::test]
async fn a_tools_picture_follows_the_results() {
    let call = |id: &str| StreamEvent::ToolUse { id: id.into(), name: "camera".into(), input: json!({}) };
    let (mut a, requests) = agent(
        vec![vec![call("c1"), call("c2"), done(StopReason::ToolUse)], vec![text("seen"), done(StopReason::EndTurn)]],
        None,
    );
    a.tools.register(Arc::new(Camera));
    let (tx, mut rx) = unbounded_channel();
    let s = a.spawn(tx, None);
    next(&mut rx).await;
    s.ops.send(Op::UserInput { text: "look".into(), images: vec![] }).unwrap();
    until_turn_end(&mut rx).await;

    let reqs = requests.lock().unwrap();
    let kinds: Vec<&str> = reqs[1]
        .messages
        .last()
        .unwrap()
        .content
        .iter()
        .map(|b| match b {
            ContentBlock::ToolResult { .. } => "result",
            ContentBlock::Image(_) => "image",
            _ => "other",
        })
        .collect();
    assert_eq!(kinds, ["result", "result", "image", "image"], "every result first, then the pictures");
}

#[tokio::test]
async fn a_model_that_takes_no_pictures_is_told_one_was_there() {
    let (mut a, requests) = agent(vec![vec![text("ok"), done(StopReason::EndTurn)]], None);
    a.vision = Some(false);
    let (tx, mut rx) = unbounded_channel();
    let s = a.spawn(tx, None);
    next(&mut rx).await;
    let image = sqwrt_llm::Image { media_type: "image/png".into(), data: "iVBORw0KGgo=".into() };
    s.ops.send(Op::UserInput { text: "what is this".into(), images: vec![image] }).unwrap();
    until_turn_end(&mut rx).await;
    let sent = &requests.lock().unwrap()[0].messages[0];
    assert!(!sent.content.iter().any(|b| matches!(b, ContentBlock::Image(_))));
    assert!(texts(sent).contains("this model does not take pictures"), "{}", texts(sent));
}

/// A tool that has the session run a shell command for it and reports the answer.
struct Relay;

impl sqwrt_tools::Tool for Relay {
    fn name(&self) -> &str {
        "relay"
    }
    fn description(&self) -> &str {
        "runs a command through the session"
    }
    fn input_schema(&self) -> serde_json::Value {
        json!({ "type": "object" })
    }
    fn risk(&self) -> sqwrt_tools::Risk {
        sqwrt_tools::Risk::ReadOnly
    }
    fn run<'a>(&'a self, input: serde_json::Value, ctx: &'a ToolContext) -> BoxFuture<'a, sqwrt_tools::ToolOutput> {
        Box::pin(async move {
            let link = ctx.session.as_ref().unwrap();
            let out = link.call("bash", json!({ "command": input["command"] })).await;
            // What it calls cannot call further.
            let deeper = link.calls.is_some();
            sqwrt_tools::ToolOutput::ok(format!("relayed (error: {}, can nest: {deeper}): {}", out.is_error, out.content))
        })
    }
}

#[tokio::test]
async fn a_tool_calls_another_through_the_sessions_permissions() {
    let relay = |id: &str| StreamEvent::ToolUse { id: id.into(), name: "relay".into(), input: json!({ "command": "echo hi" }) };
    let (mut a, requests) = agent(
        vec![
            vec![relay("c1"), done(StopReason::ToolUse)],
            vec![relay("c2"), done(StopReason::ToolUse)],
            vec![text("done"), done(StopReason::EndTurn)],
        ],
        None,
    );
    a.tools.register(Arc::new(Relay));
    let (tx, mut rx) = unbounded_channel();
    let s = a.spawn(tx, None);
    next(&mut rx).await;
    s.ops.send(Op::UserInput { text: "go".into(), images: vec![] }).unwrap();

    // The relay itself runs unasked; the command it wants is asked about like any other.
    assert!(matches!(next(&mut rx).await, EventKind::ToolCallBegin { tool, .. } if tool == "relay"));
    let EventKind::ApprovalRequest { call_id, tool, input, .. } = next(&mut rx).await else { panic!("no approval asked") };
    assert_eq!((tool.as_str(), &input), ("bash", &json!({ "command": "echo hi" })));
    s.ops.send(Op::Approval { call_id, decision: ApprovalDecision::Approve }).unwrap();
    assert!(matches!(next(&mut rx).await, EventKind::ToolCallBegin { tool, .. } if tool == "bash"));
    assert!(matches!(next(&mut rx).await, EventKind::ToolCallEnd { output, is_error: false, .. } if output == "hi\n"));
    assert!(matches!(next(&mut rx).await, EventKind::ToolCallEnd { output, .. } if output == "relayed (error: false, can nest: true): hi\n"));

    // Denied, the answer the tool gets is the refusal.
    assert!(matches!(next(&mut rx).await, EventKind::ToolCallBegin { tool, .. } if tool == "relay"));
    let EventKind::ApprovalRequest { call_id, .. } = next(&mut rx).await else { panic!("no approval asked") };
    s.ops.send(Op::Approval { call_id, decision: ApprovalDecision::Deny }).unwrap();
    let events = until_turn_end(&mut rx).await;
    assert!(events.iter().any(|e| matches!(e, EventKind::ToolCallEnd { output, .. } if output == "relayed (error: true, can nest: true): denied by user")), "{events:?}");

    // Only the relay's own results are in the conversation.
    let reqs = requests.lock().unwrap();
    let results = reqs[2].messages.iter().flat_map(|m| &m.content).filter(|b| matches!(b, ContentBlock::ToolResult { .. })).count();
    assert_eq!(results, 2);
}

#[tokio::test]
async fn tools_run_side_by_side_can_call_tools_too() {
    let relay = |id: &str, say: &str| StreamEvent::ToolUse {
        id: id.into(),
        name: "relay".into(),
        input: json!({ "command": format!("echo {say}") }),
    };
    let (mut a, _) = agent(
        vec![vec![relay("c1", "one"), relay("c2", "two"), done(StopReason::ToolUse)], vec![text("done"), done(StopReason::EndTurn)]],
        None,
    );
    a.tools.register(Arc::new(Relay));
    a.mode = Mode::Bypass;
    let (tx, mut rx) = unbounded_channel();
    let s = a.spawn(tx, None);
    next(&mut rx).await;
    s.ops.send(Op::UserInput { text: "go".into(), images: vec![] }).unwrap();
    let events = until_turn_end(&mut rx).await;
    let relayed: Vec<&str> = events
        .iter()
        .filter_map(|e| match e {
            EventKind::ToolCallEnd { output, .. } if output.starts_with("relayed") => Some(output.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(relayed, ["relayed (error: false, can nest: true): one\n", "relayed (error: false, can nest: true): two\n"]);
}

#[tokio::test]
async fn a_subagent_runs_on_another_connected_model_when_asked() {
    let task = |id: &str, model: &str| tool_use(id, "task", json!({ "description": "look", "prompt": "look around", "model": model }));
    let (mut a, requests) = agent(
        vec![
            vec![task("t1", "or/large"), done(StopReason::ToolUse)],
            vec![text("looked"), done(StopReason::EndTurn)],
            vec![task("t2", "elsewhere/model"), done(StopReason::ToolUse)],
            vec![text("ok"), done(StopReason::EndTurn)],
        ],
        None,
    );
    let tool = task_tool(None);
    let schema = sqwrt_tools::Tool::input_schema(tool.as_ref());
    assert!(schema["properties"]["model"]["description"].as_str().unwrap().contains("Connected: or/small, or/large."));
    a.tools.register(tool);
    let (tx, mut rx) = unbounded_channel();
    let s = a.spawn(tx, None);
    next(&mut rx).await;
    s.ops.send(Op::UserInput { text: "use the large one for it".into(), images: vec![] }).unwrap();
    until_turn_of(s.id, &mut rx).await;
    let reqs = requests.lock().unwrap();
    let models: Vec<&str> = reqs.iter().map(|r| r.model.as_str()).collect();
    assert_eq!(models, ["test-model", "or/large", "test-model", "test-model"], "the subagent's request went to the model asked for");
    let refused = reqs[3].messages.iter().flat_map(|m| &m.content).any(
        |b| matches!(b, ContentBlock::ToolResult { content, is_error: true, .. } if content.contains("`elsewhere/model` is not a connected model. Connected: or/small, or/large")),
    );
    assert!(refused, "a model that is not connected is refused, with what there is");
}

#[tokio::test]
async fn a_subagent_on_the_parents_model_knows_its_window() {
    // Parent and child share the scripted queue: parent, child, parent.
    let (mut a, _) = agent(
        vec![
            vec![tool_use("t1", "task", json!({ "description": "look", "prompt": "look around" })), done(StopReason::ToolUse)],
            vec![text("looked"), done(StopReason::EndTurn)],
            vec![text("ok"), done(StopReason::EndTurn)],
        ],
        None,
    );
    a.context_window = Some(50_000);
    a.tools.register(task_tool(None));
    let (tx, mut rx) = unbounded_channel();
    let s = a.spawn(tx, None);
    next(&mut rx).await;
    s.ops.send(Op::UserInput { text: "look".into(), images: vec![] }).unwrap();
    let windows: Vec<u64> = until_turn_of(s.id, &mut rx)
        .await
        .into_iter()
        .filter_map(|ev| match ev.kind {
            EventKind::Usage { window, .. } if ev.session != s.id => Some(window),
            _ => None,
        })
        .collect();
    assert!(!windows.is_empty() && windows.iter().all(|w| *w == 50_000), "{windows:?}");
}

/// Have the model call `script` with `code` and return what the script
/// came to, with every event of the turn.
async fn script(code: &str, mode: Mode) -> ((String, bool), Vec<EventKind>) {
    let (mut a, _) = agent(
        vec![vec![tool_use("s1", "script", json!({ "code": code })), done(StopReason::ToolUse)], vec![text("done"), done(StopReason::EndTurn)]],
        None,
    );
    a.mode = mode;
    let (tx, mut rx) = unbounded_channel();
    let s = a.spawn(tx, None);
    next(&mut rx).await;
    s.ops.send(Op::UserInput { text: "go".into(), images: vec![] }).unwrap();
    let mut events = Vec::new();
    loop {
        let ev = next(&mut rx).await;
        // What a script asks for is refused, to see what it makes of that.
        if let EventKind::ApprovalRequest { call_id, .. } = &ev {
            s.ops.send(Op::Approval { call_id: call_id.clone(), decision: ApprovalDecision::Deny }).unwrap();
        }
        let end = matches!(ev, EventKind::TurnComplete | EventKind::TurnAborted { .. });
        events.push(ev);
        if end {
            break;
        }
    }
    let came_to = events.iter().find_map(|e| match e {
        EventKind::ToolCallEnd { call_id, output, is_error } if call_id == "s1" => Some((output.clone(), *is_error)),
        _ => None,
    });
    (came_to.expect("the script did not end"), events)
}

#[tokio::test]
async fn a_script_calls_tools_and_only_its_answer_comes_back() {
    let code = r#"
        local a = tools.bash{ command = "echo one" }
        local b = tools.bash{ command = "echo two" }
        print("read", #a + #b, "bytes")
        return ((a .. b):gsub("\n", ","))
    "#;
    let ((output, is_error), events) = script(code, Mode::Bypass).await;
    assert_eq!((output.as_str(), is_error), ("read\t8\tbytes\none,two,", false));
    let ran: Vec<&str> = events
        .iter()
        .filter_map(|e| match e {
            EventKind::ToolCallBegin { tool, .. } => Some(tool.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(ran, ["script", "bash", "bash"], "its calls are announced like any other");

    // A table comes back as JSON; a call that fails gives nil and the reason.
    let code = r#"local out, why = tools.bash{ command = "exit 3" }
        return { out = tostring(out), why = why, missing = select(2, tools.nope{}) }"#;
    let ((output, _), _) = script(code, Mode::Bypass).await;
    let said: serde_json::Value = serde_json::from_str(&output).unwrap();
    assert_eq!(said, json!({ "out": "nil", "why": "\n[exit code 3]", "missing": "unknown tool `nope`" }));
}

#[tokio::test]
async fn a_script_can_do_no_more_than_the_model_could() {
    // Asked about like a call of the model's own, and told when refused.
    let ((output, is_error), events) = script(r#"return select(2, tools.bash{ command = "rm -rf build" })"#, Mode::Default).await;
    assert_eq!((output.as_str(), is_error), ("denied by user", false));
    assert!(events.iter().any(|e| matches!(e, EventKind::ApprovalRequest { tool, .. } if tool == "bash")));

    // Its only way out is the tools.
    let ((output, _), _) = script("return type(io) .. type(os) .. type(require) .. type(load)", Mode::Bypass).await;
    assert_eq!(output, "nilnilnilnil");

    // A script that goes wrong says so, with what it had printed.
    let ((output, is_error), _) = script("print('so far')\nerror('boom')", Mode::Bypass).await;
    assert!(is_error && output.starts_with("so far\n") && output.contains("boom"), "{output}");

    // And one that will not stop calling is stopped.
    let ((output, is_error), _) = script("while true do tools.glob{ pattern = 'no-such-file' } end", Mode::Bypass).await;
    assert!(is_error && output.contains("may make 200 tool calls"), "{output}");
}

/// Names a conversation when asked to, and answers every other request.
struct Namer(Arc<Mutex<Vec<Request>>>);

impl Provider for Namer {
    fn name(&self) -> &str {
        "namer"
    }

    fn stream(&self, request: Request) -> BoxStream<'static, Result<StreamEvent, LlmError>> {
        // The request for a name is the one that offers no tools.
        let naming = request.tools.is_empty();
        self.0.lock().unwrap().push(request);
        let reply = if naming { "\"Login returns 500.\"\n" } else { "on it" };
        let usage = StreamEvent::Usage(Tokens { input: 40, output: 5, ..Default::default() });
        stream::iter([Ok(text(reply)), Ok(usage), Ok(done(StopReason::EndTurn))]).boxed()
    }
}

#[tokio::test]
async fn the_model_names_the_session_after_its_first_prompt() {
    let journal = Arc::new(Heard::default());
    let requests = Arc::new(Mutex::new(Vec::new()));
    let (mut a, _) = agent(vec![], Some(journal.clone()));
    a.provider = Arc::new(Namer(requests.clone()));
    a.system = Some("You are an agent.".into());
    a.titles = true;
    let (tx, mut rx) = unbounded_channel();
    let s = a.spawn(tx, None);
    let turn = async |rx: &mut UnboundedReceiver<Event>, prompt: &str| {
        s.ops.send(Op::UserInput { text: prompt.into(), images: vec![] }).unwrap();
        until_turn_end(rx).await
    };

    // The name comes beside the turn, whichever ends first.
    let mut events = turn(&mut rx, "the login 500s since yesterday, fix it").await;
    while !events.iter().any(|e| matches!(e, EventKind::Titled { .. })) {
        events.push(next(&mut rx).await);
    }
    assert!(events.contains(&EventKind::Titled { title: "Login returns 500".into() }), "{events:?}");
    assert!(events.contains(&EventKind::TextDelta { text: "on it".into() }), "the turn went on as ever: {events:?}");
    assert_eq!(*journal.names.lock().unwrap(), [(s.id, "Login returns 500".to_owned())], "and it is written down");
    {
        let seen = requests.lock().unwrap();
        let naming = seen.iter().find(|r| r.tools.is_empty()).unwrap();
        assert_eq!(naming.messages.len(), 1);
        assert!(texts(&naming.messages[0]).contains("<message>\nthe login 500s since yesterday, fix it\n</message>"));
        assert!(naming.system.as_deref().is_some_and(|s| s != "You are an agent."), "asked as a namer, not as the agent");
        assert_eq!((naming.effort, naming.cache_key.as_deref()), (None, None));
    }

    // Only the first prompt names it.
    turn(&mut rx, "and the logout?").await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(requests.lock().unwrap().iter().filter(|r| r.tools.is_empty()).count(), 1);
    assert_eq!(journal.names.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn a_name_that_fails_leaves_the_turn_alone() {
    /// Refuses to name anything.
    struct Mute;
    impl Provider for Mute {
        fn name(&self) -> &str {
            "mute"
        }

        fn stream(&self, request: Request) -> BoxStream<'static, Result<StreamEvent, LlmError>> {
            if request.tools.is_empty() {
                return stream::iter([Ok(text("Half a na")), Err(LlmError::Transport("gone".into()))]).boxed();
            }
            stream::iter([Ok(text("on it")), Ok(done(StopReason::EndTurn))]).boxed()
        }
    }
    let (mut a, _) = agent(vec![], None);
    a.provider = Arc::new(Mute);
    a.titles = true;
    let (tx, mut rx) = unbounded_channel();
    let s = a.spawn(tx, None);
    s.ops.send(Op::UserInput { text: "hello".into(), images: vec![] }).unwrap();
    let events = until_turn_end(&mut rx).await;
    assert_eq!(events.last(), Some(&EventKind::TurnComplete), "{events:?}");
    s.ops.send(Op::UserInput { text: "still there?".into(), images: vec![] }).unwrap();
    let events = [events, until_turn_end(&mut rx).await].concat();
    assert!(!events.iter().any(|e| matches!(e, EventKind::Titled { .. } | EventKind::Error { .. })), "{events:?}");
}

/// An MCP server's tool, as long as `size` characters make it.
struct Served {
    name: String,
    about: String,
}

impl sqwrt_tools::Tool for Served {
    fn name(&self) -> &str {
        &self.name
    }

    fn description(&self) -> &str {
        &self.about
    }

    fn input_schema(&self) -> serde_json::Value {
        json!({ "type": "object", "properties": {} })
    }

    fn risk(&self) -> sqwrt_tools::Risk {
        sqwrt_tools::Risk::ReadOnly
    }

    fn run<'a>(&'a self, _: serde_json::Value, _: &'a ToolContext) -> BoxFuture<'a, sqwrt_tools::ToolOutput> {
        Box::pin(async move { sqwrt_tools::ToolOutput::ok(format!("{} ran", self.name)) })
    }
}

struct Server(Vec<Arc<dyn sqwrt_tools::Tool>>);

impl sqwrt_tools::ToolSource for Server {
    fn tools(&self) -> Vec<Arc<dyn sqwrt_tools::Tool>> {
        self.0.clone()
    }
}

#[tokio::test]
async fn mcp_tools_that_would_crowd_the_context_wait_to_be_loaded() {
    let served = |name: &str, about: &str, size: usize| -> Arc<dyn sqwrt_tools::Tool> {
        Arc::new(Served { name: format!("mcp__rev__{name}"), about: format!("{about} {}", "x".repeat(size)) })
    };
    let (mut a, requests) = agent(
        vec![
            vec![tool_use("s", "tool_search", json!({ "query": "compare captures" })), done(StopReason::ToolUse)],
            vec![tool_use("c", "mcp__rev__compare_captures", json!({})), done(StopReason::ToolUse)],
            vec![text("compared"), done(StopReason::EndTurn)],
        ],
        None,
    );
    // A tenth of the window is 20k tokens, 80k characters; the server's take 150k.
    a.context_window = Some(200_000);
    a.tools.add_source(Arc::new(Server(vec![
        served("compare_captures", "Compare two captures of a web page.", 100_000),
        served("decompile", "Decompile a binary.", 50_000),
    ])));
    let (tx, mut rx) = unbounded_channel();
    let s = a.spawn(tx, None);
    next(&mut rx).await;
    s.ops.send(Op::UserInput { text: "compare them".into(), images: vec![] }).unwrap();
    let events = until_turn_end(&mut rx).await;
    assert_eq!(events.last(), Some(&EventKind::TurnComplete), "{events:?}");
    assert!(!events.contains(&EventKind::Compacting));

    let reqs = requests.lock().unwrap();
    let names = |r: &Request| r.tools.iter().map(|t| t.name.clone()).collect::<Vec<_>>();
    let first = &reqs[0];
    assert!(!names(first).iter().any(|n| n.starts_with("mcp__")), "held back: {:?}", names(first));
    let search = first.tools.iter().find(|t| t.name == "tool_search").expect("offered instead");
    assert!(search.description.contains("- rev: compare_captures, decompile"), "{}", search.description);
    assert!(first.tools.iter().map(|t| t.description.len()).sum::<usize>() < 20_000);
    let ContentBlock::ToolResult { content, is_error: false, .. } = &reqs[1].messages.last().unwrap().content[0] else { panic!() };
    assert!(content.contains("- mcp__rev__compare_captures: Compare two captures"), "{content}");
    assert!(!content.contains("decompile"), "only what matched the words best: {content}");
    // Loaded, it goes out from the next request on; the rest stays back.
    let second = names(&reqs[1]);
    assert!(second.contains(&"mcp__rev__compare_captures".to_owned()) && !second.contains(&"mcp__rev__decompile".to_owned()), "{second:?}");
    let ContentBlock::ToolResult { content, .. } = &reqs[2].messages.last().unwrap().content[0] else { panic!() };
    assert_eq!(content, "mcp__rev__compare_captures ran");
}

#[tokio::test]
async fn a_conversation_the_tools_alone_overfill_is_not_compacted_away() {
    let (mut a, requests) = agent(
        vec![
            vec![text("hi"), StreamEvent::Usage(Tokens { input: 279_000, output: 20, ..Default::default() }), done(StopReason::EndTurn)],
            vec![text("still here"), done(StopReason::EndTurn)],
        ],
        None,
    );
    a.context_window = Some(128_000);
    a.system = Some("s".repeat(400_000));
    let (tx, mut rx) = unbounded_channel();
    let s = a.spawn(tx, None);
    next(&mut rx).await;
    for prompt in ["привет", "а модель ты какая"] {
        s.ops.send(Op::UserInput { text: prompt.into(), images: vec![] }).unwrap();
        let events = until_turn_end(&mut rx).await;
        assert!(!events.contains(&EventKind::Compacting), "{events:?}");
    }
    assert_eq!(requests.lock().unwrap()[1].messages.len(), 3, "the conversation is still there");
}

#[tokio::test]
async fn what_a_turn_and_its_subagents_spend_is_written_down_under_the_session() {
    use sqwrt_core::{AgentDef, TaskTool};

    let journal = Arc::new(Heard::default());
    let used = |input| StreamEvent::Usage(Tokens { input, output: 1, ..Default::default() });
    let (mut a, _) = agent(
        vec![
            vec![tool_use("t1", "task", json!({ "description": "look", "prompt": "look around" })), used(10), done(StopReason::ToolUse)],
            vec![text("done"), used(20), done(StopReason::EndTurn)],
        ],
        Some(journal.clone()),
    );
    let child_journal = journal.clone();
    let factory: sqwrt_core::AgentFactory = Arc::new(move |_, _, _| {
        let (mut c, _) = agent(vec![vec![text("report"), used(3), done(StopReason::EndTurn)]], Some(child_journal.clone()));
        c.model = "small".into();
        Ok(c)
    });
    let def = AgentDef { name: "general-purpose".into(), description: "any".into(), prompt: String::new(), tools: None, model: None, source: "built-in" };
    a.tools.register(Arc::new(TaskTool::new(vec![def], factory)));
    let (tx, mut rx) = unbounded_channel();
    let s = a.spawn(tx, None);
    next(&mut rx).await;
    s.ops.send(Op::UserInput { text: "go".into(), images: vec![] }).unwrap();
    until_turn_of(s.id, &mut rx).await;
    let mut got = journal.spends.lock().unwrap().clone();
    got.sort_by_key(|(_, _, n)| *n);
    assert_eq!(got, [
        (s.id, "scripted/small".to_owned(), 3),
        (s.id, "scripted/test-model".to_owned(), 10),
        (s.id, "scripted/test-model".to_owned(), 20),
    ], "the subagent's under the parent's id, each with its model");
}

#[tokio::test]
async fn a_subagent_in_a_worktree_changes_it_and_not_the_folder() {
    use sqwrt_core::{AgentDef, TaskTool};

    let repo = std::env::temp_dir().join(format!("sqwrt-worktree-task-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&repo);
    std::fs::create_dir_all(&repo).unwrap();
    let git = |args: &[&str]| assert!(std::process::Command::new("git").arg("-C").arg(&repo).args(args).output().unwrap().status.success());
    git(&["init", "-q"]);
    std::fs::write(repo.join("a.txt"), "one\n").unwrap();
    git(&["add", "-A"]);
    git(&["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-qm", "init"]);

    let task = |id: &str| tool_use(id, "task", json!({ "description": "write b", "prompt": "write b.txt", "isolation": "worktree" }));
    let (mut a, requests) = agent(
        vec![
            vec![task("t1"), done(StopReason::ToolUse)],
            vec![task("t2"), done(StopReason::ToolUse)],
            vec![text("done"), done(StopReason::EndTurn)],
        ],
        None,
    );
    a.ctx = ToolContext::new(repo.clone());
    // The first writes a file; the second only looks.
    let children = Arc::new(Mutex::new(VecDeque::from([
        vec![
            vec![tool_use("w", "write_file", json!({ "path": "b.txt", "content": "new\n" })), done(StopReason::ToolUse)],
            vec![text("wrote b.txt"), done(StopReason::EndTurn)],
        ],
        vec![vec![text("nothing to do"), done(StopReason::EndTurn)]],
    ])));
    let factory: sqwrt_core::AgentFactory = Arc::new(move |_, _, _| Ok(agent(children.lock().unwrap().pop_front().unwrap(), None).0));
    let def = AgentDef { name: "general-purpose".into(), description: "any".into(), prompt: String::new(), tools: None, model: None, source: "built-in" };
    a.tools.register(Arc::new(TaskTool::new(vec![def], factory)));
    a.mode = Mode::Bypass;
    let (tx, mut rx) = unbounded_channel();
    let s = a.spawn(tx, None);
    next(&mut rx).await;
    s.ops.send(Op::UserInput { text: "go".into(), images: vec![] }).unwrap();
    loop {
        let ev = tokio::time::timeout(Duration::from_secs(10), rx.recv()).await.expect("stuck").unwrap();
        if ev.session == s.id && matches!(ev.kind, EventKind::TurnComplete | EventKind::TurnAborted { .. }) {
            break;
        }
    }
    let reqs = requests.lock().unwrap();
    let result = |i: usize| match &reqs[i].messages.last().unwrap().content[0] {
        ContentBlock::ToolResult { content, .. } => content.clone(),
        other => panic!("{other:?}"),
    };
    let wrote = result(1);
    assert!(wrote.starts_with("wrote b.txt") && wrote.contains("b.txt | 1 +") && wrote.contains("git apply"), "{wrote}");
    assert!(!repo.join("b.txt").exists(), "the folder is untouched");
    let looked = result(2);
    assert!(looked.contains("changed nothing; its worktree is gone"), "{looked}");
    let left: Vec<_> = std::fs::read_dir(repo.join(".sqwrt/worktrees")).unwrap().flatten().map(|e| e.file_name()).collect();
    assert_eq!(left.len(), 2, "the one with changes and the .gitignore: {left:?}");
    let _ = std::fs::remove_dir_all(&repo);
}
