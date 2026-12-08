//! Which sqwrt processes are running, so that `sqwrt stop` can interrupt
//! them all from anywhere: a key bound in the compositor stops an agent
//! that holds the pointer and keyboard, when the terminal it runs in is not
//! the window that has the focus. Each interactive sqwrt leaves a file
//! named by its process id in `$SQWRT_HOME/run`; stop sends each SIGUSR1,
//! which they take as esc.

use std::path::PathBuf;

use sqwrt_providers::Store;

/// Removes this process's file when sqwrt ends.
pub struct Mark(PathBuf);

impl Drop for Mark {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Note that this process is one `sqwrt stop` should reach.
pub fn mark(store: &Store) -> Option<Mark> {
    let dir = store.dir().join("run");
    std::fs::create_dir_all(&dir).ok()?;
    let path = dir.join(std::process::id().to_string());
    std::fs::write(&path, "").ok()?;
    Some(Mark(path))
}

/// Whether process `pid` is a sqwrt. A file left behind by a crash may
/// name a process that has since become something else.
fn is_sqwrt(pid: &str) -> bool {
    let ours = std::env::current_exe().ok().and_then(|e| e.file_name().map(|n| n.to_owned()));
    let theirs = program_of(pid).and_then(|e| e.file_name().map(|n| n.to_owned()));
    ours.is_some() && ours == theirs
}

/// The program process `pid` runs: `/proc` on Linux, `ps` where there is
/// none (macOS, the BSDs).
fn program_of(pid: &str) -> Option<PathBuf> {
    if cfg!(target_os = "linux") {
        return std::fs::read_link(format!("/proc/{pid}/exe")).ok();
    }
    let out = std::process::Command::new("ps").args(["-p", pid, "-o", "comm="]).output().ok()?;
    let comm = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    (out.status.success() && !comm.is_empty()).then(|| PathBuf::from(comm))
}

/// Interrupt every running sqwrt.
pub fn stop(store: &Store) -> anyhow::Result<()> {
    if cfg!(not(unix)) {
        anyhow::bail!(crate::i18n::t!("`sqwrt stop` needs signals, which this system does not have; press esc in sqwrt instead"));
    }
    let mut stopped: u64 = 0;
    for entry in std::fs::read_dir(store.dir().join("run")).into_iter().flatten().flatten() {
        let pid = entry.file_name().to_string_lossy().into_owned();
        if pid.parse::<u32>().is_ok() && is_sqwrt(&pid) {
            if std::process::Command::new("kill").args(["-USR1", &pid]).status().is_ok_and(|s| s.success()) {
                stopped += 1;
            }
        } else {
            let _ = std::fs::remove_file(entry.path());
        }
    }
    match stopped {
        0 => eprintln!("{}", crate::i18n::t!("no sqwrt is running")),
        n => eprintln!("{}", crate::i18n::plural(n, "interrupted {} sqwrt", "interrupted {} sqwrt")),
    }
    Ok(())
}

/// Resolves each time `sqwrt stop` asks this process to interrupt its turn.
pub async fn asked_to_interrupt() {
    #[cfg(unix)]
    {
        use std::sync::OnceLock;
        use tokio::signal::unix::{SignalKind, signal};
        use tokio::sync::Mutex;
        // One listener for the process, kept between calls so no signal is missed.
        static SIGNAL: OnceLock<Option<Mutex<tokio::signal::unix::Signal>>> = OnceLock::new();
        if let Some(listener) = SIGNAL.get_or_init(|| signal(SignalKind::user_defined1()).ok().map(Mutex::new)) {
            listener.lock().await.recv().await;
            return;
        }
    }
    std::future::pending::<()>().await
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    #[test]
    fn this_process_is_known_for_what_it_runs() {
        assert!(super::is_sqwrt(&std::process::id().to_string()));
        assert!(!super::is_sqwrt("1"), "init is not a sqwrt");
    }
}
