use std::collections::HashMap;

use sqwrt_tools::{Risk, Tool};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Allow,
    Ask,
    Deny,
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
