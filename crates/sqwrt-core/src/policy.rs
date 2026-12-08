use std::collections::HashMap;
use std::path::Path;

use serde_json::Value;
use sqwrt_protocol::Mode;
use sqwrt_tools::{Footprint, Risk, Tool};

use crate::risk;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Allow,
    Ask,
    Deny,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decision {
    pub verdict: Verdict,
    pub reason: Option<String>,
}

/// Decides whether a tool call may run. Per-tool overrides beat per-risk defaults.
#[derive(Debug, Clone)]
pub struct Policy {
    pub read_only: Verdict,
    pub network: Verdict,
    pub write: Verdict,
    pub exec: Verdict,
    /// Looking at the screen.
    pub screen: Verdict,
    /// Using the pointer and the keyboard.
    pub input: Verdict,
    overrides: HashMap<String, Verdict>,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            read_only: Verdict::Allow,
            network: Verdict::Ask,
            write: Verdict::Ask,
            exec: Verdict::Ask,
            screen: Verdict::Ask,
            input: Verdict::Ask,
            overrides: HashMap::new(),
        }
    }
}

impl Policy {
    pub fn with_override(mut self, tool: impl Into<String>, verdict: Verdict) -> Self {
        self.overrides.insert(tool.into(), verdict);
        self
    }

    /// The verdict for one call in `mode`, and why when it is not a plain yes.
    /// `seen` is what the session's calls did so far.
    pub fn decide(&self, tool: &dyn Tool, input: &Value, mode: Mode, cwd: &Path, seen: &Footprint) -> Decision {
        let allow = Decision { verdict: Verdict::Allow, reason: None };
        let overridden = self.overrides.get(tool.name()).copied();
        match mode {
            Mode::Bypass => allow,
            // Looking things up on the web, or at the screen, is part of
            // investigating: neither changes anything.
            Mode::Plan
                if matches!(tool.risk(), Risk::ReadOnly | Risk::Network | Risk::Screen) && overridden != Some(Verdict::Deny) =>
            {
                allow
            }
            Mode::Plan => Decision {
                verdict: Verdict::Deny,
                reason: Some("plan mode is on: only read-only tools run. Finish investigating and present a plan".into()),
            },
            Mode::Default => Decision { verdict: self.check(tool), reason: None },
            Mode::Auto => match overridden {
                Some(verdict) => Decision { verdict, reason: None },
                None => match risk::assess(tool.risk(), input, cwd, seen) {
                    Some(reason) => Decision { verdict: Verdict::Ask, reason: Some(reason) },
                    None => allow,
                },
            },
        }
    }

    pub fn check(&self, tool: &dyn Tool) -> Verdict {
        if let Some(v) = self.overrides.get(tool.name()) {
            return *v;
        }
        match tool.risk() {
            Risk::ReadOnly => self.read_only,
            Risk::Network => self.network,
            Risk::Screen => self.screen,
            Risk::Input => self.input,
            Risk::Write => self.write,
            Risk::Exec => self.exec,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::future::BoxFuture;
    use sqwrt_tools::{ToolContext, ToolOutput};

    struct Fetch;

    impl Tool for Fetch {
        fn name(&self) -> &str {
            "web_fetch"
        }
        fn description(&self) -> &str {
            ""
        }
        fn input_schema(&self) -> Value {
            Value::Null
        }
        fn risk(&self) -> Risk {
            Risk::Network
        }
        fn run<'a>(&'a self, _: Value, _: &'a ToolContext) -> BoxFuture<'a, ToolOutput> {
            Box::pin(async { ToolOutput::ok("") })
        }
    }

    struct Hands;

    impl Tool for Hands {
        fn name(&self) -> &str {
            "desktop"
        }
        fn description(&self) -> &str {
            ""
        }
        fn input_schema(&self) -> Value {
            Value::Null
        }
        fn risk(&self) -> Risk {
            Risk::Input
        }
        fn run<'a>(&'a self, _: Value, _: &'a ToolContext) -> BoxFuture<'a, ToolOutput> {
            Box::pin(async { ToolOutput::ok("") })
        }
    }

    #[test]
    fn the_pointer_and_keyboard_ask_in_every_mode_but_bypass() {
        let (policy, input) = (Policy::default(), serde_json::json!({ "action": "click", "x": 1, "y": 1 }));
        let decide = |mode| policy.decide(&Hands, &input, mode, Path::new("/work"), &Footprint::default());
        assert_eq!(decide(Mode::Default).verdict, Verdict::Ask);
        let auto = decide(Mode::Auto);
        assert_eq!((auto.verdict, auto.reason.as_deref()), (Verdict::Ask, Some("uses your pointer and keyboard")));
        assert_eq!(decide(Mode::Plan).verdict, Verdict::Deny, "acting is not investigating");
        assert_eq!(decide(Mode::Bypass).verdict, Verdict::Allow);
    }

    #[test]
    fn the_web_asks_by_default_and_runs_in_auto_and_plan() {
        let (policy, input) = (Policy::default(), serde_json::json!({ "url": "https://example.com" }));
        let verdict = |mode| policy.decide(&Fetch, &input, mode, Path::new("/work"), &Footprint::default()).verdict;
        assert_eq!(verdict(Mode::Default), Verdict::Ask);
        assert_eq!(verdict(Mode::Auto), Verdict::Allow);
        assert_eq!(verdict(Mode::Plan), Verdict::Allow);
        assert_eq!(verdict(Mode::Bypass), Verdict::Allow);
    }
}
