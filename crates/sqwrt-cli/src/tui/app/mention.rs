//! Naming a file of the folder with `@`: listing them, and finding the
//! ones the letters typed are in.

use super::*;

/// How old the list of the folder's files may get before it is made anew.
const FILES_TTL: Duration = Duration::from_secs(30);
/// As many files are listed, and as many of those that fit are offered.
const FILES_MAX: usize = 50_000;
const FILES_SHOWN: usize = 50;

impl App {
    /// The folder's files, for naming one with `@`: what git would not
    /// ignore, listed anew when the list has grown old.
    pub(super) fn list_files(&mut self) {
        if self.files.as_ref().is_some_and(|(at, _)| at.elapsed() < FILES_TTL) {
            return;
        }
        let files = ignore::WalkBuilder::new(&self.cwd)
            .build()
            .flatten()
            .filter(|e| e.file_type().is_some_and(|t| t.is_file()))
            .filter_map(|e| Some(e.path().strip_prefix(&self.cwd).ok()?.to_string_lossy().into_owned()))
            .take(FILES_MAX)
            .collect();
        self.files = Some((Instant::now(), files));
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
}
