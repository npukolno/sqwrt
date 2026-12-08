use std::path::Path;

use serde_json::Value;
use sqwrt_protocol::Mode;
use sqwrt_tools::{Footprint, Risk, Tool};

use crate::risk;
use crate::rules::{self, Call, List, Rule, Rules, SharedRules};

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

/// Decides whether a tool call may run: the user's rules first (deny,
/// then ask, then allow), then what the mode does with the tool's risk.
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
    /// The rules saved in the user's settings, shared with every session
    /// of the process: a change to them applies to the next call.
    pub rules: SharedRules,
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
            rules: SharedRules::default(),
        }
    }
}

impl Policy {
    pub fn with_rules(rules: SharedRules) -> Self {
        Self { rules, ..Self::default() }
    }

    /// The verdict for one call in `mode`, and why when it is not a plain
    /// yes. `seen` is what the session's calls did so far; `session` the
    /// rules the user allowed for this session only.
    ///
    /// A deny rule holds in every mode, bypass too; an ask rule in every
    /// mode but bypass; an allow rule in default and auto, while plan mode
    /// runs nothing that changes anything whatever the rules say.
    pub fn decide(&self, tool: &dyn Tool, input: &Value, mode: Mode, cwd: &Path, seen: &Footprint, session: &Rules) -> Decision {
        let allow = Decision { verdict: Verdict::Allow, reason: None };
        let call = Call::new(tool.name(), input, cwd);
        let saved = self.rules.read().unwrap_or_else(|e| e.into_inner());
        let of = |list: List| saved.list(list).iter().chain(session.list(list)).collect::<Vec<_>>();
        if let Some(rule) = rules::first(&of(List::Deny), &call) {
            return Decision { verdict: Verdict::Deny, reason: Some(format!("denied by the rule {rule} in the user's settings")) };
        }
        let asked = || rules::first(&of(List::Ask), &call).map(|rule| format!("matches the ask rule {rule}"));
        match mode {
            Mode::Bypass => return allow,
            // Looking things up on the web, or at the screen, is part of
            // investigating: neither changes anything.
            Mode::Plan if matches!(tool.risk(), Risk::ReadOnly | Risk::Network | Risk::Screen) => {
                return asked().map_or(allow, |why| Decision { verdict: Verdict::Ask, reason: Some(why) });
            }
            Mode::Plan => {
                return Decision {
                    verdict: Verdict::Deny,
                    reason: Some("plan mode is on: only read-only tools run. Finish investigating and present a plan".into()),
                };
            }
            Mode::Default | Mode::Auto => {}
        }
        if let Some(why) = asked() {
            return Decision { verdict: Verdict::Ask, reason: Some(why) };
        }
        if rules::allows(&of(List::Allow), &call) {
            return allow;
        }
        match mode {
            Mode::Auto => match risk::assess(tool.risk(), input, cwd, seen) {
                Some(reason) => Decision { verdict: Verdict::Ask, reason: Some(reason) },
                None => allow,
            },
            _ => Decision { verdict: self.check(tool), reason: None },
        }
    }

    /// The rules "always" would add for a call it asks about: see
    /// [`rules::suggest`]. Rules that allow already are left out.
    pub fn suggest(&self, tool: &dyn Tool, input: &Value, cwd: &Path, session: &Rules) -> Vec<String> {
        let saved = self.rules.read().unwrap_or_else(|e| e.into_inner());
        let allowed: Vec<&Rule> = saved.allow.iter().chain(&session.allow).collect();
        rules::suggest(&Call::new(tool.name(), input, cwd), &allowed)
    }

    /// What the tool's risk gets in default mode.
    pub fn check(&self, tool: &dyn Tool) -> Verdict {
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

    struct Shell;

    impl Tool for Shell {
        fn name(&self) -> &str {
            "bash"
        }
        fn description(&self) -> &str {
            ""
        }
        fn input_schema(&self) -> Value {
            Value::Null
        }
        fn risk(&self) -> Risk {
            Risk::Exec
        }
        fn run<'a>(&'a self, _: Value, _: &'a ToolContext) -> BoxFuture<'a, ToolOutput> {
            Box::pin(async { ToolOutput::ok("") })
        }
    }

    #[test]
    fn deny_beats_ask_beats_allow_beats_the_mode() {
        use Verdict::{Allow, Ask, Deny};
        let list = |rules: &[&str]| rules.iter().map(|r| r.to_string()).collect::<Vec<_>>();
        let saved = Rules::parse(&list(&["bash(cargo *)", "bash(git *)"]), &list(&["bash(git push *)", "web_fetch(domain:example.com)"]), &list(&["bash(rm *)"]));
        let policy = Policy::with_rules(std::sync::Arc::new(std::sync::RwLock::new(saved.unwrap())));
        let session = Rules::parse(&list(&["bash(ls *)"]), &[], &[]).unwrap();
        let decide = |tool: &dyn Tool, input: Value, mode| {
            policy.decide(tool, &input, mode, Path::new("/work/app"), &Footprint::default(), &session)
        };
        for (cmd, verdicts) in [
            ("cargo test", [Allow, Allow, Deny, Allow]),
            ("ls -la", [Allow, Allow, Deny, Allow]),
            ("git push origin main", [Ask, Ask, Deny, Allow]),
            ("git status", [Allow, Allow, Deny, Allow]),
            ("rm -rf target", [Deny, Deny, Deny, Deny]),
            ("make", [Ask, Allow, Deny, Allow]),
        ] {
            let got = [Mode::Default, Mode::Auto, Mode::Plan, Mode::Bypass].map(|m| decide(&Shell, serde_json::json!({ "command": cmd }), m).verdict);
            assert_eq!(got, verdicts, "{cmd}");
        }
        let push = decide(&Shell, serde_json::json!({ "command": "git push" }), Mode::Auto);
        assert_eq!(push.reason.as_deref(), Some("matches the ask rule bash(git push *)"));
        let rm = decide(&Shell, serde_json::json!({ "command": "rm x" }), Mode::Bypass);
        assert_eq!(rm.reason.as_deref(), Some("denied by the rule bash(rm *) in the user's settings"));
        // An ask rule holds in plan mode for what plan mode runs.
        let fetch = |url: &str| decide(&Fetch, serde_json::json!({ "url": url }), Mode::Plan).verdict;
        assert_eq!((fetch("https://example.com/x"), fetch("https://docs.rs")), (Ask, Allow));

        // A rule saved while sessions run applies to their next call.
        policy.rules.write().unwrap().add(List::Allow, Rule::parse("bash(make *)").unwrap());
        assert_eq!(decide(&Shell, serde_json::json!({ "command": "make" }), Mode::Default).verdict, Allow);
        let suggested = policy.suggest(&Shell, &serde_json::json!({ "command": "make && npm test -w" }), Path::new("/work/app"), &session);
        if sqwrt_tools::platform::Shell::get().is_posix() {
            assert_eq!(suggested, ["bash(npm test *)"]);
        }
    }

    #[test]
    fn the_pointer_and_keyboard_ask_in_every_mode_but_bypass() {
        let (policy, input) = (Policy::default(), serde_json::json!({ "action": "click", "x": 1, "y": 1 }));
        let decide = |mode| policy.decide(&Hands, &input, mode, Path::new("/work"), &Footprint::default(), &Rules::default());
        assert_eq!(decide(Mode::Default).verdict, Verdict::Ask);
        let auto = decide(Mode::Auto);
        assert_eq!((auto.verdict, auto.reason.as_deref()), (Verdict::Ask, Some("uses your pointer and keyboard")));
        assert_eq!(decide(Mode::Plan).verdict, Verdict::Deny, "acting is not investigating");
        assert_eq!(decide(Mode::Bypass).verdict, Verdict::Allow);
    }

    #[test]
    fn the_web_asks_by_default_and_runs_in_auto_and_plan() {
        let (policy, input) = (Policy::default(), serde_json::json!({ "url": "https://example.com" }));
        let verdict = |mode| policy.decide(&Fetch, &input, mode, Path::new("/work"), &Footprint::default(), &Rules::default()).verdict;
        assert_eq!(verdict(Mode::Default), Verdict::Ask);
        assert_eq!(verdict(Mode::Auto), Verdict::Allow);
        assert_eq!(verdict(Mode::Plan), Verdict::Allow);
        assert_eq!(verdict(Mode::Bypass), Verdict::Allow);
    }
}
