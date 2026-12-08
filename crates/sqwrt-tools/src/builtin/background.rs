//! Reading and stopping commands that `bash` started with `background: true`.

use std::time::Duration;

use futures::future::BoxFuture;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::shells::Exit;
use crate::{Risk, Tool, ToolContext, ToolOutput};

const MAX_WAIT_SECS: u64 = 60;

#[derive(Deserialize)]
struct Input {
    id: String,
    wait_secs: Option<u64>,
}

fn parse(input: Value) -> Result<Input, ToolOutput> {
    serde_json::from_value(input).map_err(|e| ToolOutput::err(format!("invalid input: {e}")))
}

fn unknown(id: &str, ctx: &ToolContext) -> ToolOutput {
    let ids = ctx.shells.ids();
    let known = if ids.is_empty() { "none were started".to_owned() } else { format!("there are {}", ids.join(", ")) };
    ToolOutput::err(format!("no background shell `{id}`: {known}"))
}

pub struct BashOutput;

impl Tool for BashOutput {
    fn name(&self) -> &str {
        "bash_output"
    }

    fn description(&self) -> &str {
        "Read what a background shell printed since the last read, and whether it has exited with what code. \
         wait_secs waits up to that long for it to exit first."
    }

    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "id": { "type": "string", "description": "The shell id bash returned, e.g. shell_1" },
                "wait_secs": { "type": "integer", "minimum": 1, "maximum": MAX_WAIT_SECS }
            },
            "required": ["id"]
        })
    }

    fn risk(&self) -> Risk {
        Risk::ReadOnly
    }

    fn run<'a>(&'a self, input: Value, ctx: &'a ToolContext) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            let input = match parse(input) {
                Ok(i) => i,
                Err(e) => return e,
            };
            if let Some(secs) = input.wait_secs {
                ctx.shells.wait(&input.id, Duration::from_secs(secs.min(MAX_WAIT_SECS))).await;
            }
            let Some(read) = ctx.shells.read(&input.id) else { return unknown(&input.id, ctx) };
            let mut text = String::new();
            if read.dropped > 0 {
                text.push_str(&format!("[{} earlier bytes dropped unread]\n", read.dropped));
            }
            text.push_str(&read.output);
            if !text.is_empty() && !text.ends_with('\n') {
                text.push('\n');
            }
            if read.output.is_empty() {
                text.push_str("[no new output]\n");
            }
            text.push_str(&match read.exit {
                None => "[still running]".to_owned(),
                Some(Exit::Code(code)) => format!("[exited with code {code}]"),
                Some(Exit::Signal) => "[killed by signal]".to_owned(),
            });
            ToolOutput::ok(text)
        })
    }
}

pub struct KillShell;

impl Tool for KillShell {
    fn name(&self) -> &str {
        "kill_shell"
    }

    fn description(&self) -> &str {
        "Stop a background shell and everything it started."
    }

    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": { "id": { "type": "string", "description": "The shell id bash returned" } },
            "required": ["id"]
        })
    }

    /// It can only stop commands this same session started in the
    /// background, so at worst it undoes the agent's own doing; like
    /// reading, it needs no yes.
    fn risk(&self) -> Risk {
        Risk::ReadOnly
    }

    fn run<'a>(&'a self, input: Value, ctx: &'a ToolContext) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            let input = match parse(input) {
                Ok(i) => i,
                Err(e) => return e,
            };
            match ctx.shells.kill(&input.id).await {
                Some(true) => ToolOutput::ok(format!("killed {}", input.id)),
                Some(false) => ToolOutput::ok(format!("{} had already exited", input.id)),
                None => unknown(&input.id, ctx),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::builtin::Bash;

    #[tokio::test]
    async fn start_read_and_kill_through_the_tools() {
        let ctx = ToolContext::new(std::env::temp_dir());
        let started = Bash.run(json!({ "command": "sh -c 'echo a; sleep 0.2; echo b'", "background": true }), &ctx).await;
        assert_eq!(started.content, "started in the background as shell_1. Read its output with bash_output, stop it with kill_shell.");

        let out = BashOutput.run(json!({ "id": "shell_1", "wait_secs": 5 }), &ctx).await;
        assert_eq!(out, ToolOutput::ok("a\nb\n[exited with code 0]"));
        let again = BashOutput.run(json!({ "id": "shell_1" }), &ctx).await;
        assert_eq!(again.content, "[no new output]\n[exited with code 0]");
        assert_eq!(KillShell.run(json!({ "id": "shell_1" }), &ctx).await.content, "shell_1 had already exited");

        Bash.run(json!({ "command": "sleep 30", "background": true }), &ctx).await;
        let running = BashOutput.run(json!({ "id": "shell_2" }), &ctx).await;
        assert_eq!(running.content, "[no new output]\n[still running]");
        assert_eq!(KillShell.run(json!({ "id": "shell_2" }), &ctx).await.content, "killed shell_2");
        // Windows has no signals: taskkill ends it with an exit code.
        let killed = BashOutput.run(json!({ "id": "shell_2" }), &ctx).await.content;
        assert!(killed.ends_with(if cfg!(windows) { "[exited with code 1]" } else { "[killed by signal]" }), "{killed}");

        let missing = KillShell.run(json!({ "id": "shell_7" }), &ctx).await;
        assert_eq!(missing, ToolOutput::err("no background shell `shell_7`: there are shell_1, shell_2"));
    }
}
