//! Plain line-mode frontend: used for one-shot prompts and when stdout is
//! not a terminal.

use std::io::Write;
use std::sync::Arc;

use anyhow::{Context, Result};
use sqwrt_core::SessionHandle;
use sqwrt_protocol::{ApprovalDecision, Event, EventKind, Mode, Op};
use sqwrt_providers::Store;
use tokio::io::{AsyncBufReadExt, BufReader, Lines, Stdin};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

use crate::agent::{self, StoreResolver};
use crate::text::cut;

const MCP_WAIT: std::time::Duration = std::time::Duration::from_secs(30);

pub async fn run(store: &Store, model: Option<String>, prompt: Option<String>, yolo: bool) -> Result<()> {
    let config = store.load_config()?;
    let model_ref = model
        .or_else(|| config.default_model.clone())
        .context("no model selected — pass `-m provider/model` or set one with `sqwrt use`")?;
    let resolver = Arc::new(StoreResolver::new(store.clone()));
    let cwd = std::env::current_dir()?;
    // Unlike the TUI, a one-shot run has no later turn to pick up late
    // servers, so wait for them before the first request.
    let shared = agent::Shared::new(store, &cwd);
    let mcp = &shared.mcp;
    mcp.ready(MCP_WAIT).await;
    for e in shared.hooks.errors() {
        eprintln!("hooks: {e}");
    }
    if shared.hooks.untrusted() {
        eprintln!("hooks: this project's hooks are off until you trust them — review them with /hooks in the TUI");
    }
    for e in mcp.config_errors() {
        eprintln!("mcp: {e}");
    }
    if mcp.untrusted() {
        eprintln!("mcp: this project's servers are off until you trust them — review them with /mcp in the TUI");
    }
    for s in mcp.servers() {
        match &s.status {
            sqwrt_mcp::Status::Failed(why) => {
                eprintln!("mcp: {}: {why}{}", s.name, if s.confined { " (it ran sandboxed)" } else { "" })
            }
            sqwrt_mcp::Status::Connecting => eprintln!("mcp: {}: still connecting after 30s", s.name),
            sqwrt_mcp::Status::Ready | sqwrt_mcp::Status::Untrusted | sqwrt_mcp::Status::Off => {}
        }
    }
    let mut agent = agent::build(resolver, &shared, &model_ref, cwd)?;
    if yolo {
        agent.mode = Mode::Bypass;
    }
    let (tx, mut events) = unbounded_channel();
    let session = agent.spawn(tx, None);
    let mut stdin = BufReader::new(tokio::io::stdin()).lines();

    if let Some(prompt) = prompt {
        session.ops.send(Op::UserInput { text: prompt, images: vec![] })?;
        return drive(&session, &mut events, &mut stdin).await;
    }

    eprintln!("sqwrt · {model_ref} · ctrl-c interrupts, ctrl-d exits");
    loop {
        eprint!("\n› ");
        std::io::stderr().flush()?;
        let Some(line) = stdin.next_line().await? else { break };
        if line.trim().is_empty() {
            continue;
        }
        session.ops.send(Op::UserInput { text: line, images: vec![] })?;
        drive(&session, &mut events, &mut stdin).await?;
    }
    Ok(())
}

/// Render events until the current turn ends.
async fn drive(
    session: &SessionHandle,
    events: &mut UnboundedReceiver<Event>,
    stdin: &mut Lines<BufReader<Stdin>>,
) -> Result<()> {
    loop {
        let event = tokio::select! {
            ev = events.recv() => ev.context("session ended")?,
            _ = tokio::signal::ctrl_c() => {
                session.ops.send(Op::Interrupt)?;
                continue;
            }
            // `sqwrt stop`, from another terminal or a key in the compositor.
            () = crate::running::asked_to_interrupt() => {
                session.ops.send(Op::Interrupt)?;
                continue;
            }
        };
        // A subagent's events: its calls show indented; its text and turn
        // end are its report's business.
        let child = event.session != session.id;
        match event.kind {
            EventKind::TextDelta { .. } | EventKind::TurnComplete | EventKind::TurnAborted { .. } if child => {}
            EventKind::ToolCallBegin { tool, input, .. } if child => eprintln!("  ↳ {tool} {}", brief(&input)),
            EventKind::ToolCallEnd { is_error: true, output, .. } if child => {
                eprintln!("    ✗ {}", output.lines().next().unwrap_or_default())
            }
            EventKind::ToolCallEnd { .. } if child => {}
            EventKind::TextDelta { text } => {
                print!("{text}");
                std::io::stdout().flush()?;
            }
            EventKind::ApprovalRequest { call_id, tool, input, reason } => {
                let why = reason.map(|r| format!("  ({r})")).unwrap_or_default();
                eprint!("\n? allow {tool} {}{why}  [y]es / [a]lways / [N]o: ", brief(&input));
                std::io::stderr().flush()?;
                let Some(answer) = stdin.next_line().await? else {
                    // A pipe or a script that closed stdin cannot say yes: say why the call does not run.
                    eprintln!("no\n[stdin is closed, so nobody can answer: denied. --yolo runs every call without asking]");
                    session.ops.send(Op::Approval { call_id, decision: ApprovalDecision::Deny })?;
                    continue;
                };
                let decision = match answer.trim() {
                    "y" | "Y" | "yes" => ApprovalDecision::Approve,
                    "a" | "A" | "always" => ApprovalDecision::ApproveForSession,
                    _ => ApprovalDecision::Deny,
                };
                session.ops.send(Op::Approval { call_id, decision })?;
            }
            EventKind::ToolCallBegin { tool, input, .. } => eprintln!("\n● {tool} {}", brief(&input)),
            EventKind::ToolCallEnd { output, is_error, .. } => {
                let mark = if is_error { "✗" } else { "⎿" };
                let lines: Vec<&str> = output.lines().collect();
                for line in lines.iter().take(4) {
                    eprintln!("  {mark} {line}");
                }
                if lines.len() > 4 {
                    eprintln!("  … {} more lines", lines.len() - 4);
                }
            }
            EventKind::TurnComplete => {
                println!();
                return Ok(());
            }
            EventKind::TurnAborted { reason } => {
                eprintln!("\n[aborted: {reason}]");
                return Ok(());
            }
            EventKind::Error { message } => eprintln!("\n[error: {message}]"),
            EventKind::HookNote { event, text, is_error } => {
                let mark = if is_error { "✗" } else { "·" };
                eprintln!("\n{mark} {event} hook: {text}");
            }
            EventKind::Compacting => eprintln!("\n● compacting the context"),
            EventKind::Compacted { .. } => eprintln!("  ⎿ the summary now stands in for the conversation"),
            EventKind::Retrying { attempt, of, reason } => eprintln!("\n[retrying {attempt}/{of}: {reason}]"),
            EventKind::SessionStarted { .. }
            | EventKind::ModelChanged { .. }
            | EventKind::ModeChanged { .. }
            | EventKind::EffortChanged { .. }
            | EventKind::AccountUsed { .. }
            | EventKind::Usage { .. }
            | EventKind::Checkpoint { .. }
            | EventKind::Limits(_)
            | EventKind::Rewound { .. }
            | EventKind::ToolImages { .. }
            | EventKind::Thinking { .. }
            | EventKind::Titled { .. }
            | EventKind::Tokens { .. } => {}
        }
    }
}

/// The most of a call that [`brief`] shows, in characters.
const BRIEF_LEN: usize = 121;

pub(crate) fn brief(input: &serde_json::Value) -> String {
    let field = |k: &str| input.get(k).and_then(|v| v.as_str());
    // A subagent's task: `explore · find the auth code`.
    if let Some(d) = field("description").filter(|_| input.get("prompt").is_some()) {
        return field("subagent_type").map_or(d.to_owned(), |t| format!("{t} · {d}"));
    }
    // A task list: `2/5 done`; the TUI draws the list itself.
    if let Some(todos) = sqwrt_tools::builtin::todos(input) {
        let done = todos.iter().filter(|t| t.status == sqwrt_tools::builtin::TodoStatus::Completed).count();
        return format!("{done}/{} done", todos.len());
    }
    // A script: its first line.
    if let Some(code) = field("code") {
        return cut(code.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or_default(), BRIEF_LEN);
    }
    let s = match (field("command"), field("pattern"), field("path")) {
        // Like a shell's trailing `&`.
        (Some(c), ..) if input.get("background").and_then(|b| b.as_bool()) == Some(true) => format!("{c} &"),
        (Some(c), ..) => c.to_owned(),
        (None, Some(p), Some(path)) => format!("{p}  in {path}"),
        (None, Some(p), None) => p.to_owned(),
        (None, None, Some(path)) => path.to_owned(),
        // No input, or one without fields: a screenshot takes none.
        _ if input.is_null() || input.as_object().is_some_and(|o| o.is_empty()) => String::new(),
        // web_fetch, web_search, bash_output and kill_shell.
        _ => field("url").or(field("query")).or(field("id")).map_or_else(|| input.to_string(), str::to_owned),
    };
    cut(&s, BRIEF_LEN)
}
