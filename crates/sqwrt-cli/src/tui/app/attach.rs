//! Pictures that go with a prompt: pasted, dropped, or from the clipboard.

use super::*;

impl App {
    /// Attach the image on the clipboard, if there is one.
    pub(super) fn attach_clipboard(&mut self) {
        match clipboard_image() {
            Some(bytes) => self.attach(None, &bytes),
            None => self.toast(t!("no image on the clipboard (wl-paste or xclip reads it)"), Level::Error),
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

    /// Add a picture to the prompt, its name typed in where the cursor is
    /// and numbered after those waiting; `file` is the name of the file it
    /// was, when it was one.
    pub(super) fn attach(&mut self, file: Option<String>, bytes: &[u8]) {
        let number = |label: &str| label[IMAGE_MARK.len()..label.len() - 1].parse::<usize>().unwrap_or(0);
        let label = image_label(self.attachments.iter().map(|(l, _)| number(l)).max().unwrap_or(0) + 1);
        match Image::from_bytes(bytes) {
            Ok(image) => {
                let kb = bytes.len().div_ceil(1024);
                let what = file.map_or(label.clone(), |f| format!("{f}{}{label}", t!(" as ")));
                self.toast(t!("attached {} · {} KB · backspace over its name takes it off", what, kb), Level::Info);
                let before = self.input.text()[..self.input.cursor()].chars().next_back();
                let gap = if before.is_some_and(|c| !c.is_whitespace()) { " " } else { "" };
                self.input.insert_str(&format!("{gap}{label} "));
                self.attachments.push((label, image));
            }
            Err(e) => self.toast(format!("{}: {}", file.unwrap_or(label), tr(&e.to_string())), Level::Error),
        }
    }

    /// Take off the pictures whose names are no longer in the prompt.
    pub(super) fn drop_unnamed(&mut self) {
        let named = super::super::input::images_in(self.input.text());
        let before = self.attachments.len();
        self.attachments.retain(|(label, _)| named.contains(&label.as_str()));
        if self.attachments.len() < before {
            self.toast(if before - self.attachments.len() == 1 { t!("picture taken off") } else { t!("pictures taken off") }, Level::Info);
        }
    }
}

/// The pictures of `attached` that `text` names, in the order it first
/// names them, and the text with them numbered from 1 in that order.
pub(super) fn named_images(text: &str, attached: &[(String, Image)]) -> (Vec<Image>, String) {
    let mut seen: Vec<&str> = Vec::new();
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find(IMAGE_MARK) {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let len = super::super::input::image_at(rest).unwrap_or(IMAGE_MARK.len());
        let label = &rest[..len];
        match attached.iter().any(|(l, _)| l == label) {
            true => {
                let n = seen.iter().position(|s| *s == label).unwrap_or_else(|| {
                    seen.push(label);
                    seen.len() - 1
                });
                out.push_str(&image_label(n + 1));
            }
            false => out.push_str(label),
        }
        rest = &rest[len..];
    }
    out.push_str(rest);
    let images = seen.iter().filter_map(|s| attached.iter().find(|(l, _)| l == s).map(|(_, i)| i.clone())).collect();
    (images, out)
}

/// A path from a paste: as typed, quoted, `~/`, or a `file://` URL as file
/// managers drop them. None unless it names a file that exists.
pub(super) fn dropped_path(line: &str) -> Option<PathBuf> {
    let line = line.trim().trim_matches(|c| c == '\'' || c == '"');
    let line = line.strip_prefix("file://").map_or_else(|| line.to_owned(), percent_decode);
    // `file:///C:/shot.png` names `C:/shot.png` on Windows.
    let line = match line.strip_prefix('/') {
        Some(rest) if cfg!(windows) && rest.as_bytes().get(1) == Some(&b':') => rest.to_owned(),
        _ => line,
    };
    // A shell-escaped drop: `my\ shot.png`.
    let line = line.replace("\\ ", " ");
    let path = match line.strip_prefix("~/") {
        Some(rest) => sqwrt_tools::platform::home()?.join(rest),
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
