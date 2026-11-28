//! Plain line-mode frontend: a stand-in until the TUI exists, and the
//! headless mode afterwards.

use std::io::Write;
use std::sync::Arc;

use anyhow::{Context, Result};
use sqwrt_core::{Agent, Policy, SessionHandle};
use sqwrt_protocol::{ApprovalDecision, Event, EventKind, Op};
use sqwrt_providers::{Pool, Store};
use sqwrt_tools::{ToolContext, ToolRegistry};
use tokio::io::{AsyncBufReadExt, BufReader, Lines, Stdin};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

const MAX_TOKENS: u32 = 8192;

pub async fn run(store: &Store, model: Option<String>, prompt: Option<String>) -> Result<()> {
    let config = store.load_config()?;
    let model_ref = model
        .or_else(|| config.default_model.clone())
        .context("no model selected — pass `-m provider/model` or set one with `sqwrt use`")?;
    let (provider, model) = config.resolve(&model_ref)?;
    let pool = Pool::new(reqwest::Client::new(), provider, &store.load_credentials()?)?;

    let cwd = std::env::current_dir()?;
    let agent = Agent {
        provider: Arc::new(pool),
        model: model.to_owned(),
        tools: ToolRegistry::builtins(),
        policy: Policy::default(),
        system: Some(format!(
            "You are sqwrt, a coding agent working in {} on {}. Use the tools to inspect and change \
             the project. Be concise.",
            cwd.display(),
            std::env::consts::OS
        )),
        ctx: ToolContext { cwd },
        max_tokens: MAX_TOKENS,
    };
    let (tx, mut events) = unbounded_channel();
    let session = agent.spawn(tx, None);
    let mut stdin = BufReader::new(tokio::io::stdin()).lines();

    if let Some(prompt) = prompt {
        session.ops.send(Op::UserInput { text: prompt })?;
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
        session.ops.send(Op::UserInput { text: line })?;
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
        };
        match event.kind {
            EventKind::TextDelta { text } => {
                print!("{text}");
                std::io::stdout().flush()?;
            }
            EventKind::ApprovalRequest { call_id, tool, input } => {
                eprint!("\n? allow {tool} {}  [y]es / [a]lways / [N]o: ", brief(&input));
                std::io::stderr().flush()?;
                let answer = stdin.next_line().await?.unwrap_or_default();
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
            EventKind::SessionStarted { .. } => {}
        }
    }
}

fn brief(input: &serde_json::Value) -> String {
    let s = match input.get("command").or_else(|| input.get("path")).and_then(|v| v.as_str()) {
        Some(s) => s.to_owned(),
        None => input.to_string(),
    };
    match s.char_indices().nth(120) {
        Some((i, _)) => format!("{}…", &s[..i]),
        None => s,
    }
}
