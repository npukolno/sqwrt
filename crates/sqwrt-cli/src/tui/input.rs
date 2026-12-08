//! Multi-line prompt editor with history. The history is shared by every
//! session and folder: each submitted line is appended to a file, so ↑
//! reaches what was typed in earlier launches too.

use std::io::Write;
use std::path::PathBuf;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use unicode_width::UnicodeWidthChar;

#[derive(Default)]
pub struct Input {
    text: String,
    /// Byte offset, always on a char boundary.
    cursor: usize,
    history: Vec<String>,
    history_pos: Option<usize>,
    draft: String,
    /// Where the history is kept, one JSON string per line.
    history_file: Option<PathBuf>,
}

/// How an attached picture is named in the prompt and the transcript:
/// `[Image #1]`. In the prompt the name is one piece: backspace takes it
/// out whole, which takes the picture off, and the cursor steps over it.
pub const IMAGE_MARK: &str = "[Image #";

/// The length of the picture's name `s` starts with, if it starts with one.
pub fn image_at(s: &str) -> Option<usize> {
    let digits = s.strip_prefix(IMAGE_MARK)?;
    let n = digits.bytes().take_while(u8::is_ascii_digit).count();
    (n > 0 && digits[n..].starts_with(']')).then_some(IMAGE_MARK.len() + n + 1)
}

/// Where the picture's name `s` ends with begins, if it ends with one.
fn image_before(s: &str) -> Option<usize> {
    let start = s.rfind(IMAGE_MARK)?;
    (image_at(&s[start..]) == Some(s.len() - start)).then_some(start)
}

/// Every picture's name in `s`, in order.
pub fn images_in(s: &str) -> Vec<&str> {
    s.match_indices(IMAGE_MARK).filter_map(|(i, _)| image_at(&s[i..]).map(|n| &s[i..i + n])).collect()
}

/// `s` without the names of its pictures, which do not come back with it
/// when it is put back in the prompt: a line that was only names goes.
pub fn without_images(s: &str) -> String {
    let mut lines = Vec::new();
    for line in s.lines() {
        let names = images_in(line);
        if names.is_empty() {
            lines.push(line.to_owned());
            continue;
        }
        let mut rest = line.to_owned();
        for name in names {
            rest = rest.replacen(name, "", 1);
        }
        let rest = rest.split_whitespace().collect::<Vec<_>>().join(" ");
        if !rest.is_empty() {
            lines.push(rest);
        }
    }
    lines.join("\n").trim().to_owned()
}

/// Lines of history kept; the file is trimmed back to this when it doubles.
const HISTORY_MAX: usize = 1000;

impl Input {
    /// An editor whose history lives in `file`.
    pub fn with_history(file: PathBuf) -> Self {
        let lines: Vec<String> = std::fs::read_to_string(&file)
            .unwrap_or_default()
            .lines()
            .filter_map(|l| serde_json::from_str(l).ok())
            .collect();
        if lines.len() > 2 * HISTORY_MAX {
            let keep = &lines[lines.len() - HISTORY_MAX..];
            let text: String = keep.iter().filter_map(|l| serde_json::to_string(l).ok()).map(|l| l + "\n").collect();
            let _ = std::fs::write(&file, text);
        }
        let mut history: Vec<String> = Vec::new();
        for l in lines.into_iter().rev().take(HISTORY_MAX).rev() {
            if history.last() != Some(&l) {
                history.push(l);
            }
        }
        Self { history, history_file: Some(file), ..Self::default() }
    }

    /// Whether ↑/↓ are walking the history.
    pub fn browsing(&self) -> bool {
        self.history_pos.is_some()
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    /// Where the cursor is, in bytes.
    pub fn cursor(&self) -> usize {
        self.cursor
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    pub fn set(&mut self, text: impl Into<String>) {
        self.text = text.into();
        self.cursor = self.text.len();
    }

    pub fn clear(&mut self) {
        self.set("");
        self.history_pos = None;
    }

    /// Take the text for submission and remember it.
    pub fn submit(&mut self) -> String {
        let text = std::mem::take(&mut self.text);
        self.cursor = 0;
        self.history_pos = None;
        if !text.trim().is_empty() && self.history.last() != Some(&text) {
            self.history.push(text.clone());
            self.save(&text);
        }
        text
    }

    /// Append to the history file; losing a line must not get in the way.
    fn save(&self, text: &str) {
        let Some(file) = &self.history_file else { return };
        let Ok(line) = serde_json::to_string(text) else { return };
        if let Some(dir) = file.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(file) {
            let _ = writeln!(f, "{line}");
        }
    }

    /// The file being named at the cursor: what follows the `@` of the
    /// word the cursor is at the end of.
    pub fn mention(&self) -> Option<&str> {
        let before = &self.text[..self.cursor];
        before[word_start(before)..].strip_prefix('@')
    }

    /// Put `path` in place of the file being named, ready for what comes next.
    pub fn complete_mention(&mut self, path: &str) {
        let Some(typed) = self.mention().map(str::len) else { return };
        self.text.replace_range(self.cursor - typed..self.cursor, &format!("{path} "));
        self.cursor += path.len() + 1 - typed;
    }

    pub fn insert_str(&mut self, s: &str) {
        let s = s.replace("\r\n", "\n").replace('\r', "\n");
        self.text.insert_str(self.cursor, &s);
        self.cursor += s.len();
    }

    pub fn newline(&mut self) {
        self.insert_str("\n");
    }

    /// Handle an editing key. Returns false if the key is not an editing key.
    pub fn handle(&mut self, key: KeyEvent) -> bool {
        let before = self.text.len();
        let handled = self.edit(key);
        // Editing a recalled line makes it a new one.
        if !matches!(key.code, KeyCode::Up | KeyCode::Down) && self.text.len() != before {
            self.history_pos = None;
        }
        handled
    }

    fn edit(&mut self, key: KeyEvent) -> bool {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        match key.code {
            KeyCode::Char('a') if ctrl => self.cursor = self.line_start(),
            KeyCode::Char('e') if ctrl => self.cursor = self.line_end(),
            KeyCode::Char('u') if ctrl => {
                let start = self.line_start();
                self.text.drain(start..self.cursor);
                self.cursor = start;
            }
            KeyCode::Char('k') if ctrl => {
                let end = self.line_end();
                self.text.drain(self.cursor..end);
            }
            KeyCode::Char('w') if ctrl => self.delete_word_back(),
            KeyCode::Backspace if alt || ctrl => self.delete_word_back(),
            KeyCode::Char(c) if !ctrl => {
                let mut buf = [0; 4];
                self.insert_str(c.encode_utf8(&mut buf));
            }
            KeyCode::Backspace => {
                if let Some(prev) = self.step_left() {
                    self.text.drain(prev..self.cursor);
                    self.cursor = prev;
                }
            }
            KeyCode::Delete => {
                if let Some(next) = self.step_right() {
                    self.text.drain(self.cursor..next);
                }
            }
            KeyCode::Left if ctrl || alt => self.cursor = self.word_left(),
            KeyCode::Right if ctrl || alt => self.cursor = self.word_right(),
            KeyCode::Left => self.cursor = self.step_left().unwrap_or(self.cursor),
            KeyCode::Right => self.cursor = self.step_right().unwrap_or(self.cursor),
            KeyCode::Home => self.cursor = self.line_start(),
            KeyCode::End => self.cursor = self.line_end(),
            KeyCode::Up => self.up(),
            KeyCode::Down => self.down(),
            _ => return false,
        }
        true
    }

    fn up(&mut self) {
        let start = self.line_start();
        if start == 0 {
            self.history_prev();
            return;
        }
        let col = self.text[start..self.cursor].chars().count();
        let prev_start = self.text[..start - 1].rfind('\n').map_or(0, |i| i + 1);
        self.cursor = advance(&self.text, prev_start, start - 1, col);
    }

    fn down(&mut self) {
        let end = self.line_end();
        if end == self.text.len() {
            self.history_next();
            return;
        }
        let col = self.text[self.line_start()..self.cursor].chars().count();
        let next_start = end + 1;
        let next_end = self.text[next_start..].find('\n').map_or(self.text.len(), |i| next_start + i);
        self.cursor = advance(&self.text, next_start, next_end, col);
    }

    fn history_prev(&mut self) {
        if self.history.is_empty() {
            return;
        }
        let pos = match self.history_pos {
            None => {
                self.draft = self.text.clone();
                self.history.len() - 1
            }
            Some(p) => p.saturating_sub(1),
        };
        self.history_pos = Some(pos);
        self.set(self.history[pos].clone());
    }

    fn history_next(&mut self) {
        let Some(pos) = self.history_pos else { return };
        if pos + 1 < self.history.len() {
            self.history_pos = Some(pos + 1);
            self.set(self.history[pos + 1].clone());
        } else {
            self.history_pos = None;
            let draft = std::mem::take(&mut self.draft);
            self.set(draft);
        }
    }

    fn line_start(&self) -> usize {
        self.text[..self.cursor].rfind('\n').map_or(0, |i| i + 1)
    }

    fn line_end(&self) -> usize {
        self.text[self.cursor..].find('\n').map_or(self.text.len(), |i| self.cursor + i)
    }

    fn prev_boundary(&self, i: usize) -> Option<usize> {
        self.text[..i].char_indices().next_back().map(|(j, _)| j)
    }

    /// Where one step left of the cursor is: over a picture's name whole.
    fn step_left(&self) -> Option<usize> {
        image_before(&self.text[..self.cursor]).or_else(|| self.prev_boundary(self.cursor))
    }

    /// Where one step right of the cursor is: over a picture's name whole.
    fn step_right(&self) -> Option<usize> {
        image_at(&self.text[self.cursor..]).map(|n| self.cursor + n).or_else(|| self.next_boundary(self.cursor))
    }

    fn next_boundary(&self, i: usize) -> Option<usize> {
        self.text[i..].chars().next().map(|c| i + c.len_utf8())
    }

    fn word_left(&self) -> usize {
        let before = &self.text[..self.cursor];
        word_start(before.trim_end())
    }

    fn word_right(&self) -> usize {
        let after = &self.text[self.cursor..];
        let skip_ws = after.len() - after.trim_start().len();
        let word = after[skip_ws..].find(char::is_whitespace).unwrap_or(after.len() - skip_ws);
        self.cursor + skip_ws + word
    }

    fn delete_word_back(&mut self) {
        let start = self.word_left();
        self.text.drain(start..self.cursor);
        self.cursor = start;
    }

    /// Soft-wrapped rows and the cursor's (row, col) within them.
    pub fn layout(&self, width: usize) -> (Vec<String>, (usize, usize)) {
        let width = width.max(1);
        let mut rows = Vec::new();
        let mut cursor = (0, 0);
        let mut offset = 0;
        for line in self.text.split('\n') {
            let mut row = String::new();
            let mut w = 0;
            for (i, ch) in line.char_indices() {
                let cw = ch.width().unwrap_or(0);
                if w + cw > width && !row.is_empty() {
                    rows.push(std::mem::take(&mut row));
                    w = 0;
                }
                if offset + i == self.cursor {
                    cursor = (rows.len(), w);
                }
                row.push(ch);
                w += cw;
            }
            if offset + line.len() == self.cursor {
                cursor = if w >= width { (rows.len() + 1, 0) } else { (rows.len(), w) };
            }
            rows.push(row);
            offset += line.len() + 1;
        }
        if cursor.0 >= rows.len() {
            rows.push(String::new());
        }
        (rows, cursor)
    }
}

/// Byte offset `col` chars into `text[start..end]`, clamped to `end`.
fn advance(text: &str, start: usize, end: usize, col: usize) -> usize {
    text[start..end].char_indices().nth(col).map_or(end, |(i, _)| start + i)
}

/// Where the last word of `text` begins: after its last whitespace, which
/// may be more than a byte long (a no-break space).
fn word_start(text: &str) -> usize {
    text.char_indices().rev().find(|(_, c)| c.is_whitespace()).map_or(0, |(i, c)| i + c.len_utf8())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    #[test]
    fn a_pictures_name_is_one_piece() {
        let mut input = Input::default();
        input.set("look [Image #12] and [Image #] here");
        assert_eq!(images_in(input.text()), ["[Image #12]"], "a name needs its number");
        // Left steps over it whole, backspace takes it out whole.
        input.cursor = "look [Image #12]".len();
        input.handle(key(KeyCode::Left));
        assert_eq!(input.cursor, "look ".len());
        input.handle(key(KeyCode::Right));
        input.handle(key(KeyCode::Backspace));
        assert_eq!(input.text(), "look  and [Image #] here");
        input.handle(key(KeyCode::Backspace));
        assert_eq!(input.text(), "look and [Image #] here", "and then a character at a time");
        input.set("[Image #1] x");
        input.cursor = 0;
        input.handle(key(KeyCode::Delete));
        assert_eq!(input.text(), " x");

        assert_eq!(without_images("what is [Image #1] on [Image #2]?\n[Image #3]\nthanks"), "what is on ?\nthanks");
        assert_eq!(without_images("  plain   text "), "plain   text");
    }

    #[test]
    fn editing_multiline_and_history() {
        let mut input = Input::default();
        input.insert_str("héllo");
        input.newline();
        input.insert_str("wörld");
        input.handle(key(KeyCode::Up));
        input.handle(key(KeyCode::Backspace));
        // Up keeps the column: end of line 2 → end of line 1.
        assert_eq!(input.text(), "héll\nwörld");

        assert_eq!(input.submit(), "héll\nwörld");
        input.insert_str("draft");
        input.handle(key(KeyCode::Up));
        assert_eq!(input.text(), "héll\nwörld");
        input.handle(key(KeyCode::Down));
        input.handle(key(KeyCode::Down));
        assert_eq!(input.text(), "draft");
    }

    #[test]
    fn history_is_shared_through_its_file() {
        let file = std::env::temp_dir().join(format!("sqwrt-history-test-{}.jsonl", std::process::id()));
        let _ = std::fs::remove_file(&file);
        let mut a = Input::with_history(file.clone());
        for line in ["fix the bug", "/providers", "two\nlines", "two\nlines"] {
            a.insert_str(line);
            a.submit();
        }
        // Another launch sees them, newest first, repeats folded.
        let mut b = Input::with_history(file.clone());
        let mut seen = Vec::new();
        for _ in 0..4 {
            b.handle(key(KeyCode::Up));
            seen.push(b.text().to_owned());
            // Up from the first line of a recalled text walks on.
            b.cursor = 0;
        }
        assert_eq!(seen, ["two\nlines", "/providers", "fix the bug", "fix the bug"]);
        assert!(b.browsing());
        b.handle(key(KeyCode::Char('!')));
        assert!(!b.browsing(), "an edited line is a new one");
        std::fs::remove_file(file).unwrap();
    }

    #[test]
    fn a_no_break_space_ends_a_word_without_a_panic() {
        let mut input = Input::default();
        input.set("look\u{a0}@src и\u{3000}дальше");
        input.cursor = "look\u{a0}@src".len();
        assert_eq!(input.mention(), Some("src"));
        input.cursor = input.text().len();
        assert_eq!(input.word_left(), "look\u{a0}@src и\u{3000}".len());
        input.handle(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL));
        input.handle(KeyEvent::new(KeyCode::Backspace, KeyModifiers::ALT));
    }

    #[test]
    fn a_file_is_named_after_an_at_and_completed_in_place() {
        let mut input = Input::default();
        input.insert_str("look at @src/ma and tell me");
        assert_eq!(input.mention(), None, "the cursor is past the word");
        input.cursor = "look at @src/ma".len();
        assert_eq!(input.mention(), Some("src/ma"));
        input.complete_mention("src/main.rs");
        assert_eq!(input.text(), "look at @src/main.rs  and tell me");
        assert_eq!(input.mention(), None, "it is named; what is typed next is the prompt's");
        input.set("@");
        assert_eq!(input.mention(), Some(""), "a bare @ lists them all");
        input.set("mail me@example.com");
        assert_eq!(input.mention(), None, "an @ inside a word is not one");
    }

    #[test]
    fn layout_wraps_and_places_cursor() {
        let mut input = Input::default();
        input.insert_str("abcdef\nxy");
        let (rows, cursor) = input.layout(4);
        assert_eq!(rows, ["abcd", "ef", "xy"]);
        assert_eq!(cursor, (2, 2));
    }
}
