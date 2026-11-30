//! Pictures that go with a prompt: pasted, dropped, or from the clipboard.

use super::*;

impl App {
    /// Attach the image on the clipboard, if there is one.
    pub(super) fn attach_clipboard(&mut self) {
        match clipboard_image() {
            Some(bytes) => self.attach(None, &bytes),
            None => self.toast("no image on the clipboard (wl-paste or xclip reads it)", Level::Error),
        }
    }

    /// Attach pasted paths that are image files; false when the paste is
    /// anything else, which then goes in as text.
    pub(super) fn attach_paths(&mut self, text: &str) -> bool {
        let lines: Vec<&str> = text.split('\n').map(str::trim).filter(|l| !l.is_empty()).collect();
        let paths: Vec<PathBuf> = lines.iter().filter_map(|l| dropped_path(l)).collect();
        if paths.is_empty() || paths.len() != lines.len() {
            return false;
        }
        let mut read = Vec::new();
        for p in &paths {
            match std::fs::read(p) {
                Ok(bytes) if Image::from_bytes(&bytes).is_ok() => read.push((p, bytes)),
                _ => return false,
            }
        }
        for (p, bytes) in read {
            let name = p.file_name().map_or_else(|| p.display().to_string(), |n| n.to_string_lossy().into_owned());
            self.attach(Some(name), &bytes);
        }
        true
    }

    /// Add a picture to the prompt, numbered among those waiting; `file`
    /// is the name of the file it was, when it was one.
    pub(super) fn attach(&mut self, file: Option<String>, bytes: &[u8]) {
        let label = image_label(self.attachments.len() + 1);
        match Image::from_bytes(bytes) {
            Ok(image) => {
                let kb = bytes.len().div_ceil(1024);
                let what = file.map_or(label.clone(), |f| format!("{f} as {label}"));
                self.toast(format!("attached {what} · {kb} KB · backspace on an empty prompt removes it"), Level::Info);
                self.attachments.push((label, image));
            }
            Err(e) => self.toast(format!("{}: {e}", file.unwrap_or(label)), Level::Error),
        }
    }
}

/// A path from a paste: as typed, quoted, `~/`, or a `file://` URL as file
/// managers drop them. None unless it names a file that exists.
pub(super) fn dropped_path(line: &str) -> Option<PathBuf> {
    let line = line.trim().trim_matches(|c| c == '\'' || c == '"');
    let line = line.strip_prefix("file://").map_or_else(|| line.to_owned(), percent_decode);
    // A shell-escaped drop: `my\ shot.png`.
    let line = line.replace("\\ ", " ");
    let path = match line.strip_prefix("~/") {
        Some(rest) => PathBuf::from(std::env::var_os("HOME")?).join(rest),
        None => PathBuf::from(line),
    };
    path.is_file().then_some(path)
}

pub(super) fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = bytes.get(i + 1..i + 3).and_then(|h| u8::from_str_radix(std::str::from_utf8(h).ok()?, 16).ok());
        match (bytes[i], hex) {
            (b'%', Some(b)) => {
                out.push(b);
                i += 3;
            }
            (b, _) => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}
