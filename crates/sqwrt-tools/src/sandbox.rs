//! How shell commands are confined. The confinement itself (Landlock on
//! Linux) is applied by a helper process the frontend provides; tools only
//! put it in front of the command.

use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sandbox {
    /// The helper that confines itself, then runs the rest of its arguments.
    pub program: PathBuf,
    /// Its arguments before the command.
    pub prefix: Vec<OsString>,
    /// Where commands may write.
    pub writable: Vec<PathBuf>,
    pub network: bool,
}

impl Sandbox {
    /// `program prefix… -- argv…`
    pub fn command(&self, argv: &[&str]) -> tokio::process::Command {
        let mut cmd = tokio::process::Command::new(&self.program);
        cmd.args(&self.prefix).arg("--").args(argv);
        cmd
    }

    /// One line for the model and the user.
    pub fn describe(&self) -> String {
        let dirs: Vec<String> = self.writable.iter().map(|d| d.display().to_string()).collect();
        let net = if self.network { "network allowed" } else { "no outgoing connections, localhost included" };
        format!("writes only to {}; {net}", dirs.join(", "))
    }
}

/// The sandbox commands run in, or none, shared by the sessions of a
/// folder and their subagents: the user can change it while they run, and
/// every call made after the change finds the new one.
#[derive(Debug, Clone, Default)]
pub struct SandboxSlot(Arc<RwLock<Option<Arc<Sandbox>>>>);

impl SandboxSlot {
    pub fn new(sandbox: Option<Arc<Sandbox>>) -> Self {
        Self(Arc::new(RwLock::new(sandbox)))
    }

    /// The sandbox as it is now.
    pub fn get(&self) -> Option<Arc<Sandbox>> {
        self.0.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Run the next commands of every holder in `sandbox`, or in none.
    pub fn set(&self, sandbox: Option<Arc<Sandbox>>) {
        *self.0.write().unwrap_or_else(|e| e.into_inner()) = sandbox;
    }
}
