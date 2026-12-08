//! Plain line-mode frontend: used for one-shot prompts and when stdout is
//! not a terminal.
//!
//! With `--json` stdout carries JSON Lines instead: every event as the
//! protocol serializes it, subagents' included, and after each turn of the
//! main session a `result` object (see [`Json`]). What is for a person
//! (warnings, the approval question) stays on stderr; what would only
//! repeat the events there (calls, retries, the banner, the `›` prompt)
//! is left out.

use std::io::Write;
use std::sync::Arc;
use std::time::Instant;

use anyhow::{Context, Result};
use serde_json::{Value, json};
use sqwrt_core::SessionHandle;
use sqwrt_llm::Tokens;
use sqwrt_protocol::{ApprovalDecision, Event, EventKind, Mode, Op, SessionId};
use sqwrt_providers::Store;
use tokio::io::{AsyncBufReadExt, BufReader, Lines, Stdin};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

use crate::agent::{self, StoreResolver};
use crate::front::{Family, Whose, question, title};
use crate::permissions::Saved;

use crate::front::brief;
use crate::i18n::{plural, t, tr};

const MCP_WAIT: std::time::Duration = std::time::Duration::from_secs(30);

/// What line mode was asked for on the command line.
#[derive(Default)]
pub struct Options {
    pub model: Option<String>,
    /// One prompt, then exit; without it prompts are read from stdin.
    pub prompt: Option<String>,
    pub yolo: bool,
    /// JSON Lines on stdout instead of text.
    pub json: bool,
    /// Carry on a saved session of this folder instead of a new one.
    pub resume: Option<Resume>,
}

/// Which saved session to carry on.
pub enum Resume {
    /// This id, or the start of one.
    Id(String),
    /// The one used last in this folder.
    Last,
}

/// Whether the last turn finished: one that was cut short fails a one-shot
/// prompt.
pub async fn run(store: &Store, opts: Options) -> Result<bool> {
    let Options { model, prompt, yolo, json, resume } = opts;
    let config = store.load_config()?;
    let model_ref = model
        .or_else(|| config.default_model.clone())
        .context(t!("no model selected — pass `-m provider/model` or set one with `sqwrt use`"))?;
    let resolver = Arc::new(StoreResolver::new(store.clone()));
    let cwd = std::env::current_dir()?;
    // Unlike the TUI, a one-shot run has no later turn to pick up late
    // servers, so wait for them before the first request.
    let shared = agent::Shared::new(store, &cwd);
    let mcp = &shared.mcp;
    mcp.ready(MCP_WAIT).await;
    for e in shared.hooks.errors() {
        eprintln!("hooks: {}", tr(&e));
    }
    if shared.hooks.untrusted() {
        eprintln!("hooks: {}", t!("this project's hooks are off until you trust them — review them with /hooks in the TUI"));
    }
    for e in mcp.config_errors() {
        eprintln!("mcp: {}", tr(e));
    }
    if mcp.untrusted() {
        eprintln!("mcp: {}", t!("this project's servers are off until you trust them — review them with /mcp in the TUI"));
    }
    if crate::agents::Agents::load(store.dir(), &cwd).untrusted() {
        eprintln!("agents: {}", t!("this project's subagents are off until you trust them — review them with /agents in the TUI"));
    }
    for s in mcp.servers() {
        match &s.status {
            sqwrt_mcp::Status::Failed(why) => {
                let sandboxed = if s.confined { format!(" {}", t!("(it ran sandboxed)")) } else { String::new() };
                eprintln!("mcp: {}: {}{sandboxed}", s.name, tr(why))
            }
            sqwrt_mcp::Status::Connecting => eprintln!("mcp: {}: {}", s.name, t!("still connecting after 30s")),
            sqwrt_mcp::Status::Ready | sqwrt_mcp::Status::Untrusted | sqwrt_mcp::Status::Off => {}
        }
    }
    let sessions = agent::sessions(store, &cwd);
    let resumed = resume.map(|r| pick(&sessions, &r)).transpose()?;
    let mut agent = agent::build(resolver, &shared, &model_ref, cwd)?;
    let rules = &shared.rules;
    if yolo {
        agent.mode = Mode::Bypass;
    }
    let (tx, mut events) = unbounded_channel();
    let session = match resumed {
        Some(id) => agent.resume(tx, id, sessions.load(id)?),
        None => agent.spawn(tx, None),
    };
    // Scripts pick the id up here, to `--resume` it later; JSON has it in
    // every line.
    if !json {
        eprintln!("{}", t!("session {}", session.id));
    }
    let mut json = json.then(|| Json::new(store.clone(), model_ref.clone()));
    let mut stdin = BufReader::new(tokio::io::stdin()).lines();
    let mut heard = Heard::default();

    if let Some(prompt) = prompt {
        session.ops.send(Op::UserInput { text: prompt, images: vec![] })?;
        return drive(&session, rules, &mut heard, &mut json, &mut events, &mut stdin).await;
    }

    if json.is_none() {
        eprintln!("sqwrt · {model_ref} · {}", t!("ctrl-c interrupts, ctrl-d exits"));
    }
    loop {
        if json.is_none() {
            eprint!("\n› ");
            std::io::stderr().flush()?;
        }
        let Some(line) = stdin.next_line().await? else { break };
        if line.trim().is_empty() {
            continue;
        }
        session.ops.send(Op::UserInput { text: line, images: vec![] })?;
        drive(&session, rules, &mut heard, &mut json, &mut events, &mut stdin).await?;
    }
    Ok(true)
}

/// The saved session of this folder `resume` names: a whole id, the
/// start of one, or the latest.
fn pick(sessions: &crate::sessions::Sessions, resume: &Resume) -> Result<SessionId> {
    let saved = sessions.list();
    match resume {
        Resume::Last => saved.first().map(|s| s.id).context(t!("no session to continue in this folder")),
        Resume::Id(id) => {
            let id = id.trim();
            let mut like = saved.iter().filter(|s| s.id.to_string().starts_with(id));
            match (like.next(), like.next()) {
                _ if id.is_empty() => anyhow::bail!(t!("`{}` is not a session id", id)),
                (Some(s), None) => Ok(s.id),
                (Some(_), Some(_)) => anyhow::bail!(t!("`{}` is the start of more than one session id", id)),
                (None, _) => anyhow::bail!(t!("no session `{}` in this folder", id)),
            }
        }
    }
}

/// `--json`: every event a line on stdout, as the protocol serializes it,
/// and when a turn of the main session ends, a line of its own:
///
/// `{"type":"result","session":…,"finished":…,"text":…,"usage":{…},"duration_ms":…}`
///
/// `text` is what the main session said after its last tool call; `usage`
/// counts the tokens of every response in the turn, subagents' too, and
/// `cost_usd` when the model has a price. A turn cut short says why in
/// `reason`.
struct Json {
    store: Store,
    /// The main session's model, which the cost is priced at.
    model: String,
    started: Instant,
    text: String,
    tokens: Tokens,
    cost: Option<f64>,
}

impl Json {
    fn new(store: Store, model: String) -> Self {
        Self { store, model, started: Instant::now(), text: String::new(), tokens: Tokens::default(), cost: None }
    }

    /// A turn starts: nothing said or spent in it yet.
    fn begin(&mut self) {
        self.started = Instant::now();
        self.text.clear();
        self.tokens = Tokens::default();
        self.cost = None;
    }

    /// Write `event` out and keep what the result needs of it.
    fn event(&mut self, event: &Event, child: bool) -> Result<()> {
        match &event.kind {
            EventKind::TextDelta { text } if !child => self.text.push_str(text),
            EventKind::ToolCallBegin { .. } if !child => self.text.clear(),
            EventKind::ModelChanged { model } if !child => self.model.clone_from(model),
            &EventKind::Tokens { input, output, cache_read, cache_write } => {
                let tokens = Tokens { input, output, cache_read, cache_write };
                self.tokens += tokens;
                if let Some(price) = self.store.load_config().ok().and_then(|c| c.price(&self.model)) {
                    *self.cost.get_or_insert(0.0) += price.usd(&tokens);
                }
            }
            _ => {}
        }
        line(&serde_json::to_value(event)?)
    }

    /// The turn of `session` ended; `reason` when it was cut short.
    fn result(&self, session: SessionId, reason: Option<&str>) -> Result<()> {
        line(&self.summary(session, reason))
    }

    fn summary(&self, session: SessionId, reason: Option<&str>) -> Value {
        let t = &self.tokens;
        let mut usage = json!({ "input": t.input, "output": t.output, "cache_read": t.cache_read, "cache_write": t.cache_write });
        if let Some(cost) = self.cost {
            usage["cost_usd"] = cost.into();
        }
        let mut result = json!({
            "type": "result",
            "session": session,
            "finished": reason.is_none(),
            "text": self.text,
            "usage": usage,
            "duration_ms": self.started.elapsed().as_millis() as u64,
        });
        if let Some(reason) = reason {
            result["reason"] = reason.into();
        }
        result
    }
}

/// One JSON line on stdout, flushed: a script reads it as it comes.
fn line(value: &Value) -> Result<()> {
    let mut out = std::io::stdout().lock();
    serde_json::to_writer(&mut out, value)?;
    out.write_all(b"\n")?;
    out.flush()?;
    Ok(())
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
    json: &mut Option<Json>,
    events: &mut UnboundedReceiver<Event>,
    stdin: &mut Lines<BufReader<Stdin>>,
) -> Result<bool> {
    if let Some(json) = json.as_mut() {
        json.begin();
    }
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
        if let Some(json) = json.as_mut() {
            json.event(&event, child)?;
            match &event.kind {
                // Asked on stderr and answered on stdin, as without --json.
                EventKind::ApprovalRequest { .. } => {}
                EventKind::TurnComplete if !child => {
                    json.result(session.id, None)?;
                    return Ok(true);
                }
                EventKind::TurnAborted { reason } if !child => {
                    json.result(session.id, Some(reason))?;
                    return Ok(false);
                }
                _ => continue,
            }
        }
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
            EventKind::ApprovalRequest { call_id, tool, input, reason, suggested, forced } => {
                let why = reason.map(|r| format!("  ({})", said(&r))).unwrap_or_default();
                eprint!("\n? {} {}{why}  {}", question(&tool), brief(&input), offer(&suggested, forced));
                std::io::stderr().flush()?;
                let Some(line) = stdin.next_line().await? else {
                    // A pipe or a script that closed stdin cannot say yes: say why the call does not run.
                    eprintln!("{}\n{}", t!("no"), t!("[stdin is closed, so nobody can answer: denied. --yolo runs every call without asking]"));
                    session.ops.send(Op::Approval { call_id, decision: ApprovalDecision::Deny })?;
                    continue;
                };
                let decision = match answer(&line, &suggested, forced) {
                    Answer::Once => ApprovalDecision::Approve,
                    Answer::Always => {
                        // Kept for the project before the call runs, so the
                        // next one like it already finds the rules.
                        match rules.allow(&suggested) {
                            Ok(()) => {
                                let root = sqwrt_tools::platform::shown(rules.root());
                                eprintln!("{}", t!("always allowed in {}: {}", root, suggested.join(", ")))
                            }
                            Err(e) => eprintln!("{}", t!("could not save the rules: {}", format!("{e:#}"))),
                        }
                        ApprovalDecision::Always { rules: suggested, save: true }
                    }
                    Answer::Session => {
                        // None suggested is the whole tool, for the session.
                        let allowed = if suggested.is_empty() { tool.clone() } else { suggested.join(", ") };
                        eprintln!("{}", t!("allowed for this session: {}", allowed));
                        ApprovalDecision::Always { rules: suggested, save: false }
                    }
                    Answer::No => ApprovalDecision::Deny,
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
                    eprintln!("  {}", plural((lines.len() - 4) as u64, "… {} more lines", "… {} more lines"));
                }
            }
            EventKind::TurnComplete => {
                println!();
                return Ok(true);
            }
            EventKind::TurnAborted { reason } => {
                eprintln!("\n{}", t!("[aborted: {}]", said(&reason)));
                return Ok(false);
            }
            EventKind::Error { message } => eprintln!("\n{}", t!("[error: {}]", said(&message))),
            EventKind::HookNote { event, text, is_error } => {
                let mark = if is_error { "✗" } else { "·" };
                eprintln!("\n{mark} {}", t!("{} hook: {}", event, tr(&text)));
            }
            EventKind::Compacting => eprintln!("\n● {}", t!("compacting the context")),
            EventKind::Compacted { .. } => eprintln!("  ⎿ {}", t!("the summary now stands in for the conversation")),
            EventKind::Retrying { attempt, of, reason } => eprintln!("\n{}", t!("[retrying {}/{}: {}]", attempt, of, said(&reason))),
            // A subagent's model, mode, account and checkpoints are its own.
            EventKind::ModelChanged { model } if !child => eprintln!("\n{}", t!("[model: {}]", model)),
            EventKind::ModeChanged { mode } if !child => eprintln!("\n{}", mode_line(mode)),
            EventKind::EffortChanged { effort } if !child => {
                eprintln!("\n{}", t!("[effort: {}]", effort.map_or(t!("the model's default"), |e| e.name())))
            }
            EventKind::AccountUsed { account } if !child => {
                // The first account is no news; another taking over is.
                if heard.account.as_ref().is_some_and(|a| *a != account) {
                    eprintln!("\n{}", t!("[account {} answers now]", account));
                }
                heard.account = Some(account);
            }
            EventKind::Checkpoint { note: Some(why), .. } if !child => eprintln!("\n{}", t!("[files not saved for /rewind: {}]", tr(&why))),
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

/// What can be answered to a question, as the line under it offers:
/// "always" when there are rules to save, "session" when a rule can lift
/// the question at all.
fn offer(suggested: &[String], forced: bool) -> String {
    let mut choices = vec![t!("[y]es").to_owned()];
    if !forced && !suggested.is_empty() {
        choices.push(t!("[a]lways: {}", suggested.join(", ")));
    }
    if !forced {
        choices.push(t!("[s]ession").to_owned());
    }
    choices.push(t!("[N]o").to_owned());
    format!("{}: ", choices.join(" / "))
}

#[derive(Debug, PartialEq, Eq)]
enum Answer {
    Once,
    Always,
    Session,
    No,
}

/// What a line typed under a question says, in English or Russian. An
/// "always" or a "session" that was not offered is a yes for this call;
/// anything not understood is a no.
fn answer(line: &str, suggested: &[String], forced: bool) -> Answer {
    match line.trim().to_lowercase().as_str() {
        "y" | "yes" | "д" | "да" => Answer::Once,
        "a" | "always" | "в" | "всегда" if !forced && !suggested.is_empty() => Answer::Always,
        "s" | "session" | "с" | "сессия" if !forced => Answer::Session,
        "a" | "always" | "в" | "всегда" | "s" | "session" | "с" | "сессия" => Answer::Once,
        _ => Answer::No,
    }
}

/// The line that says the mode changed.
fn mode_line(mode: Mode) -> &'static str {
    match mode {
        Mode::Default => t!("[mode: default]"),
        Mode::Auto => t!("[mode: auto]"),
        Mode::Plan => t!("[mode: plan]"),
        Mode::Bypass => t!("[mode: bypass permissions]"),
    }
}

/// Text the core made (an approval's reason, why a turn ended), in the
/// user's language. The session joins reasons with ` · `, and so do some
/// single texts: each reason on its own when every one is known, else the
/// text whole.
pub(crate) fn said(text: &str) -> String {
    let parts: Vec<&str> = text.split(" · ").collect();
    let each: Vec<_> = parts.iter().map(|part| tr(part)).collect();
    if parts.len() > 1 && each.iter().zip(&parts).all(|(ru, en)| ru != en) {
        return each.join(" · ");
    }
    tr(text).into_owned()
}

/// An error and its causes on one line, as `{e:#}` has them, each in the
/// user's language.
pub(crate) fn chain(e: &anyhow::Error) -> String {
    e.chain().map(|cause| tr(&cause.to_string()).into_owned()).collect::<Vec<_>>().join(": ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::{Lang, scoped};

    #[test]
    fn line_mode_in_russian() {
        let _ru = scoped(Lang::Ru);
        assert_eq!(t!("[aborted: {}]", said("interrupted")), "[прервано: прервано]");
        assert_eq!(t!("[retrying {}/{}: {}]", 1, 3, said("transport error: the stream ended before the answer did")), "[повтор 1/3: ошибка соединения: поток закончился раньше ответа]");
        assert_eq!(mode_line(Mode::Plan), "[режим: план]");
        assert_eq!(t!("[y]es / [a]lways / [N]o: "), "[y] да / [a] всегда / [N] нет: ");
        assert_eq!(plural(1, "… {} more lines", "… {} more lines"), "… ещё 1 строка");
        assert_eq!(plural(7, "… {} more lines", "… {} more lines"), "… ещё 7 строк");
        // Text that is no one's to translate goes through as it came.
        assert_eq!(said("the model's own words · and more"), "the model's own words · and more");
    }

    #[test]
    fn a_question_offers_what_can_lift_it_and_reads_the_answer() {
        let _en = scoped(Lang::En);
        let rules = vec!["bash(npm test *)".to_owned()];
        assert_eq!(offer(&rules, false), "[y]es / [a]lways: bash(npm test *) / [s]ession / [N]o: ");
        assert_eq!(offer(&[], false), "[y]es / [s]ession / [N]o: ");
        assert_eq!(offer(&rules, true), "[y]es / [N]o: ", "leaving the sandbox is asked every time");
        for (typed, want) in [("y", Answer::Once), ("Да", Answer::Once), ("a", Answer::Always), ("всегда", Answer::Always), ("s", Answer::Session), ("с", Answer::Session), ("", Answer::No), ("nope", Answer::No)] {
            assert_eq!(answer(typed, &rules, false), want, "{typed:?}");
        }
        assert_eq!(answer("a", &[], false), Answer::Once, "nothing to save: a yes for this call");
        assert_eq!((answer("a", &rules, true), answer("s", &rules, true)), (Answer::Once, Answer::Once));
        let _ru = scoped(Lang::Ru);
        assert_eq!(offer(&rules, false), "[y] да / [a] всегда: bash(npm test *) / [s] только в этой сессии / [N] нет: ");
    }

    #[test]
    fn line_mode_in_english_is_as_it_was() {
        let _en = scoped(Lang::En);
        assert_eq!(t!("[aborted: {}]", said("interrupted")), "[aborted: interrupted]");
        assert_eq!(mode_line(Mode::Bypass), "[mode: bypass permissions]");
        assert_eq!(plural(1, "… {} more lines", "… {} more lines"), "… 1 more lines");
        assert_eq!(said("runs outside the sandbox · rm -r"), "runs outside the sandbox · rm -r");
    }
}
