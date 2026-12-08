use std::process::Stdio;
use std::time::Duration;

use futures::future::BoxFuture;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;

use crate::platform::Shell;
use crate::shells::Group;
use crate::{Risk, Tool, ToolContext, ToolOutput, truncate_counting};

const DEFAULT_TIMEOUT_SECS: u64 = 120;
const MAX_TIMEOUT_SECS: u64 = 600;
const MAX_BYTES: usize = 30_000;
/// How long output may trail the exit before what still holds it is taken
/// for a child left running: long enough for a `>(tee log)` to finish.
const EXIT_GRACE: Duration = Duration::from_secs(1);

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
        static TEXT: std::sync::OnceLock<String> = std::sync::OnceLock::new();
        TEXT.get_or_init(|| {
            let shell = match Shell::get() {
                Shell::Posix(_) if cfg!(windows) => {
                    "with Git Bash on Windows (paths like /c/Users/...; cmd and powershell can be called from it)"
                }
                Shell::Posix(_) => "with bash",
                Shell::PowerShell(_) => {
                    "with PowerShell on Windows (there is no bash here): write PowerShell, e.g. Get-ChildItem, Select-String, $env:NAME"
                }
            };
            format!(
                "Run a shell command {shell} in the working directory. Returns combined stdout/stderr and the exit code. \
                 With background: true it returns at once with a shell id instead: for servers, watchers and long builds; \
                 read what it prints with bash_output and stop it with kill_shell. Background commands end with the session."
            )
        })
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
                _ => Shell::get().command(&input.command),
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
            let (end, out, err) = match foreground(cmd, Duration::from_secs(secs)).await {
                Ok(done) => done,
                Err(e) => return ToolOutput::err(format!("failed to spawn bash: {e}")),
            };

            let mut text = String::from_utf8_lossy(&out.kept).into_owned();
            let stderr = String::from_utf8_lossy(&err.kept);
            if !stderr.is_empty() {
                if !text.is_empty() && !text.ends_with('\n') {
                    text.push('\n');
                }
                text.push_str(&stderr);
            }
            let mut text = truncate_counting(text, MAX_BYTES, out.unseen() + err.unseen());
            let status = match end {
                End::TimedOut => {
                    return ToolOutput::err(format!(
                        "{text}\n[timed out after {secs}s; the command and what it started were stopped]"
                    ));
                }
                End::Exited(status) => status,
                End::LeftBehind(status) => {
                    text.push_str(
                        "\n[the command left processes running that still held its output; they were stopped. \
                         Use background: true for a command that should keep running.]",
                    );
                    status
                }
            };
            // Error messages are localized, so any failure gets the note.
            if let (Some(sandbox), true, false) = (&ctx.sandbox, input.sandbox, status.success()) {
                text.push_str(&format!(
                    "\n[sandbox: {}. If it failed because of that and really needs more, run it again with \"sandbox\": false; the user will be asked.]",
                    sandbox.describe()
                ));
            }

            match status.code() {
                Some(0) => ToolOutput::ok(text),
                Some(code) => ToolOutput::err(format!("{text}\n[exit code {code}]")),
                None => ToolOutput::err(format!("{text}\n[killed by signal]")),
            }
        })
    }
}

/// How a command run in the foreground ended.
enum End {
    Exited(std::process::ExitStatus),
    /// It exited, but something it started still held its output and was stopped.
    LeftBehind(std::process::ExitStatus),
    TimedOut,
}

/// The first `MAX_BYTES` of a stream, and how long the stream was.
#[derive(Default)]
struct Head {
    kept: Vec<u8>,
    total: usize,
}

impl Head {
    fn take(&mut self, bytes: &[u8]) {
        self.total += bytes.len();
        let room = MAX_BYTES.saturating_sub(self.kept.len());
        self.kept.extend_from_slice(&bytes[..bytes.len().min(room)]);
    }

    fn unseen(&self) -> usize {
        self.total - self.kept.len()
    }
}

async fn read(pipe: &mut Option<impl AsyncRead + Unpin>, buf: &mut [u8]) -> std::io::Result<usize> {
    match pipe {
        Some(p) => p.read(buf).await,
        None => Ok(0),
    }
}

/// Run `cmd` in a process group of its own until it exits or `limit` passes,
/// keeping the head of what it prints. The exit is not held back by a child
/// that keeps the pipes open: after a moment such a child is stopped.
async fn foreground(mut cmd: Command, limit: Duration) -> std::io::Result<(End, Head, Head)> {
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    // The group dies when this returns early: on a timeout, and when the
    // call itself is dropped because the user interrupted.
    let (mut child, mut group) = Group::spawn(&mut cmd)?;
    let (mut o, mut e) = (child.stdout.take(), child.stderr.take());
    let (mut out, mut err) = (Head::default(), Head::default());
    let (mut bo, mut be) = ([0u8; 8192], [0u8; 8192]);
    let mut status = None;
    let deadline = tokio::time::sleep(limit);
    let grace = tokio::time::sleep(Duration::ZERO);
    tokio::pin!(deadline, grace);
    let end = loop {
        if let (Some(status), None, None) = (status, &o, &e) {
            // Nothing holds the pipes any more. What is left of the group
            // detached itself on purpose.
            group.release();
            break End::Exited(status);
        }
        tokio::select! {
            n = read(&mut o, &mut bo), if o.is_some() => match n {
                Ok(n) if n > 0 => out.take(&bo[..n]),
                _ => o = None,
            },
            n = read(&mut e, &mut be), if e.is_some() => match n {
                Ok(n) if n > 0 => err.take(&be[..n]),
                _ => e = None,
            },
            exit = child.wait(), if status.is_none() => {
                status = Some(exit?);
                grace.as_mut().reset(tokio::time::Instant::now() + EXIT_GRACE);
            }
            () = &mut grace, if status.is_some() => break End::LeftBehind(status.unwrap()),
            () = &mut deadline, if status.is_none() => break End::TimedOut,
        }
    };
    drop(group);
    Ok((end, out, err))
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use std::path::Path;
    use std::time::Instant;

    use super::*;

    fn alive(pid: &str) -> bool {
        // A zombie is dead, it only waits to be reaped.
        std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|s| !s.contains(") Z "))
    }

    /// The pid a command wrote to `file`, once it is there.
    async fn pid_in(file: &Path) -> String {
        for _ in 0..250 {
            if let Ok(pid) = std::fs::read_to_string(file)
                && pid.ends_with('\n')
            {
                return pid.trim().to_owned();
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("no pid in {}", file.display())
    }

    async fn gone(pid: &str) -> bool {
        tokio::time::sleep(Duration::from_millis(150)).await;
        !alive(pid)
    }

    #[tokio::test]
    async fn output_and_exit_code_come_back() {
        let ctx = ToolContext::new(std::env::temp_dir());
        let out = Bash.run(json!({ "command": "echo out; echo err >&2; exit 3" }), &ctx).await;
        assert_eq!(out, ToolOutput::err("out\nerr\n\n[exit code 3]"));
        assert_eq!(Bash.run(json!({ "command": "printf hi" }), &ctx).await, ToolOutput::ok("hi"));
    }

    #[tokio::test]
    async fn a_timeout_stops_what_the_command_started_and_keeps_its_output() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ToolContext::new(dir.path());
        let input = json!({ "command": "echo before; sleep 30 & echo $! > pid; wait", "timeout_secs": 1 });
        let out = Bash.run(input, &ctx).await;
        assert!(out.is_error && out.content.starts_with("before\n"), "{}", out.content);
        assert!(out.content.contains("[timed out after 1s"), "{}", out.content);
        assert!(gone(&pid_in(&dir.path().join("pid")).await).await, "the command's own child is killed too");
    }

    #[tokio::test]
    async fn an_interrupted_command_takes_its_children_along() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ToolContext::new(dir.path());
        let file = dir.path().join("pid");
        let pid = {
            let run = Bash.run(json!({ "command": "sleep 30 & echo $! > pid; wait" }), &ctx);
            tokio::select! {
                out = run => panic!("it should still be running: {}", out.content),
                pid = pid_in(&file) => pid,
            }
        };
        assert!(gone(&pid).await, "dropping the call kills the whole group");
    }

    #[tokio::test]
    async fn a_child_left_behind_does_not_hold_the_call() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ToolContext::new(dir.path());
        let started = Instant::now();
        let out = Bash.run(json!({ "command": "sleep 30 & echo $! > pid; echo started" }), &ctx).await;
        assert!(started.elapsed() < Duration::from_secs(5), "waited {:?}", started.elapsed());
        assert!(!out.is_error && out.content.starts_with("started\n"), "{}", out.content);
        assert!(out.content.contains("background: true"), "the model is told what happened: {}", out.content);
        assert!(gone(&pid_in(&dir.path().join("pid")).await).await, "what still held the output is stopped");
    }

    #[tokio::test]
    async fn a_child_detached_from_the_output_lives_on() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ToolContext::new(dir.path());
        let out = Bash.run(json!({ "command": "sleep 30 >/dev/null 2>&1 & echo $! > pid; echo started" }), &ctx).await;
        assert_eq!(out, ToolOutput::ok("started\n"));
        let pid = pid_in(&dir.path().join("pid")).await;
        assert!(!gone(&pid).await, "redirecting its output is how a command leaves something running");
        // SAFETY: kill(2) takes plain integers and touches no memory of ours.
        unsafe {
            libc::kill(pid.parse().unwrap(), libc::SIGKILL);
        }
    }

    #[tokio::test]
    async fn output_that_trails_the_exit_is_waited_for() {
        let ctx = ToolContext::new(std::env::temp_dir());
        let out = Bash.run(json!({ "command": "echo late > >(sleep 0.4; cat)" }), &ctx).await;
        assert_eq!(out, ToolOutput::ok("late\n"));
    }

    #[tokio::test]
    async fn output_is_capped_while_it_streams() {
        let ctx = ToolContext::new(std::env::temp_dir());
        let out = Bash.run(json!({ "command": "head -c 200000 /dev/zero | tr '\\0' x; echo done >&2" }), &ctx).await;
        let (kept, note) = out.content.split_once('\n').unwrap();
        assert_eq!((kept.len(), kept.chars().all(|c| c == 'x')), (MAX_BYTES, true));
        assert_eq!(note, "… [truncated 170006 bytes]");
    }
}
