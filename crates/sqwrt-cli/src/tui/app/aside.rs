//! `!command`: a command the user runs themselves, whose output the model
//! reads with the next prompt.

use super::*;

/// How long a `!command` may run, and how much of what it prints is kept.
const ASIDE_LIMIT: Duration = Duration::from_secs(120);
const ASIDE_MAX: usize = 20_000;

impl App {
    /// `!command`: run it as the user, show what it printed, and keep
    /// that for the model to read with the next prompt.
    pub(super) fn run_aside(&mut self, command: &str) {
        self.ran += 1;
        let call_id = format!("aside_{}", self.ran);
        self.push(EntryKind::Tool {
            call_id: call_id.clone(),
            tool: "!".into(),
            input: serde_json::json!({ "command": command }),
            state: ToolState::Running,
            output: String::new(),
            open: true,
            images: Vec::new(),
            owner: None,
        });
        self.scroll = 0;
        let (bg, cwd, command) = (self.bg_tx.clone(), self.cwd.clone(), command.to_owned());
        tokio::spawn(async move {
            let mut child = tokio::process::Command::new("sh");
            child.arg("-c").arg(&command).current_dir(cwd).stdin(std::process::Stdio::null()).kill_on_drop(true);
            let (output, ok) = match tokio::time::timeout(ASIDE_LIMIT, child.output()).await {
                Ok(Ok(out)) => {
                    let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
                    text.push_str(&String::from_utf8_lossy(&out.stderr));
                    (text, out.status.success())
                }
                Ok(Err(e)) => (format!("could not run it: {e}"), false),
                Err(_) => (format!("stopped: it ran for more than {}s", ASIDE_LIMIT.as_secs()), false),
            };
            let _ = bg.send(Bg::Ran { call_id, output, ok });
        });
    }

    /// A `!command` ended.
    pub(super) fn ran(&mut self, call_id: String, output: String, ok: bool) {
        let output = match output.char_indices().nth(ASIDE_MAX) {
            Some((cut, _)) => format!("{}\n… cut at {ASIDE_MAX} characters", &output[..cut]),
            None => output,
        };
        let Some(Entry { kind: EntryKind::Tool { input, state, output: shown, .. }, rev }) = self.tool_entry(&call_id) else { return };
        *state = ToolState::Done { ok };
        *shown = output.trim_end().to_owned();
        *rev += 1;
        let command = input.get("command").and_then(Value::as_str).unwrap_or_default();
        let said = if ok { "" } else { " (it failed)" };
        let aside = format!("I ran `{command}` myself{said}; it printed:\n```\n{}\n```", output.trim_end());
        self.asides.push(aside);
    }
}
