use std::collections::HashMap;
use std::path::Path;

use serde_json::Value;
use sqwrt_protocol::Mode;
use sqwrt_tools::{Risk, Tool};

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
    pub write: Verdict,
    pub exec: Verdict,
    overrides: HashMap<String, Verdict>,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            read_only: Verdict::Allow,
            write: Verdict::Ask,
            exec: Verdict::Ask,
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
    pub fn decide(&self, tool: &dyn Tool, input: &Value, mode: Mode, cwd: &Path) -> Decision {
        let allow = Decision { verdict: Verdict::Allow, reason: None };
        let overridden = self.overrides.get(tool.name()).copied();
        match mode {
            Mode::Bypass => allow,
            Mode::Plan if tool.risk() == Risk::ReadOnly && overridden != Some(Verdict::Deny) => allow,
            Mode::Plan => Decision {
                verdict: Verdict::Deny,
                reason: Some("plan mode is on: only read-only tools run. Finish investigating and present a plan".into()),
            },
            Mode::Default => Decision { verdict: self.check(tool), reason: None },
            Mode::Auto => match overridden {
                Some(verdict) => Decision { verdict, reason: None },
                None => match risk::assess(tool.risk(), input, cwd) {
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
            Risk::Write => self.write,
            Risk::Exec => self.exec,
        }
    }
}
