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
    use std::process::{Command, Stdio};
    // A terminal that does not speak OSC 52 drops it silently, which leaves
    // the old clipboard in place, so the desktop's own tool is asked too.
    for (tool, args) in [
        ("wl-copy", &[][..]),
        ("xclip", &["-selection", "clipboard"][..]),
        ("xsel", &["--clipboard", "--input"][..]),
    ] {
        let Ok(mut child) = Command::new(tool).args(args).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null()).spawn()
        else {
            continue;
        };
        if let Some(mut pipe) = child.stdin.take() {
            let _ = pipe.write_all(text.as_bytes());
        }
        break;
    }
    let b64 = base64::engine::general_purpose::STANDARD.encode(text);
    let mut out = std::io::stdout();
    let _ = write!(out, "\x1b]52;c;{b64}\x07");
    let _ = out.flush();
}
