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
use crate::front::{Family, Whose, question, title};
use crate::i18n::t;
use crate::permissions::Saved;

use crate::front::brief;

const MCP_WAIT: std::time::Duration = std::time::Duration::from_secs(30);

/// Whether the last turn finished: one that was cut short fails a one-shot
/// prompt.
pub async fn run(store: &Store, model: Option<String>, prompt: Option<String>, yolo: bool) -> Result<bool> {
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
    if crate::agents::Agents::load(store.dir(), &cwd).untrusted() {
        eprintln!("agents: this project's subagents are off until you trust them — review them with /agents in the TUI");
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
    let rules = &shared.rules;
    if yolo {
        agent.mode = Mode::Bypass;
    }
    let (tx, mut events) = unbounded_channel();
    let session = agent.spawn(tx, None);
    let mut stdin = BufReader::new(tokio::io::stdin()).lines();
    let mut heard = Heard::default();

    if let Some(prompt) = prompt {
        session.ops.send(Op::UserInput { text: prompt, images: vec![] })?;
        return drive(&session, rules, &mut heard, &mut events, &mut stdin).await;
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
        drive(&session, rules, &mut heard, &mut events, &mut stdin).await?;
    }
    Ok(true)
}

/// What earlier events told, for the turns after them.
#[derive(Default)]
struct Heard {
    family: Family,
    /// The account that answered last.
    account: Option<String>,
}

/// Render events until the current turn ends: the answer on stdout, the
/// rest on stderr. Whether it finished rather than was cut short.
async fn drive(
    session: &SessionHandle,
    rules: &Saved,
    heard: &mut Heard,
    events: &mut UnboundedReceiver<Event>,
    stdin: &mut Lines<BufReader<Stdin>>,
) -> Result<bool> {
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
        let child = heard.family.whose(Some(session.id), &event) != Whose::Main;
        match event.kind {
            EventKind::TextDelta { .. } | EventKind::TurnComplete | EventKind::TurnAborted { .. } if child => {}
            EventKind::ToolCallBegin { tool, input, .. } if child => eprintln!("  ↳ {}", title(&tool, &input)),
            EventKind::ToolCallEnd { is_error: true, output, .. } if child => {
                eprintln!("    ✗ {}", output.lines().next().unwrap_or_default())
            }
            EventKind::ToolCallEnd { .. } if child => {}
            EventKind::TextDelta { text } => {
                print!("{text}");
                std::io::stdout().flush()?;
            }
            EventKind::ApprovalRequest { call_id, tool, input, reason, suggested } => {
                let why = reason.map(|r| format!("  ({r})")).unwrap_or_default();
                eprint!("\n? {} {}{why}  [y]es / [a]lways / [N]o: ", question(&tool), brief(&input));
                std::io::stderr().flush()?;
                let Some(answer) = stdin.next_line().await? else {
                    // A pipe or a script that closed stdin cannot say yes: say why the call does not run.
                    eprintln!("no\n[stdin is closed, so nobody can answer: denied. --yolo runs every call without asking]");
                    session.ops.send(Op::Approval { call_id, decision: ApprovalDecision::Deny })?;
                    continue;
                };
                let decision = match answer.trim() {
                    "y" | "Y" | "yes" => ApprovalDecision::Approve,
                    "a" | "A" | "always" => {
                        // Kept for the project before the call runs, so the
                        // next one like it already finds the rules.
                        match rules.allow(&suggested) {
                            Ok(()) if suggested.is_empty() => {}
                            Ok(()) => {
                                let root = sqwrt_tools::platform::shown(rules.root());
                                eprintln!("{}", t!("always allowed in {}: {}", root, suggested.join(", ")))
                            }
                            Err(e) => eprintln!("{}", t!("could not save the rules: {}", format!("{e:#}"))),
                        }
                        ApprovalDecision::Always { rules: suggested, save: true }
                    }
                    _ => ApprovalDecision::Deny,
                };
                session.ops.send(Op::Approval { call_id, decision })?;
            }
            EventKind::ToolCallBegin { tool, input, .. } => eprintln!("\n● {}", title(&tool, &input)),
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
                return Ok(true);
            }
            EventKind::TurnAborted { reason } => {
                eprintln!("\n[aborted: {reason}]");
                return Ok(false);
            }
            EventKind::Error { message } => eprintln!("\n[error: {message}]"),
            EventKind::HookNote { event, text, is_error } => {
                let mark = if is_error { "✗" } else { "·" };
                eprintln!("\n{mark} {event} hook: {text}");
            }
            EventKind::Compacting => eprintln!("\n● compacting the context"),
            EventKind::Compacted { .. } => eprintln!("  ⎿ the summary now stands in for the conversation"),
            EventKind::Retrying { attempt, of, reason } => eprintln!("\n[retrying {attempt}/{of}: {reason}]"),
            // A subagent's model, mode, account and checkpoints are its own.
            EventKind::ModelChanged { model } if !child => eprintln!("\n[model: {model}]"),
            EventKind::ModeChanged { mode } if !child => eprintln!("\n[mode: {}]", mode.name()),
            EventKind::EffortChanged { effort } if !child => {
                eprintln!("\n[effort: {}]", effort.map_or("the model's default", |e| e.name()))
            }
            EventKind::AccountUsed { account } if !child => {
                // The first account is no news; another taking over is.
                if heard.account.as_ref().is_some_and(|a| *a != account) {
                    eprintln!("\n[account {account} answers now]");
                }
                heard.account = Some(account);
            }
            EventKind::Checkpoint { note: Some(why), .. } if !child => eprintln!("\n[files not saved for /rewind: {why}]"),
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
