//! Commands started with `background: true`. A session's registry keeps
//! their output until the model reads it and kills them when it goes away,
//! so a dev server does not outlive the session that started it.

use std::collections::BTreeMap;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::{Child, ChildStderr, ChildStdout, Command};
use tokio::sync::watch;

/// Unread output kept per shell. Older bytes go first: the latest lines of
/// a server or a watcher say the most.
const MAX_UNREAD: usize = 30_000;
/// How long output may trail the exit before the exit is told anyway.
const EXIT_GRACE: Duration = Duration::from_millis(100);

#[derive(Default)]
pub struct Shells {
    next: AtomicU64,
    procs: Mutex<BTreeMap<String, Proc>>,
}

struct Proc {
    command: String,
    out: Arc<Mutex<Output>>,
    /// Its process group, killed as a whole so the command's children go too.
    pgid: Option<u32>,
    exited: watch::Receiver<bool>,
    task: tokio::task::JoinHandle<()>,
}

#[derive(Default)]
struct Output {
    unread: Vec<u8>,
    dropped: usize,
    exit: Option<Exit>,
    /// The command is reaped and nothing holds its pipes any more. Until
    /// then its process group is alive and its id still names it; after,
    /// the id may be reused by an unrelated process, so it is not signalled.
    done: bool,
}

/// How a background command ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    Code(i32),
    Signal,
}

/// What a read returns: output since the last read, and the exit once there is one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Read {
    pub command: String,
    pub output: String,
    /// Bytes that came and went unread because the buffer was full.
    pub dropped: usize,
    pub exit: Option<Exit>,
}

/// A background command, as a list of them shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listed {
    pub id: String,
    pub command: String,
    pub exit: Option<Exit>,
    /// It, or something it started, is still alive.
    pub running: bool,
}

impl Shells {
    /// Start `cmd` (program, arguments and directory already set) and return
    /// its id. `command` is how it is described later.
    pub fn start(&self, mut cmd: Command, command: &str) -> std::io::Result<String> {
        cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
        #[cfg(unix)]
        cmd.process_group(0);
        let mut child = cmd.spawn()?;
        let mut pipes = Pipes::of(&mut child);
        let pgid = child.id();
        let out = Arc::new(Mutex::new(Output::default()));
        let (tx, exited) = watch::channel(false);

        let sink = out.clone();
        let task = tokio::spawn(async move {
            let publish = |exit| {
                sink.lock().unwrap().exit = Some(exit);
                let _ = tx.send(true);
            };
            // The exit is told once the pipes close, so the last lines come
            // with it, or after a moment when a child of the command keeps
            // them open; output is read until every holder lets go.
            let (mut waiting, mut exit) = (true, None);
            let grace = tokio::time::sleep(Duration::ZERO);
            tokio::pin!(grace);
            while waiting || pipes.open() {
                tokio::select! {
                    read = pipes.next(), if pipes.open() => {
                        if let Some((_, bytes)) = read {
                            keep(&sink, bytes);
                        }
                    }
                    status = child.wait(), if waiting => {
                        waiting = false;
                        exit = Some(match status.ok().and_then(|s| s.code()) {
                            Some(code) => Exit::Code(code),
                            None => Exit::Signal,
                        });
                        grace.as_mut().reset(tokio::time::Instant::now() + EXIT_GRACE);
                    }
                    () = &mut grace, if exit.is_some() => publish(exit.take().unwrap()),
                }
            }
            let mut out = sink.lock().unwrap();
            out.done = true;
            if let Some(exit) = exit {
                out.exit = Some(exit);
            }
            drop(out);
            let _ = tx.send(true);
        });

        let id = format!("shell_{}", self.next.fetch_add(1, Ordering::Relaxed) + 1);
        let proc = Proc { command: command.to_owned(), out, pgid, exited, task };
        self.procs.lock().unwrap().insert(id.clone(), proc);
        Ok(id)
    }

    /// Output since the last read; None for an unknown id.
    pub fn read(&self, id: &str) -> Option<Read> {
        let procs = self.procs.lock().unwrap();
        let proc = procs.get(id)?;
        let mut out = proc.out.lock().unwrap();
        let read = Read {
            command: proc.command.clone(),
            output: String::from_utf8_lossy(&out.unread).into_owned(),
            dropped: out.dropped,
            exit: out.exit,
        };
        out.unread.clear();
        out.dropped = 0;
        Some(read)
    }

    /// Wait up to `limit` for `id` to exit; false if it is still running (or unknown).
    pub async fn wait(&self, id: &str, limit: Duration) -> bool {
        let Some(mut exited) = self.procs.lock().unwrap().get(id).map(|p| p.exited.clone()) else { return false };
        tokio::time::timeout(limit, exited.wait_for(|done| *done)).await.is_ok_and(|r| r.is_ok())
    }

    /// Kill `id` and everything it started. Some(false) when all of it had
    /// already exited, None for an unknown id.
    pub async fn kill(&self, id: &str) -> Option<bool> {
        let running = {
            let procs = self.procs.lock().unwrap();
            let proc = procs.get(id)?;
            let running = !proc.out.lock().unwrap().done;
            if running {
                proc.kill();
            }
            running
        };
        if running {
            self.wait(id, Duration::from_secs(2)).await;
        }
        Some(running)
    }

    /// The commands there are, without reading what they printed: that is
    /// for the model to read once.
    pub fn list(&self) -> Vec<Listed> {
        let procs = self.procs.lock().unwrap();
        procs
            .iter()
            .map(|(id, proc)| {
                let out = proc.out.lock().unwrap();
                Listed { id: id.clone(), command: proc.command.clone(), exit: out.exit, running: !out.done }
            })
            .collect()
    }

    /// The ids in use, for telling the model which there are.
    pub fn ids(&self) -> Vec<String> {
        self.procs.lock().unwrap().keys().cloned().collect()
    }
}

impl Proc {
    fn kill(&self) {
        if let Some(pgid) = self.pgid {
            kill_group(pgid);
        }
    }
}

/// A command started as the leader of a process group of its own, which is
/// killed as a whole when this is dropped: what the command started goes
/// with it, on a timeout as when its caller is interrupted.
pub struct Group {
    pgid: Option<u32>,
    live: bool,
}

impl Group {
    /// Start `cmd` in a group of its own.
    pub fn spawn(cmd: &mut Command) -> std::io::Result<(tokio::process::Child, Group)> {
        #[cfg(unix)]
        cmd.process_group(0);
        let child = cmd.kill_on_drop(true).spawn()?;
        let group = Group { pgid: child.id(), live: true };
        Ok((child, group))
    }

    /// The command and what it started are gone. An empty group's id may
    /// come to name an unrelated process, so it is no longer signalled.
    pub fn release(&mut self) {
        self.live = false;
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        if let (true, Some(pgid)) = (self.live, self.pgid) {
            kill_group(pgid);
        }
    }
}

/// Kill a process group as a whole, so that a command's children go with it.
pub(crate) fn kill_group(pgid: u32) {
    crate::platform::kill_tree(pgid);
}

impl Drop for Proc {
    fn drop(&mut self) {
        // The leader may be gone while its children still hold the group.
        if !self.out.lock().unwrap().done {
            self.kill();
        }
        // Dropping the task drops the child, which kill_on_drop kills too.
        self.task.abort();
    }
}

impl std::fmt::Debug for Shells {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Shells").field("ids", &self.ids()).finish()
    }
}

/// A command's stdout and stderr, read side by side until both close.
pub(crate) struct Pipes {
    out: Option<ChildStdout>,
    err: Option<ChildStderr>,
    out_buf: [u8; 8192],
    err_buf: [u8; 8192],
}

/// Which of a command's pipes printed something.
pub(crate) enum Stream {
    Out,
    Err,
}

impl Pipes {
    /// The pipes `child` was started with, taken from it.
    pub(crate) fn of(child: &mut Child) -> Self {
        Self { out: child.stdout.take(), err: child.stderr.take(), out_buf: [0; 8192], err_buf: [0; 8192] }
    }

    /// Something still holds one of them open.
    pub(crate) fn open(&self) -> bool {
        self.out.is_some() || self.err.is_some()
    }

    /// What either printed next; None once both are closed. A pipe closes
    /// at its end or when it fails.
    pub(crate) async fn next(&mut self) -> Option<(Stream, &[u8])> {
        loop {
            tokio::select! {
                n = read(&mut self.out, &mut self.out_buf), if self.out.is_some() => match n {
                    Ok(n) if n > 0 => return Some((Stream::Out, &self.out_buf[..n])),
                    _ => self.out = None,
                },
                n = read(&mut self.err, &mut self.err_buf), if self.err.is_some() => match n {
                    Ok(n) if n > 0 => return Some((Stream::Err, &self.err_buf[..n])),
                    _ => self.err = None,
                },
                else => return None,
            }
        }
    }
}

async fn read(pipe: &mut Option<impl AsyncRead + Unpin>, buf: &mut [u8]) -> std::io::Result<usize> {
    match pipe {
        Some(p) => p.read(buf).await,
        None => Ok(0),
    }
}

/// Keep what was read, the latest of it.
fn keep(out: &Mutex<Output>, bytes: &[u8]) {
    let mut out = out.lock().unwrap();
    out.unread.extend_from_slice(bytes);
    if out.unread.len() > MAX_UNREAD {
        let extra = out.unread.len() - MAX_UNREAD;
        out.unread.drain(..extra);
        out.dropped += extra;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sh(script: &str) -> Command {
        let mut cmd = Command::new("sh");
        cmd.arg("-c").arg(script);
        cmd
    }

    #[tokio::test]
    async fn output_arrives_in_pieces_then_the_exit() {
        let shells = Shells::default();
        let id = shells.start(sh("echo a; sleep 0.3; echo b; exit 3"), "test").unwrap();
        assert_eq!(id, "shell_1");
        tokio::time::sleep(Duration::from_millis(150)).await;
        // Listing them does not read what they printed.
        assert_eq!(shells.list(), [Listed { id: id.clone(), command: "test".into(), exit: None, running: true }]);
        let first = shells.read(&id).unwrap();
        assert_eq!((first.output.as_str(), first.exit), ("a\n", None));
        assert!(shells.wait(&id, Duration::from_secs(5)).await);
        assert_eq!(shells.list(), [Listed { id: id.clone(), command: "test".into(), exit: Some(Exit::Code(3)), running: false }]);
        let rest = shells.read(&id).unwrap();
        assert_eq!((rest.output.as_str(), rest.exit), ("b\n", Some(Exit::Code(3))));
        assert_eq!(shells.read(&id).unwrap().output, "", "read output is not repeated");
        assert!(shells.read("shell_9").is_none());
    }

    #[tokio::test]
    async fn the_buffer_keeps_the_latest_output() {
        let shells = Shells::default();
        let id = shells.start(sh("head -c 50000 /dev/zero | tr '\\0' x; echo end"), "flood").unwrap();
        assert!(shells.wait(&id, Duration::from_secs(5)).await);
        tokio::time::sleep(Duration::from_millis(50)).await;
        let read = shells.read(&id).unwrap();
        assert_eq!(read.output.len(), MAX_UNREAD);
        assert_eq!(read.dropped, 50_004 - MAX_UNREAD);
        assert!(read.output.ends_with("xend\n"));
    }

    #[cfg(target_os = "linux")]
    fn alive(pid: &str) -> bool {
        // A zombie is dead, it only waits to be reaped.
        std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|s| !s.contains(") Z "))
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn kill_and_drop_take_the_children_along() {
        let shells = Shells::default();
        let id = shells.start(sh("sleep 30 & echo $!; wait"), "sleeper").unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        let pid = shells.read(&id).unwrap().output.trim().to_owned();
        assert!(alive(&pid));
        assert_eq!(shells.kill(&id).await, Some(true));
        assert_eq!(shells.read(&id).unwrap().exit, Some(Exit::Signal));
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!alive(&pid), "the command's own child is killed too");
        assert_eq!(shells.kill(&id).await, Some(false));

        let shells = Shells::default();
        let id = shells.start(sh("sleep 30 & echo $!; wait"), "sleeper").unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        let pid = shells.read(&id).unwrap().output.trim().to_owned();
        drop(shells);
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!alive(&pid), "dropping the registry kills what it holds");
    }
}
