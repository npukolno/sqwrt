//! Taking the conversation out: the last reply to the clipboard, all of it
//! to a Markdown file.

use super::*;

impl App {
    /// Put the last thing the model said on the clipboard.
    pub(super) fn copy_reply(&mut self) {
        let reply = self.entries.iter().rev().find_map(|e| match &e.kind {
            EntryKind::Assistant(text) if !text.trim().is_empty() => Some(text.trim().to_owned()),
            _ => None,
        });
        let Some(text) = reply else { return self.toast("nothing said yet to copy", Level::Info) };
        if !cfg!(test) {
            copy(&text);
        }
        self.toast(format!("copied the last reply · {} characters", text.chars().count()), Level::Info);
        self.pointer.copied = Some(text);
    }

    /// `/export [file]`: the conversation as Markdown, to a file in the
    /// folder unless it is given another place.
    pub(super) fn export(&mut self, arg: &str) {
        let name = if arg.is_empty() {
            let at = self.started.duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs());
            format!("sqwrt-{at}.md")
        } else {
            arg.to_owned()
        };
        match write_new(&self.cwd.join(name), &self.markdown()) {
            Ok(path) => self.toast(format!("wrote {}", path.display()), Level::Info),
            Err((path, e)) => self.toast(format!("{}: {e}", path.display()), Level::Error),
        }
    }

    /// What was said, as Markdown: prompts and replies as they are, tool
    /// calls in a line each with their output folded away.
    pub fn markdown(&self) -> String {
        let mut out = format!("# {}\n", self.title().unwrap_or("sqwrt session"));
        for e in &self.entries {
            match &e.kind {
                EntryKind::Welcome | EntryKind::Notice { .. } => {}
                EntryKind::Thought { text, .. } if text.trim().is_empty() => {}
                EntryKind::Thought { text, .. } => {
                    out.push_str(&format!("\n<details><summary>thought</summary>\n\n{}\n\n</details>\n", text.trim()));
                }
                EntryKind::User(text) => out.push_str(&format!("\n## You\n\n{}\n", text.trim())),
                EntryKind::Assistant(text) => out.push_str(&format!("\n{}\n", text.trim())),
                EntryKind::Tool { tool, input, state, output, owner, .. } => {
                    let mark = match state {
                        ToolState::Done { ok: true } => "✓",
                        ToolState::Done { ok: false } => "✗",
                        _ => "…",
                    };
                    let indent = if owner.is_some() { "  " } else { "" };
                    let what = crate::front::brief(input);
                    out.push_str(&format!("\n{indent}- {mark} **{tool}** {}\n", if what.is_empty() { String::new() } else { format!("`{what}`") }));
                    if !output.trim().is_empty() {
                        // A fence longer than any run of backticks in what it holds.
                        let ticks = output.split(|c| c != '`').map(str::len).max().unwrap_or(0).max(2) + 1;
                        let fence = "`".repeat(ticks);
                        out.push_str(&format!("\n{indent}  <details><summary>output</summary>\n\n{fence}\n{}\n{fence}\n\n{indent}  </details>\n", output.trim_end()));
                    }
                }
            }
        }
        out
    }
}

/// Writes `text` to `path`, or beside it as `name-1.md`, `name-2.md`… when
/// a file is there already: an export never writes over one.
fn write_new(path: &std::path::Path, text: &str) -> Result<PathBuf, (PathBuf, std::io::Error)> {
    use std::io::Write;
    let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let ext = path.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
    let mut n = 0;
    loop {
        let candidate = if n == 0 { path.to_owned() } else { path.with_file_name(format!("{stem}-{n}{ext}")) };
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&candidate) {
            Ok(mut file) => return file.write_all(text.as_bytes()).map(|()| candidate.clone()).map_err(|e| (candidate, e)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && n < 1000 => n += 1,
            Err(e) => return Err((candidate, e)),
        }
    }
}
