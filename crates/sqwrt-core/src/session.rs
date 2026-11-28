use std::collections::{HashSet, VecDeque};
use std::sync::Arc;

use futures::StreamExt;
use sqwrt_llm::{ContentBlock, LlmError, Message, Provider, Request, Role, StreamEvent};
use sqwrt_protocol::{ApprovalDecision, Event, EventKind, Mode, Op, SessionId};
use sqwrt_tools::{ToolContext, ToolRegistry};
use serde_json::Value;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::task::JoinHandle;

use crate::policy::{Policy, Verdict};

/// Turns a `provider/model` reference into something that can serve it.
pub trait ModelResolver: Send + Sync {
    fn resolve(&self, model_ref: &str) -> Result<(Arc<dyn Provider>, String), String>;
}

/// Where a session's conversation is kept: every message is handed over the
/// moment it joins the history, so a session can be resumed after a crash.
pub trait Journal: Send + Sync {
    fn record(&self, session: SessionId, message: &Message);
}

/// Everything needed to start a session.
pub struct Agent {
    pub provider: Arc<dyn Provider>,
    pub model: String,
    /// Enables [`Op::SetModel`]. Without it model switches are rejected.
    pub resolver: Option<Arc<dyn ModelResolver>>,
    pub tools: ToolRegistry,
    pub policy: Policy,
    pub system: Option<String>,
    pub ctx: ToolContext,
    pub max_tokens: u32,
    pub journal: Option<Arc<dyn Journal>>,
    /// How tool calls get permission; [`Op::SetMode`] changes it.
    pub mode: Mode,
}

/// Told to the model while plan mode is on.
const PLAN_NOTE: &str = "Plan mode is on. Only read-only tools will run; anything that writes or \
executes is refused. Investigate, then answer with a concrete step-by-step plan and wait for the user \
to switch modes before changing anything.";

pub struct SessionHandle {
    pub id: SessionId,
    pub ops: UnboundedSender<Op>,
    pub task: JoinHandle<()>,
}

impl Agent {
    /// Spawn a session task. Events go to `events`, which may be shared by
    /// many sessions (a parent and its subagents).
    pub fn spawn(self, events: UnboundedSender<Event>, parent: Option<SessionId>) -> SessionHandle {
        self.start(events, parent, SessionId::new(), Vec::new())
    }

    /// Continue a saved conversation under its old id; new messages go to the
    /// same journal entry.
    pub fn resume(self, events: UnboundedSender<Event>, id: SessionId, history: Vec<Message>) -> SessionHandle {
        self.start(events, None, id, history)
    }

    fn start(
        self,
        events: UnboundedSender<Event>,
        parent: Option<SessionId>,
        id: SessionId,
        history: Vec<Message>,
    ) -> SessionHandle {
        let (ops_tx, ops_rx) = unbounded_channel();
        let session = Session {
            id,
            agent: self,
            events,
            history,
            approved_tools: HashSet::new(),
            queued: VecDeque::new(),
        };
        let task = tokio::spawn(session.run(parent, ops_rx));
        SessionHandle { id, ops: ops_tx, task }
    }
}

#[derive(Debug)]
enum TurnError {
    Interrupted,
    Llm(LlmError),
}

impl From<LlmError> for TurnError {
    fn from(e: LlmError) -> Self {
        Self::Llm(e)
    }
}

struct ToolCall {
    id: String,
    name: String,
    input: Value,
}

struct Session {
    id: SessionId,
    agent: Agent,
    events: UnboundedSender<Event>,
    history: Vec<Message>,
    approved_tools: HashSet<String>,
    /// Ops that arrived mid-turn and wait for the turn to finish.
    queued: VecDeque<Op>,
}

impl Session {
    fn push(&mut self, message: Message) {
        if let Some(j) = &self.agent.journal {
            j.record(self.id, &message);
        }
        self.history.push(message);
    }

    fn emit(&self, kind: EventKind) {
        // A closed bus means nobody is listening; the session just keeps going
        // until its op channel closes.
        let _ = self.events.send(Event { session: self.id, kind });
    }

    async fn run(mut self, parent: Option<SessionId>, mut ops: UnboundedReceiver<Op>) {
        self.emit(EventKind::SessionStarted { parent });
        loop {
            let op = match self.queued.pop_front() {
                Some(op) => op,
                None => match ops.recv().await {
                    Some(op) => op,
                    None => break,
                },
            };
            let text = match op {
                Op::UserInput { text } => text,
                Op::SetModel { model } => {
                    self.set_model(model);
                    continue;
                }
                Op::SetMode { mode } => {
                    self.set_mode(mode);
                    continue;
                }
                // Approvals and interrupts outside a turn are stale.
                Op::Approval { .. } | Op::Interrupt => continue,
            };

            self.push(Message::user_text(text));
            match self.turn(&mut ops).await {
                Ok(()) => self.emit(EventKind::TurnComplete),
                Err(TurnError::Interrupted) => {
                    self.emit(EventKind::TurnAborted { reason: "interrupted".into() })
                }
                Err(TurnError::Llm(e)) => self.emit(EventKind::TurnAborted { reason: e.to_string() }),
            }
        }
    }

    fn set_mode(&mut self, mode: Mode) {
        self.agent.mode = mode;
        self.emit(EventKind::ModeChanged { mode });
    }

    /// An op that arrives mid-turn: mode changes apply at once, input and
    /// model switches wait for the turn to end.
    fn midturn(&mut self, op: Option<Op>) -> Result<(), TurnError> {
        match op {
            Some(Op::SetMode { mode }) => {
                self.set_mode(mode);
                Ok(())
            }
            op => on_midturn(op, &mut self.queued),
        }
    }

    fn set_model(&mut self, model_ref: String) {
        let resolved = match &self.agent.resolver {
            Some(r) => r.resolve(&model_ref),
            None => Err("this session cannot switch models".into()),
        };
        match resolved {
            Ok((provider, model)) => {
                self.agent.provider = provider;
                self.agent.model = model;
                self.emit(EventKind::ModelChanged { model: model_ref });
            }
            Err(message) => self.emit(EventKind::Error { message }),
        }
    }

    /// Sample, run tools, feed results back, repeat until the model stops calling tools.
    async fn turn(&mut self, ops: &mut UnboundedReceiver<Op>) -> Result<(), TurnError> {
        loop {
            let request = Request {
                model: self.agent.model.clone(),
                system: match (self.agent.mode, &self.agent.system) {
                    (Mode::Plan, Some(s)) => Some(format!("{s}\n\n{PLAN_NOTE}")),
                    (Mode::Plan, None) => Some(PLAN_NOTE.into()),
                    (_, s) => s.clone(),
                },
                messages: self.history.clone(),
                tools: self.agent.tools.specs(),
                max_tokens: self.agent.max_tokens,
            };
            let mut stream = self.agent.provider.stream(request);
            let mut text = String::new();
            let mut calls = Vec::new();

            loop {
                tokio::select! {
                    ev = stream.next() => match ev {
                        None | Some(Ok(StreamEvent::Done { .. })) => break,
                        Some(Ok(StreamEvent::TextDelta(delta))) => {
                            self.emit(EventKind::TextDelta { text: delta.clone() });
                            text.push_str(&delta);
                        }
                        Some(Ok(StreamEvent::ToolUse { id, name, input })) => {
                            calls.push(ToolCall { id, name, input });
                        }
                        Some(Err(e)) => return Err(e.into()),
                    },
                    op = ops.recv() => {
                        if let Err(e) = self.midturn(op) {
                            // Keep what the model already said; drop half-formed tool calls.
                            if !text.is_empty() {
                                self.push(Message {
                                    role: Role::Assistant,
                                    content: vec![ContentBlock::Text { text }],
                                });
                            }
                            return Err(e);
                        }
                    }
                }
            }

            let mut content = Vec::new();
            if !text.is_empty() {
                content.push(ContentBlock::Text { text });
            }
            content.extend(calls.iter().map(|c| ContentBlock::ToolUse {
                id: c.id.clone(),
                name: c.name.clone(),
                input: c.input.clone(),
            }));
            // APIs reject empty messages; a silent reply leaves no trace.
            if !content.is_empty() {
                self.push(Message { role: Role::Assistant, content });
            }

            if calls.is_empty() {
                return Ok(());
            }

            // Every tool_use needs a tool_result, even when interrupted,
            // or the next request is malformed.
            let mut results = Vec::with_capacity(calls.len());
            let mut interrupted = false;
            for call in calls {
                if interrupted {
                    results.push(tool_result(call.id, "interrupted".into(), true));
                    continue;
                }
                let id = call.id.clone();
                match self.execute(call, ops).await {
                    Ok(block) => results.push(block),
                    Err(TurnError::Interrupted) => {
                        interrupted = true;
                        results.push(tool_result(id, "interrupted".into(), true));
                    }
                    Err(e) => return Err(e),
                }
            }
            self.push(Message { role: Role::User, content: results });
            if interrupted {
                return Err(TurnError::Interrupted);
            }
        }
    }

    async fn execute(
        &mut self,
        call: ToolCall,
        ops: &mut UnboundedReceiver<Op>,
    ) -> Result<ContentBlock, TurnError> {
        let Some(tool) = self.agent.tools.get(&call.name) else {
            let msg = format!("unknown tool `{}`", call.name);
            return Ok(self.finish(call.id, msg, true));
        };

        let mut decision = self.agent.policy.decide(tool.as_ref(), &call.input, self.agent.mode, &self.agent.ctx.cwd);
        // "Always allow" from earlier holds, except in plan mode.
        if self.approved_tools.contains(&call.name) && self.agent.mode != Mode::Plan {
            decision.verdict = Verdict::Allow;
        }
        match decision.verdict {
            Verdict::Allow => {}
            Verdict::Deny => {
                let why = decision.reason.unwrap_or_else(|| "denied by policy".into());
                return Ok(self.finish(call.id, why, true));
            }
            Verdict::Ask => {
                self.emit(EventKind::ApprovalRequest {
                    call_id: call.id.clone(),
                    tool: call.name.clone(),
                    input: call.input.clone(),
                    reason: decision.reason,
                });
                match self.await_approval(&call.id, ops).await? {
                    ApprovalDecision::Approve => {}
                    ApprovalDecision::ApproveForSession => {
                        self.approved_tools.insert(call.name.clone());
                    }
                    ApprovalDecision::Deny => {
                        return Ok(self.finish(call.id, "denied by user".into(), true));
                    }
                }
            }
        }

        self.emit(EventKind::ToolCallBegin {
            call_id: call.id.clone(),
            tool: call.name.clone(),
            input: call.input.clone(),
        });
        let ctx = self.agent.ctx.clone();
        let out = {
            let fut = tool.run(call.input, &ctx);
            tokio::pin!(fut);
            loop {
                tokio::select! {
                    out = &mut fut => break out,
                    op = ops.recv() => self.midturn(op)?,
                }
            }
        };
        Ok(self.finish(call.id, out.content, out.is_error))
    }

    async fn await_approval(
        &mut self,
        call_id: &str,
        ops: &mut UnboundedReceiver<Op>,
    ) -> Result<ApprovalDecision, TurnError> {
        loop {
            match ops.recv().await {
                Some(Op::Approval { call_id: id, decision }) if id == call_id => return Ok(decision),
                op => self.midturn(op)?,
            }
        }
    }

    fn finish(&self, call_id: String, output: String, is_error: bool) -> ContentBlock {
        self.emit(EventKind::ToolCallEnd {
            call_id: call_id.clone(),
            output: output.clone(),
            is_error,
        });
        tool_result(call_id, output, is_error)
    }
}

/// Handle an op that arrives while a turn is running.
fn on_midturn(op: Option<Op>, queued: &mut VecDeque<Op>) -> Result<(), TurnError> {
    match op {
        None | Some(Op::Interrupt) => Err(TurnError::Interrupted),
        Some(op @ (Op::UserInput { .. } | Op::SetModel { .. } | Op::SetMode { .. })) => {
            queued.push_back(op);
            Ok(())
        }
        // Approval for a call we are not waiting on.
        Some(Op::Approval { .. }) => Ok(()),
    }
}

fn tool_result(tool_use_id: String, content: String, is_error: bool) -> ContentBlock {
    ContentBlock::ToolResult { tool_use_id, content, is_error }
}
