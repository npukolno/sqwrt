//! The myxo core: agent loop, sessions and approval policy.
//!
//! A session is a task that owns a conversation and talks to the outside world
//! only through [`Op`](myxo_protocol::Op)s in and [`Event`](myxo_protocol::Event)s
//! out. Subagents are just more sessions with a parent and a narrower policy.

mod policy;
mod session;

pub use policy::{Policy, Verdict};
pub use session::{Agent, SessionHandle};
