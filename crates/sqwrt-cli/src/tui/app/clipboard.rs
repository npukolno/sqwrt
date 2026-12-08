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
    let owned = text.to_owned();
    std::thread::spawn(move || if cfg!(windows) { windows_copy(&owned) } else { desktop_copy(owned.as_bytes()) });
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

/// What Windows keeps as text: UTF-16 with CRLF line ends and a closing NUL.
/// No byte order mark: through clip.exe one stayed in the text, and a link
/// pasted with it in front was no link to a browser.
#[cfg(any(windows, test))]
fn windows_text(text: &str) -> Vec<u16> {
    text.replace("\r\n", "\n").replace('\n', "\r\n").encode_utf16().chain([0]).collect()
}

/// Put `text` on the Windows clipboard as Unicode text, through the system
/// itself: clip.exe guesses at what it reads and gets short Cyrillic wrong.
#[cfg(windows)]
fn windows_copy(text: &str) -> bool {
    use windows_sys::Win32::Foundation::GlobalFree;
    use windows_sys::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData};
    use windows_sys::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
    const CF_UNICODETEXT: u32 = 13;
    let wide = windows_text(text);
    // SAFETY: the clipboard is opened before and closed after every use, and
    // the memory handed to it is allocated, filled and unlocked first; once
    // SetClipboardData takes it, the system owns it.
    unsafe {
        // Another program may hold the clipboard for a moment.
        let opened = (0..10).any(|_| {
            let open = OpenClipboard(std::ptr::null_mut()) != 0;
            if !open {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            open
        });
        if !opened {
            return false;
        }
        EmptyClipboard();
        let memory = GlobalAlloc(GMEM_MOVEABLE, wide.len() * 2);
        let filled = !memory.is_null() && {
            let at = GlobalLock(memory) as *mut u16;
            if !at.is_null() {
                std::ptr::copy_nonoverlapping(wide.as_ptr(), at, wide.len());
                GlobalUnlock(memory);
            }
            !at.is_null()
        };
        let set = filled && !SetClipboardData(CF_UNICODETEXT, memory).is_null();
        if !set && !memory.is_null() {
            GlobalFree(memory);
        }
        CloseClipboard();
        set
    }
}

#[cfg(not(windows))]
fn windows_copy(_: &str) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_gets_utf16_with_crlf_and_no_byte_order_mark() {
        assert_eq!(windows_text("aж\nb"), [u16::from(b'a'), 0x0436, 13, 10, u16::from(b'b'), 0]);
        assert_eq!(windows_text("https://x")[0], u16::from(b'h'), "nothing in front of a link");
    }

    /// The real clipboard, read back through PowerShell: run by hand, as it
    /// takes over what the user copied.
    #[cfg(windows)]
    #[test]
    #[ignore]
    fn windows_clipboard_round_trip() {
        for text in ["https://auth.openai.com/x?y=1", "Ё", "строка\nдве"] {
            assert!(windows_copy(text));
            let out = std::process::Command::new("powershell")
                .args(["-NoProfile", "-Command", "[Console]::OutputEncoding = [Text.Encoding]::UTF8; Get-Clipboard -Raw"])
                .output()
                .unwrap();
            let got = String::from_utf8(out.stdout).unwrap();
            assert_eq!(got.trim_end_matches(['\r', '\n']).replace("\r\n", "\n"), text);
        }
    }
}
