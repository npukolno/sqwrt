//! Hyprland, through the programs a Hyprland desktop has at hand: `hyprctl`
//! for windows and the pointer's place, `grim` for the picture, `wtype` for
//! the keyboard and `ydotool` (with its daemon) for buttons and the wheel.

use std::process::Stdio;
use std::time::Duration;

use futures::future::BoxFuture;
use serde_json::Value;
use tokio::process::Command;

use crate::{Button, Desktop, Shot, View, Window};

const TIMEOUT: Duration = Duration::from_secs(10);

pub struct Hyprland;

impl Hyprland {
    /// Fails when what even looking needs is not installed.
    pub fn new() -> Result<Self, String> {
        for program in ["hyprctl", "grim"] {
            if !installed(program) {
                return Err(format!("`{program}` is not installed; operating the desktop needs it"));
            }
        }
        Ok(Self)
    }
}

fn installed(program: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|path| std::env::split_paths(&path).any(|dir| dir.join(program).is_file()))
}

/// Run a program and return what it printed; its first line of complaint
/// when it fails.
async fn run(program: &str, args: &[&str]) -> Result<Vec<u8>, String> {
    let mut cmd = Command::new(program);
    cmd.args(args).stdin(Stdio::null()).kill_on_drop(true);
    let out = match tokio::time::timeout(TIMEOUT, cmd.output()).await {
        Err(_) => return Err(format!("`{program}` did not finish in {}s", TIMEOUT.as_secs())),
        Ok(Err(e)) if e.kind() == std::io::ErrorKind::NotFound => return Err(format!("`{program}` is not installed")),
        Ok(Err(e)) => return Err(format!("`{program}`: {e}")),
        Ok(Ok(out)) => out,
    };
    if out.status.success() {
        return Ok(out.stdout);
    }
    let said = String::from_utf8_lossy(&out.stderr);
    Err(format!("`{program}` failed: {}", said.lines().find(|l| !l.trim().is_empty()).unwrap_or("no reason given").trim()))
}

async fn hyprctl(args: &[&str]) -> Result<Value, String> {
    let out = run("hyprctl", args).await?;
    serde_json::from_slice(&out).map_err(|_| format!("hyprctl {}: {}", args.join(" "), String::from_utf8_lossy(&out).trim()))
}

/// A dispatcher says `ok`, or why not, and exits 0 either way.
async fn dispatch(args: &[&str]) -> Result<(), String> {
    let mut all = vec!["dispatch"];
    all.extend(args);
    let said = String::from_utf8_lossy(&run("hyprctl", &all).await?).trim().to_owned();
    if said == "ok" { Ok(()) } else { Err(format!("hyprctl {}: {said}", all.join(" "))) }
}

/// The box around every monitor, in the compositor's units: its top left
/// corner, width and height. A monitor's pixels are its units times its
/// scale, and a quarter turn swaps its sides.
fn layout(monitors: &Value) -> Option<((f64, f64), f64, f64)> {
    let mut edges: Option<(f64, f64, f64, f64)> = None;
    for m in monitors.as_array()? {
        let n = |k: &str| m[k].as_f64();
        let scale = n("scale").filter(|s| *s > 0.0).unwrap_or(1.0);
        let (mut w, mut h) = (n("width")? / scale, n("height")? / scale);
        if m["transform"].as_u64().is_some_and(|t| t % 2 == 1) {
            (w, h) = (h, w);
        }
        let (x, y) = (n("x")?, n("y")?);
        let (l, t, r, b) = edges.unwrap_or((x, y, x + w, y + h));
        edges = Some((l.min(x), t.min(y), r.max(x + w), b.max(y + h)));
    }
    let (l, t, r, b) = edges?;
    Some(((l, t), r - l, b - t))
}

/// The windows on the workspaces that show, as `hyprctl clients` lists them.
fn windows(clients: &Value, monitors: &Value, active: Option<&str>) -> Vec<Window> {
    let showing: Vec<i64> = monitors
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|m| [m["activeWorkspace"]["id"].as_i64(), m["specialWorkspace"]["id"].as_i64().filter(|id| *id != 0)])
        .flatten()
        .collect();
    let pair = |v: &Value| Some((v.get(0)?.as_f64()?, v.get(1)?.as_f64()?));
    clients
        .as_array()
        .into_iter()
        .flatten()
        .filter(|c| c["mapped"] != false && c["hidden"] != true)
        .filter(|c| c["workspace"]["id"].as_i64().is_some_and(|id| showing.contains(&id)))
        .filter_map(|c| {
            let id = c["address"].as_str()?.to_owned();
            Some(Window {
                focused: active == Some(id.as_str()),
                id,
                app: c["class"].as_str().unwrap_or_default().to_owned(),
                title: c["title"].as_str().unwrap_or_default().to_owned(),
                at: pair(&c["at"])?,
                size: pair(&c["size"])?,
            })
        })
        .collect()
}

/// `ctrl+shift+t` as `wtype` wants it: modifiers held around the key.
fn wtype_keys(combo: &str) -> Result<Vec<String>, String> {
    let mut parts: Vec<&str> = combo.split('+').map(str::trim).collect();
    // `ctrl++` is ctrl and the plus key.
    if combo.trim_end().ends_with('+') {
        parts.retain(|p| !p.is_empty());
        parts.push("plus");
    }
    let Some((key, modifiers)) = parts.split_last().filter(|(k, _)| !k.is_empty()) else {
        return Err("no key given".into());
    };
    let mut held = Vec::new();
    for m in modifiers {
        held.push(match m.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => "ctrl",
            "shift" => "shift",
            "alt" | "option" => "alt",
            "altgr" => "altgr",
            "super" | "meta" | "win" | "cmd" | "logo" => "logo",
            other => return Err(format!("unknown modifier `{other}`; there are ctrl, shift, alt, altgr and super")),
        });
    }
    // The names xkb gives keys, for the ones commonly called otherwise.
    let key = match key.to_ascii_lowercase().as_str() {
        "enter" | "return" => "Return",
        "esc" | "escape" => "Escape",
        "tab" => "Tab",
        "space" => "space",
        "backspace" => "BackSpace",
        "delete" | "del" => "Delete",
        "insert" => "Insert",
        "home" => "Home",
        "end" => "End",
        "pageup" | "page_up" => "Page_Up",
        "pagedown" | "page_down" => "Page_Down",
        "up" => "Up",
        "down" => "Down",
        "left" => "Left",
        "right" => "Right",
        _ => key,
    }
    .to_owned();
    if key.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(format!("`{key}` is not a key"));
    }
    let mut args = Vec::new();
    held.iter().for_each(|m| args.extend(["-M".to_owned(), (*m).to_owned()]));
    args.extend(["-k".to_owned(), key]);
    held.iter().rev().for_each(|m| args.extend(["-m".to_owned(), (*m).to_owned()]));
    Ok(args)
}

/// The size a JPEG says it has: in the frame header, after whatever
/// segments come before it.
fn jpeg_size(jpeg: &[u8]) -> Option<(u32, u32)> {
    let u16_at = |at: usize| Some(u16::from_be_bytes(jpeg.get(at..at + 2)?.try_into().ok()?) as usize);
    (jpeg.get(..2)? == [0xFF, 0xD8]).then_some(())?;
    let mut at = 2;
    loop {
        let (marker, length) = (*jpeg.get(at + 1)?, u16_at(at + 2)?);
        (jpeg[at] == 0xFF).then_some(())?;
        // SOF0 to SOF15, without the three that are not frame headers.
        if (0xC0..=0xCF).contains(&marker) && ![0xC4, 0xC8, 0xCC].contains(&marker) {
            return Some((u16_at(at + 7)? as u32, u16_at(at + 5)? as u32));
        }
        at += 2 + length;
    }
}

impl Desktop for Hyprland {
    fn view(&self) -> BoxFuture<'_, Result<View, String>> {
        Box::pin(async {
            let monitors = hyprctl(&["monitors", "-j"]).await?;
            let (origin, width, height) = layout(&monitors).ok_or("hyprctl lists no monitors")?;
            Ok(View::of(origin, width, height))
        })
    }

    fn screenshot(&self) -> BoxFuture<'_, Result<Shot, String>> {
        Box::pin(async {
            let mut view = self.view().await?;
            // JPEG: a tenth of a PNG's size for a screen, and every picture is
            // sent again with each request that follows it.
            let picture = run("grim", &["-s", &view.factor.to_string(), "-t", "jpeg", "-q", "85", "-"]).await?;
            // The picture's own word on its size, should rounding differ.
            view.size = jpeg_size(&picture).ok_or("grim did not return a picture")?;
            Ok(Shot { picture, view })
        })
    }

    fn windows(&self) -> BoxFuture<'_, Result<Vec<Window>, String>> {
        Box::pin(async {
            let (clients, monitors) = (hyprctl(&["clients", "-j"]).await?, hyprctl(&["monitors", "-j"]).await?);
            let active = hyprctl(&["activewindow", "-j"]).await.ok();
            Ok(windows(&clients, &monitors, active.as_ref().and_then(|a| a["address"].as_str())))
        })
    }

    fn pointer(&self) -> BoxFuture<'_, Result<(f64, f64), String>> {
        Box::pin(async {
            let at = hyprctl(&["cursorpos", "-j"]).await?;
            Ok((at["x"].as_f64().ok_or("hyprctl did not say where the pointer is")?, at["y"].as_f64().unwrap_or(0.0)))
        })
    }

    fn move_to(&self, x: i32, y: i32) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async move {
            dispatch(&["movecursor", &x.to_string(), &y.to_string()]).await?;
            // A warp alone leaves the wheel pointing at whatever the pointer
            // was over before: only a movement of the device itself makes
            // the compositor look again. One step aside and back does it,
            // given a moment to be taken in.
            for step in ["1", "-1"] {
                run("ydotool", &["mousemove", "-x", step, "-y", "0"]).await?;
            }
            tokio::time::sleep(Duration::from_millis(80)).await;
            Ok(())
        })
    }

    fn click(&self, button: Button, times: u8) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async move {
            // ydotool's code for a button: its number, with bits for down and up.
            let code = match button {
                Button::Left => "0xC0",
                Button::Right => "0xC1",
                Button::Middle => "0xC2",
            };
            run("ydotool", &["click", "--repeat", &times.max(1).to_string(), "--next-delay", "80", code]).await.map(drop)
        })
    }

    fn scroll(&self, down: i32) -> BoxFuture<'_, Result<(), String>> {
        // The wheel's own sign: up is positive. In ydotool's short options:
        // it takes `--wheel` without a word and then turns nothing.
        Box::pin(async move { run("ydotool", &["mousemove", "-w", "-x", "0", "-y", &(-down).to_string()]).await.map(drop) })
    }

    fn type_text<'a>(&'a self, text: &'a str) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move { run("wtype", &["--", text]).await.map(drop) })
    }

    fn key<'a>(&'a self, combo: &'a str) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let args = wtype_keys(combo)?;
            run("wtype", &args.iter().map(String::as_str).collect::<Vec<_>>()).await.map(drop)
        })
    }

    fn focus<'a>(&'a self, window: &'a str) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            // Only what hyprctl itself calls a window goes into its command.
            let hex = window.strip_prefix("0x").filter(|h| !h.is_empty() && h.chars().all(|c| c.is_ascii_hexdigit()));
            if hex.is_none() {
                return Err(format!("`{window}` is not a window id; they look like 0x55d0c0de"));
            }
            dispatch(&["focuswindow", &format!("address:{window}")]).await
        })
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn the_layout_is_the_box_around_the_monitors_in_units() {
        let one = json!([{ "x": 0, "y": 0, "width": 1920, "height": 1080, "scale": 1.0, "transform": 0 }]);
        assert_eq!(layout(&one), Some(((0.0, 0.0), 1920.0, 1080.0)));
        // A 4K monitor at scale 2 left of it, and a portrait one on the right.
        let three = json!([
            { "x": -1920, "y": 0, "width": 3840, "height": 2160, "scale": 2.0, "transform": 0 },
            { "x": 0, "y": 0, "width": 1920, "height": 1080, "scale": 1.0, "transform": 0 },
            { "x": 1920, "y": -200, "width": 1920, "height": 1080, "scale": 1.0, "transform": 1 },
        ]);
        assert_eq!(layout(&three), Some(((-1920.0, -200.0), 4920.0, 1920.0)));
        assert_eq!(layout(&json!([])), None);
    }

    #[test]
    fn only_windows_that_show_are_listed() {
        let monitors = json!([{ "activeWorkspace": { "id": 4 }, "specialWorkspace": { "id": 0 } }]);
        let window = |address: &str, workspace: i64, hidden: bool| {
            json!({ "address": address, "class": "kitty", "title": "shell", "at": [10, 20], "size": [800, 600],
                    "workspace": { "id": workspace }, "mapped": true, "hidden": hidden })
        };
        let clients = json!([window("0xa", 4, false), window("0xb", 2, false), window("0xc", 4, true)]);
        let seen = windows(&clients, &monitors, Some("0xa"));
        assert_eq!(
            seen,
            [Window { id: "0xa".into(), app: "kitty".into(), title: "shell".into(), at: (10.0, 20.0), size: (800.0, 600.0), focused: true }],
            "not the one on another workspace, nor the hidden one"
        );
    }

    #[test]
    fn key_combos_become_what_wtype_takes() {
        let keys = |combo: &str| wtype_keys(combo).map(|a| a.join(" "));
        assert_eq!(keys("ctrl+shift+t").unwrap(), "-M ctrl -M shift -k t -m shift -m ctrl");
        assert_eq!(keys("Enter").unwrap(), "-k Return");
        assert_eq!(keys("super + Left").unwrap(), "-M logo -k Left -m logo");
        assert_eq!(keys("ctrl++").unwrap(), "-M ctrl -k plus -m ctrl");
        assert_eq!(keys("F5").unwrap(), "-k F5");
        assert!(keys("hyper+x").unwrap_err().contains("unknown modifier"));
        assert!(keys("").is_err() && keys("ctrl+a b").is_err());
    }

    /// Against the real desktop, so only on request: `cargo test -p
    /// sqwrt-desktop -- --ignored`. It looks and moves nothing.
    #[tokio::test]
    #[ignore = "needs a running Hyprland session"]
    async fn the_real_desktop_can_be_looked_at() {
        let desktop = Hyprland::new().unwrap();
        let view = desktop.view().await.unwrap();
        let shot = desktop.screenshot().await.unwrap();
        assert_eq!(jpeg_size(&shot.picture), Some(shot.view.size));
        assert!(shot.view.size.0.max(shot.view.size.1) <= crate::MAX_SIDE as u32 && shot.view.size == view.size);
        let (x, y) = desktop.pointer().await.unwrap();
        assert!(view.holds(view.to_shot(x, y).0 as f64, view.to_shot(x, y).1 as f64), "the pointer is on the picture");
        let windows = desktop.windows().await.unwrap();
        assert!(windows.iter().filter(|w| w.focused).count() <= 1);
        println!("{}x{} picture, {} bytes, {} windows showing", view.size.0, view.size.1, shot.picture.len(), windows.len());
    }

    #[test]
    fn a_picture_says_its_size() {
        // Start of image, an application segment of 4 bytes, then the frame: 720 high, 1280 wide.
        let jpeg = [0xFF, 0xD8, 0xFF, 0xE0, 0, 4, 1, 2, 0xFF, 0xC0, 0, 11, 8, 0x02, 0xD0, 0x05, 0x00, 3];
        assert_eq!(jpeg_size(&jpeg), Some((1280, 720)));
        assert_eq!(jpeg_size(b"not a picture"), None);
        assert_eq!(jpeg_size(&jpeg[..10]), None, "cut short");
    }
}
