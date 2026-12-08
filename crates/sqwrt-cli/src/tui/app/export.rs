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
        let path = self.cwd.join(name);
        match std::fs::write(&path, self.markdown()) {
            Ok(()) => self.toast(format!("wrote {}", path.display()), Level::Info),
            Err(e) => self.toast(format!("{}: {e}", path.display()), Level::Error),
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
