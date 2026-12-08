//! Naming a file of the folder with `@`: listing them, and finding the
//! ones the letters typed are in.

use super::*;

/// How old the list of the folder's files may get before it is made anew.
const FILES_TTL: Duration = Duration::from_secs(30);
/// As many files are listed, and as many of those that fit are offered.
const FILES_MAX: usize = 50_000;
const FILES_SHOWN: usize = 50;

/// All that the suggestions are made from beside what the app holds,
/// which its stamp stands for: the prompt's text and cursor, whether the
/// history is walked, and whether a popup is open.
#[derive(PartialEq)]
pub(super) struct Suggesting {
    stamp: u64,
    text: String,
    cursor: usize,
    browsing: bool,
    overlay: bool,
}

impl App {
    /// The folder's files, for naming one with `@`: what git would not
    /// ignore, listed anew when the list has grown old. A big folder
    /// takes a while, so they are listed away from the keys and come back
    /// as [`Bg::Files`]; until then nothing is suggested.
    pub(super) fn list_files(&mut self) {
        if self.listing || self.files.as_ref().is_some_and(|(at, _)| at.elapsed() < FILES_TTL) {
            return;
        }
        self.listing = true;
        let (cwd, tx) = (self.cwd.clone(), self.bg_tx.clone());
        tokio::task::spawn_blocking(move || {
            let files = ignore::WalkBuilder::new(&cwd)
                .build()
                .flatten()
                .filter(|e| e.file_type().is_some_and(|t| t.is_file()))
                .filter_map(|e| Some(sqwrt_tools::platform::shown(e.path().strip_prefix(&cwd).ok()?)))
                .take(FILES_MAX)
                .collect();
            let _ = tx.send(Bg::Files(files));
        });
    }

    pub(super) fn listed_files(&mut self, files: Vec<String>) {
        self.files = Some((Instant::now(), files));
        self.listing = false;
    }

    /// The folder's files that `typed` finds, the closest first, each as
    /// a suggestion: its path, and nothing to say about it.
    pub(super) fn files_like(&self, typed: &str) -> Vec<(String, String)> {
        let Some((_, files)) = &self.files else { return Vec::new() };
        let mut found: Vec<(i32, &String)> = files.iter().filter_map(|f| Some((dialog::fuzzy(typed, f)?, f))).collect();
        // Of two as close, the shorter path is the likelier one.
        found.sort_by_key(|(score, f)| (std::cmp::Reverse(*score), f.len()));
        found.into_iter().take(FILES_SHOWN).map(|(_, f)| (f.clone(), String::new())).collect()
    }

    /// Commands matching what is typed, while typing the command word:
    /// built-in commands, then skills; or after an `@`, files. Made once
    /// for what is typed, however many frames and keys ask.
    pub fn suggestions(&self) -> Vec<(String, String)> {
        let key = Suggesting {
            stamp: self.stamp,
            text: self.input.text().to_owned(),
            cursor: self.input.cursor(),
            browsing: self.input.browsing(),
            overlay: self.overlay.is_some(),
        };
        self.suggested.get(key, || self.suggest())
    }

    fn suggest(&self) -> Vec<(String, String)> {
        if self.overlay.is_none()
            && let Some(typed) = self.input.mention()
        {
            return self.files_like(typed);
        }
        let text = self.input.text();
        // A command recalled from history is walked past, not completed.
        if !text.starts_with('/') || text.contains(char::is_whitespace) || self.overlay.is_some() || self.input.browsing() {
            return Vec::new();
        }
        let builtins = COMMANDS.iter().map(|(c, d)| (c.to_string(), crate::i18n::tr_static(d).to_owned()));
        let skills = self.skills.iter().map(|s| (format!("/{}", s.name), s.description.clone()));
        builtins.chain(skills).filter(|(c, _)| c.starts_with(text)).collect()
    }
}
