//! Hyphae: the `task` tool starts a subagent, a session of its own with a
//! fresh context, gives it one job and returns its final report. Its events
//! go to the parent's bus under its own session id, so a client can show
//! what it does; approvals, mode changes and interrupts reach it through
//! the parent.

use std::sync::Arc;

use futures::future::BoxFuture;
use serde::Deserialize;
use serde_json::{Value, json};
use sqwrt_llm::{Message, Provider, Tokens};
use sqwrt_protocol::{EventKind, Op, SessionId};
use sqwrt_tools::worktree::Worktree;
use sqwrt_tools::{Children, Risk, Tool, ToolContext, ToolOutput};
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};

use crate::{Agent, Journal};

/// Writes down what a subagent spends under the session it works for, and
/// nothing else of it.
struct Spending {
    session: SessionId,
    journal: Arc<dyn Journal>,
}

impl Journal for Spending {
    fn record(&self, _session: SessionId, _message: &Message) {}

    fn spent(&self, _session: SessionId, model: &str, tokens: Tokens) {
        self.journal.spent(self.session, model, tokens);
    }
}

/// A kind of subagent: when to use it, its instructions, what it may use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentDef {
    pub name: String,
    pub description: String,
    /// Added to the subagent's system prompt.
    pub prompt: String,
    /// Tool names it gets; None for all of the parent's.
    pub tools: Option<Vec<String>>,
    /// `provider/model`; None runs on the parent's model.
    pub model: Option<String>,
    /// Where it was defined: built-in, project, user or claude.
    pub source: &'static str,
}

/// Builds the agent for a definition, given the parent's provider and model.
pub type AgentFactory =
    Arc<dyn Fn(&AgentDef, Arc<dyn Provider>, String) -> Result<Agent, String> + Send + Sync>;

pub struct TaskTool {
    defs: Vec<AgentDef>,
    factory: AgentFactory,
    description: String,
    /// The `provider/model`s a subagent may be put on; asked each time, since
    /// providers come and go while a session runs.
    models: Option<Models>,
}

/// Lists the connected models, as `provider/model`.
pub type Models = Arc<dyn Fn() -> Vec<String> + Send + Sync>;

/// How many models the tool's schema names before it only counts them.
const MODELS_SHOWN: usize = 30;

impl TaskTool {
    pub fn new(defs: Vec<AgentDef>, factory: AgentFactory) -> Self {
        let mut description = String::from(
            "Start a subagent with a fresh context for a self-contained task: a broad search, an investigation, \
             or a change that takes many steps. It works on its own and returns one final report; only that \
             report enters your context. Give it everything it needs in `prompt`, since it does not see this \
             conversation, and say what the report should contain. Several task calls in one message run in \
             parallel. Subagents that change files at the same time should each get `isolation: \"worktree\"`: \
             a git worktree of its own, whose changes you are told how to bring in.\n\nAgents:",
        );
        for d in &defs {
            description.push_str(&format!("\n- {}: {}", d.name, d.description));
        }
        Self {
            defs,
            factory,
            description,
            models: None,
        }
    }

    /// Let the model put a subagent on another connected model when the
    /// user asks for one.
    pub fn with_models(mut self, models: Models) -> Self {
        self.models = Some(models);
        self
    }
}

/// `names`, the first few by name and the rest by count.
fn some_of(names: &[String]) -> String {
    let shown = names.iter().take(MODELS_SHOWN).map(String::as_str).collect::<Vec<_>>().join(", ");
    match names.len().saturating_sub(MODELS_SHOWN) {
        0 => shown,
        more => format!("{shown} and {more} more"),
    }
}

#[derive(Deserialize)]
struct Input {
    #[serde(default)]
    description: String,
    prompt: String,
    subagent_type: Option<String>,
    model: Option<String>,
    isolation: Option<String>,
}

/// Takes a child's op channel back out of the parent's list when the
/// task ends, however it ends.
struct Registered {
    children: Children,
    ops: UnboundedSender<Op>,
}

impl Drop for Registered {
    fn drop(&mut self) {
        self.children
            .lock()
            .unwrap()
            .retain(|c| !c.same_channel(&self.ops));
    }
}

impl Tool for TaskTool {
    fn name(&self) -> &str {
        "task"
    }

    fn description(&self) -> &str {
        &self.description
    }

    fn input_schema(&self) -> Value {
        let names: Vec<&str> = self.defs.iter().map(|d| d.name.as_str()).collect();
        let mut schema = json!({
            "type": "object",
            "properties": {
                "description": { "type": "string", "description": "What it is for, in 3-6 words" },
                "prompt": { "type": "string", "description": "The full task for the subagent" },
                "subagent_type": { "type": "string", "enum": names, "description": "Which agent; general-purpose when omitted" },
                "isolation": {
                    "type": "string",
                    "enum": ["worktree"],
                    "description": "Work in a git worktree of its own, made from the files as they are now, so that its changes do not touch this folder or another subagent's: for subagents that edit files in parallel. Left out, it works here."
                }
            },
            "required": ["description", "prompt"]
        });
        // Which model does the work is the user's choice, not something to optimize.
        if let Some(models) = self.models.as_ref().map(|m| m()).filter(|m| !m.is_empty()) {
            schema["properties"]["model"] = json!({
                "type": "string",
                "description": format!(
                    "Run the subagent on another connected model, as `provider/model`. Only when the user asked for \
                     a particular model for it; left out, it runs on yours. Connected: {}.",
                    some_of(&models)
                ),
            });
        }
        schema
    }

    /// The subagent's own tool calls ask for permission themselves.
    fn risk(&self) -> Risk {
        Risk::ReadOnly
    }

    fn run<'a>(&'a self, input: Value, ctx: &'a ToolContext) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            let input: Input = match serde_json::from_value(input) {
                Ok(i) => i,
                Err(e) => return ToolOutput::err(format!("invalid input: {e}")),
            };
            let Some(link) = ctx.session.clone() else {
                return ToolOutput::err("subagents need a running session");
            };
            let wanted = input.subagent_type.as_deref().unwrap_or("general-purpose");
            let Some(def) = self
                .defs
                .iter()
                .find(|d| d.name == wanted)
            else {
                let names: Vec<&str> = self.defs.iter().map(|d| d.name.as_str()).collect();
                return ToolOutput::err(format!("no agent `{wanted}`; there are: {}", names.join(", ")));
            };
            // A model asked for by name replaces the definition's own.
            let chosen;
            let def = match input.model.as_deref().map(str::trim).filter(|m| !m.is_empty()) {
                Some(model) => {
                    let connected = self.models.as_ref().map(|m| m()).unwrap_or_default();
                    if !connected.iter().any(|c| c == model) {
                        return ToolOutput::err(format!("`{model}` is not a connected model. Connected: {}", some_of(&connected)));
                    }
                    chosen = AgentDef { model: Some(model.to_owned()), ..def.clone() };
                    &chosen
                }
                None => def,
            };
            let mut agent = match (self.factory)(def, link.provider.clone(), link.model.clone()) {
                Ok(a) => a,
                Err(e) => return ToolOutput::err(format!("could not start `{}`: {e}", def.name)),
            };
            agent.mode = link.mode;
            // On the parent's model the parent's effort, window and eyes
            // fit; a model of its own brings its own (set by the factory).
            if def.model.is_none() {
                agent.effort = link.effort;
                agent.context_window = link.context_window;
                agent.vision = link.vision;
            }
            agent.approved = (*link.approved).clone();
            // What it reads is in the parent's context once it reports, and
            // what the parent read may be in its prompt: one footprint for both.
            agent.ctx.footprint = ctx.footprint.clone();
            // A subagent's conversation is its own and not kept, but what
            // it spends is the session's.
            agent.journal = agent.journal.take().map(|j| Arc::new(Spending { session: link.id, journal: j }) as Arc<dyn Journal>);

            let label = if input.description.is_empty() { def.name.clone() } else { input.description.clone() };
            let mut prompt = input.prompt;
            let worktree = match input.isolation.as_deref() {
                Some("worktree") => match Worktree::create(&ctx.cwd, &label).await {
                    Ok(w) => {
                        prompt = format!(
                            "You work in a git worktree of your own: {}. Use paths there; the folder you were started \
                             from ({}) stays as it is, and what you change is handed over from the worktree.\n\n{prompt}",
                            sqwrt_tools::platform::shown(&w.cwd),
                            sqwrt_tools::platform::shown(&ctx.cwd)
                        );
                        agent.ctx.cwd = w.cwd.clone();
                        Some(w)
                    }
                    Err(e) => return ToolOutput::err(format!("could not make a worktree for `{label}`: {e}")),
                },
                Some(other) => return ToolOutput::err(format!("unknown isolation `{other}`; the one there is is `worktree`")),
                None => None,
            };

            let (tx, mut events) = unbounded_channel();
            let handle = agent.spawn_child(tx, link.id, link.call_id.clone());
            link.children.lock().unwrap().push(handle.ops.clone());
            let _registered = Registered {
                children: link.children.clone(),
                ops: handle.ops.clone(),
            };
            if handle
                .ops
                .send(Op::UserInput { text: prompt, images: vec![] })
                .is_err()
            {
                // A worktree made for it would be left behind with its branch.
                if let Some(w) = worktree {
                    let _ = w.finish().await;
                }
                return ToolOutput::err("the subagent did not start");
            }

            // The report is what it says after its last tool call.
            let mut report = String::new();
            let mut calls = 0;
            let ended = loop {
                let Some(ev) = events.recv().await else {
                    break Err("the subagent stopped".to_owned());
                };
                let kind = ev.kind.clone();
                let _ = link.events.send(ev);
                match kind {
                    EventKind::TextDelta { text } => report.push_str(&text),
                    EventKind::ToolCallBegin { .. } => {
                        calls += 1;
                        report.clear();
                    }
                    EventKind::ApprovalRequest { .. } => report.clear(),
                    // The broken response's text is thrown away; so is ours.
                    EventKind::Retrying { .. } => report.clear(),
                    EventKind::TurnComplete => break Ok(()),
                    EventKind::TurnAborted { reason } => break Err(reason),
                    _ => {}
                }
            };
            // What it changed in its worktree, and how to bring that in.
            let handed = match worktree {
                Some(w) => {
                    let (shown, apply, branch) = (w.shown(&ctx.cwd), w.apply(&ctx.cwd), w.branch.clone());
                    match w.finish().await {
                        Ok(Some(stat)) => format!(
                            "\n\nIts changes are in the worktree {shown} (branch {branch}), not in this folder:\n{stat}\n\
                             To bring them in: `{apply}`. Then `git worktree remove --force {shown}` and `git branch -D {branch}`."
                        ),
                        Ok(None) => "\n\nIt changed nothing; its worktree is gone.".to_owned(),
                        Err(e) => format!("\n\nIts worktree {shown} could not be looked at: {e}"),
                    }
                }
                None => String::new(),
            };
            match ended {
                Ok(()) if report.trim().is_empty() => ToolOutput::err(format!(
                    "`{label}` finished after {calls} tool calls without a report{handed}"
                )),
                Ok(()) => ToolOutput::ok(format!("{}{handed}", report.trim())),
                Err(why) => {
                    let partial = if report.trim().is_empty() {
                        String::new()
                    } else {
                        format!("\n\nIt had said:\n{}", report.trim())
                    };
                    ToolOutput::err(format!("`{label}` stopped: {why}{partial}{handed}"))
                }
            }
        })
    }
}
