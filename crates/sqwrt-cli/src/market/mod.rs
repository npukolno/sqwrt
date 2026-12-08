//! Finding what others have made and bringing it in: skills from git
//! repositories (`sqwrt skill`) and MCP servers from the registry
//! (`sqwrt mcp`). Both are other people's instructions and code, so each
//! shows what it is about to install and where it comes from, and asks.

pub mod servers;
pub mod skills;

use std::fmt::Display;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde_json::Value;
use sqwrt_providers::Store;

use crate::i18n::t;

/// Show what is about to be installed, and below it what to think twice
/// about, then ask; a no is the error `refused`. With no terminal there
/// is nobody to ask, and `--yes` has to have said so.
fn agreed(about: &[String], warnings: &[impl Display], question: &str, yes: bool, refused: &str) -> Result<()> {
    about.iter().for_each(|l| eprintln!("{l}"));
    eprintln!();
    warnings.iter().for_each(|l| eprintln!("{l}"));
    if yes {
        return Ok(());
    }
    if !std::io::stdin().is_terminal() {
        bail!(t!("nobody to ask: pass --yes to go ahead"));
    }
    if !dialoguer::Confirm::new().with_prompt(question).default(false).interact()? {
        bail!("{refused}");
    }
    Ok(())
}

/// Where things are installed: `user` in sqwrt's home, or `in_project`
/// at the root of the project.
fn target(store: &Store, project: bool, user: &str, in_project: &str) -> Result<PathBuf> {
    if !project {
        return Ok(store.dir().join(user));
    }
    let cwd = std::env::current_dir()?;
    Ok(crate::trust::project_root(&cwd).join(in_project))
}

/// The JSON a catalog answers with.
async fn get(url: reqwest::Url) -> Result<Value> {
    let host = url.host_str().unwrap_or(t!("the catalog")).to_owned();
    let resp = crate::providers::client()
        .get(url)
        .timeout(Duration::from_secs(20))
        .send()
        .await
        .with_context(|| t!("asking {}", host))?;
    let status = resp.status();
    let body = resp.text().await.with_context(|| t!("reading the answer of {}", host))?;
    let json = serde_json::from_str::<Value>(&body).ok();
    if !status.is_success() {
        // The catalogs say what was wrong in one of these.
        let said = json.as_ref().and_then(|j| ["detail", "message", "error"].iter().find_map(|k| j.get(k)?.as_str()));
        bail!(t!("{} answered {}", host, status) + &said.map(|s| format!(": {s}")).unwrap_or_default());
    }
    json.with_context(|| t!("{} did not answer with JSON", host))
}

/// A catalog's address: the usual one, or the one the environment names
/// (a mirror, a company's own).
fn base(var: &str, usual: &str) -> Result<reqwest::Url> {
    let url = std::env::var(var).unwrap_or_else(|_| usual.to_owned());
    reqwest::Url::parse(&url).with_context(|| t!("{}: `{}` is not a URL", var, url))
}

/// Replace `path` with `text` in one step, so a crash leaves the old file.
fn write(path: &Path, text: &str) -> Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).with_context(|| t!("creating {}", dir.display()))?;
    }
    let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
    std::fs::write(&tmp, text).with_context(|| t!("writing {}", tmp.display()))?;
    std::fs::rename(&tmp, path).with_context(|| t!("replacing {}", path.display()))
}

/// One line of at most `max` characters, fit to print: a catalog's text
/// is a stranger's, and may not steer the terminal.
fn brief(text: &str, max: usize) -> String {
    let text: String = text.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    // `max` characters and then the `…` of a cut.
    crate::text::cut(&crate::text::squash(&text), max + 1)
}
