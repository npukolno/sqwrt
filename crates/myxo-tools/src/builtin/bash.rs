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
}

impl Tool for Bash {
    fn name(&self) -> &str {
        "bash"
    }

    fn description(&self) -> &str {
        "Run a shell command with bash in the working directory. Returns combined stdout/stderr and the exit code."
    }

    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "command": { "type": "string" },
                "timeout_secs": { "type": "integer", "minimum": 1, "maximum": MAX_TIMEOUT_SECS }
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

            let child = Command::new("bash")
                .arg("-c")
                .arg(&input.command)
                .current_dir(&ctx.cwd)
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
            let text = truncate(text, MAX_BYTES);

            match out.status.code() {
                Some(0) => ToolOutput::ok(text),
                Some(code) => ToolOutput::err(format!("{text}\n[exit code {code}]")),
                None => ToolOutput::err(format!("{text}\n[killed by signal]")),
            }
        })
    }
}
