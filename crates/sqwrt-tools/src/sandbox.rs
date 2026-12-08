//! How shell commands are confined. The confinement itself (Landlock on
//! Linux) is applied by a helper process the frontend provides; tools only
//! put it in front of the command.

use std::ffi::OsString;
use std::path::PathBuf;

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
