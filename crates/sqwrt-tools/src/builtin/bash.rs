use std::process::Stdio;
use std::time::Duration;

use futures::future::BoxFuture;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::process::Command;

use crate::{Risk, Tool, ToolContext, ToolOutput, truncate};

const DEFAULT_TIMEOUT_SECS: u64 = 120;
const MAX_TIMEOUT_SECS: u64 = 600;
const MAX_BYTES: usize = 30_000;

pub struct Bash;

#[derive(Deserialize)]
struct Input {
    command: String,
    timeout_secs: Option<u64>,
    /// false asks to run outside the sandbox.
    #[serde(default = "yes")]
    sandbox: bool,
    /// Start it and return at once with a shell id.
    #[serde(default)]
    background: bool,
}

fn yes() -> bool {
    true
}

impl Tool for Bash {
    fn name(&self) -> &str {
        "bash"
    }

    fn description(&self) -> &str {
        "Run a shell command with bash in the working directory. Returns combined stdout/stderr and the exit code. \
         With background: true it returns at once with a shell id instead: for servers, watchers and long builds; \
         read what it prints with bash_output and stop it with kill_shell. Background commands end with the session."
    }

    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "command": { "type": "string" },
                "timeout_secs": { "type": "integer", "minimum": 1, "maximum": MAX_TIMEOUT_SECS },
                "sandbox": {
                    "type": "boolean",
                    "description": "Commands run in a sandbox when one is on. Set false only to retry a command that failed because of it (a write outside the allowed folders, a blocked connection); the user is asked first."
                },
                "background": {
                    "type": "boolean",
                    "description": "Start the command and return its shell id without waiting; timeout_secs does not apply."
                }
            },
            "required": ["command"]
        })
    }

    fn risk(&self) -> Risk {
        Risk::Exec
    }

    fn run<'a>(&'a self, input: Value, ctx: &'a ToolContext) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            let input: Input = match serde_json::from_value(input) {
                Ok(i) => i,
                Err(e) => return ToolOutput::err(format!("invalid input: {e}")),
            };
            let secs = input.timeout_secs.unwrap_or(DEFAULT_TIMEOUT_SECS).min(MAX_TIMEOUT_SECS);

            let mut cmd = match (&ctx.sandbox, input.sandbox) {
                (Some(sandbox), true) => sandbox.command(&["bash", "-c", &input.command]),
                _ => {
                    let mut c = Command::new("bash");
                    c.arg("-c").arg(&input.command);
                    c
                }
            };
            cmd.current_dir(&ctx.cwd);
            if input.background {
                return match ctx.shells.start(cmd, &input.command) {
                    Ok(id) => ToolOutput::ok(format!(
                        "started in the background as {id}. Read its output with bash_output, stop it with kill_shell."
                    )),
                    Err(e) => ToolOutput::err(format!("failed to spawn bash: {e}")),
                };
            }
            let child = cmd
                .stdin(Stdio::null())
                .kill_on_drop(true)
                .output();

            let out = match tokio::time::timeout(Duration::from_secs(secs), child).await {
                Err(_) => return ToolOutput::err(format!("timed out after {secs}s")),
                Ok(Err(e)) => return ToolOutput::err(format!("failed to spawn bash: {e}")),
                Ok(Ok(out)) => out,
            };

            let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
            let stderr = String::from_utf8_lossy(&out.stderr);
            if !stderr.is_empty() {
                if !text.is_empty() && !text.ends_with('\n') {
                    text.push('\n');
                }
                text.push_str(&stderr);
            }
            let mut text = truncate(text, MAX_BYTES);
            // Error messages are localized, so any failure gets the note.
            if let (Some(sandbox), true, false) = (&ctx.sandbox, input.sandbox, out.status.success()) {
                text.push_str(&format!(
                    "\n[sandbox: {}. If it failed because of that and really needs more, run it again with \"sandbox\": false; the user will be asked.]",
                    sandbox.describe()
                ));
            }

            match out.status.code() {
                Some(0) => ToolOutput::ok(text),
                Some(code) => ToolOutput::err(format!("{text}\n[exit code {code}]")),
                None => ToolOutput::err(format!("{text}\n[killed by signal]")),
            }
        })
    }
}
