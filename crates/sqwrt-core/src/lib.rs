//! The sqwrt core: agent loop, sessions and approval policy.
//!
//! A session is a task that owns a conversation and talks to the outside world
//! only through [`Op`](sqwrt_protocol::Op)s in and [`Event`](sqwrt_protocol::Event)s
//! out. Subagents are just more sessions with a parent and a narrower policy.

mod compact;
mod hooks;
mod policy;
mod risk;
pub mod rules;
mod session;
mod subagent;
mod title;

pub use hooks::{HookEvent, HookOutcome, Hooks, Permission};
pub use policy::{Decision, Policy, Verdict};
pub use risk::{secret_spans, secret_text};
pub use rules::{List, Matches, Rule, Rules, SharedRules};
pub use session::{Agent, Checkpoints, Journal, ModelResolver, NESTED, Restored, SessionHandle};
pub use subagent::{AgentDef, AgentFactory, Models, TaskTool};
