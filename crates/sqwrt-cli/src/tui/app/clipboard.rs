//! The desktop's clipboard: text out, a picture in.

use super::*;

/// The image on the desktop's clipboard, through its own tool.
pub(super) fn clipboard_image() -> Option<Vec<u8>> {
    if cfg!(test) {
        return None;
    }
    use std::process::{Command, Stdio};
    let tries: [(&str, &[&str]); 3] = [
        ("wl-paste", &["--no-newline", "--type", "image/png"]),
        ("xclip", &["-selection", "clipboard", "-t", "image/png", "-o"]),
        ("pngpaste", &["-"]),
    ];
    // Windows has no such tool; PowerShell hands the picture over as PNG.
    const WINDOWS: &str = "Add-Type -AssemblyName System.Windows.Forms; $i = [Windows.Forms.Clipboard]::GetImage(); \
        if ($i) { $m = New-Object IO.MemoryStream; $i.Save($m, [Drawing.Imaging.ImageFormat]::Png); \
        $o = [Console]::OpenStandardOutput(); $o.Write($m.ToArray(), 0, $m.Length); $o.Flush() }";
    let windows: [(&str, &[&str]); 1] = [("powershell", &["-NoProfile", "-NonInteractive", "-STA", "-Command", WINDOWS])];
    let tries = if cfg!(windows) { &windows[..] } else { &tries[..] };
    tries.iter().find_map(|(tool, args)| {
        let out = Command::new(tool).args(*args).stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
        (out.status.success() && Image::from_bytes(&out.stdout).is_ok()).then_some(out.stdout)
    })
}

/// Put `text` on the clipboard through the terminal (OSC 52), which works
/// over SSH too where the terminal supports it.
pub(super) fn copy(text: &str) {
    use base64::Engine;
    use std::io::Write;
    // A terminal that does not speak OSC 52 drops it silently, which leaves
    // the old clipboard in place, so the desktop's own tool is asked too,
    // away from the keys: it is waited for.
    let bytes = if cfg!(windows) { utf16_with_bom(&text.replace("\r\n", "\n").replace('\n', "\r\n")) } else { text.as_bytes().to_vec() };
    std::thread::spawn(move || desktop_copy(&bytes));
    let b64 = base64::engine::general_purpose::STANDARD.encode(text);
    let mut out = std::io::stdout();
    let _ = write!(out, "\x1b]52;c;{b64}\x07");
    let _ = out.flush();
}

/// Hand `bytes` to the first of the desktop's clipboard tools that takes
/// them: one that is there but fails (no display to reach, say) gives way
/// to the next. Whether one did.
fn desktop_copy(bytes: &[u8]) -> bool {
    use std::io::Write;
    use std::process::{Command, Stdio};
    let tries: [(&str, &[&str]); 4] = [
        ("wl-copy", &[]),
        ("xclip", &["-selection", "clipboard"]),
        ("xsel", &["--clipboard", "--input"]),
        ("pbcopy", &[]),
    ];
    // clip.exe reads the console's code page unless the text says it is
    // UTF-16, which `copy` makes it for Windows.
    let windows: [(&str, &[&str]); 1] = [("clip", &[])];
    let tries = if cfg!(windows) { &windows[..] } else { &tries[..] };
    tries.iter().any(|(tool, args)| {
        let Ok(mut child) = Command::new(tool).args(*args).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null()).spawn()
        else {
            return false;
        };
        // The pipe closes as it goes out of scope, which ends the input.
        let wrote = child.stdin.take().is_some_and(|mut pipe| pipe.write_all(bytes).is_ok());
        let ended = child.wait().is_ok_and(|status| status.success());
        wrote && ended
    })
}

/// `text` as UTF-16LE after its byte order mark.
fn utf16_with_bom(text: &str) -> Vec<u8> {
    [0xFEFF].into_iter().chain(text.encode_utf16()).flat_map(u16::to_le_bytes).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_gets_utf16_that_says_so() {
        assert_eq!(utf16_with_bom("aж"), [0xFF, 0xFE, b'a', 0, 0x36, 0x04]);
    }
}
