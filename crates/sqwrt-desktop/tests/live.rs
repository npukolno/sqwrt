//! The pointer and keyboard against a real Hyprland session, so only on
//! request: `cargo test -p sqwrt-desktop --test live -- --ignored`. It
//! opens a small window of its own, acts only on that, and puts the
//! pointer back where it was.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use sqwrt_desktop::tools::DesktopInput;
use sqwrt_desktop::{Desktop, Window};
use sqwrt_tools::{Tool, ToolContext};

const TITLE: &str = "sqwrt live test";

/// A window that writes down what is done to it: clicks and scrolling on
/// its lower part, and the text of its entry when Return is pressed.
const WINDOW: &str = r#"
import os, sys, gi
gi.require_version("Gtk", "4.0")
from gi.repository import Gtk
log = open(sys.argv[1], "a", buffering=1)
log.write(f"pid {os.getpid()}\n")
def activate(app):
    win = Gtk.ApplicationWindow(application=app, title="sqwrt live test", default_width=400, default_height=300)
    box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL)
    entry = Gtk.Entry()
    entry.connect("activate", lambda e: log.write(f"text {e.get_text()}\n"))
    area = Gtk.DrawingArea(vexpand=True, hexpand=True)
    click = Gtk.GestureClick(button=0)
    click.connect("pressed", lambda g, n, x, y: log.write(f"click {g.get_current_button()} {n} {x:.0f} {y:.0f} of {area.get_width()} {area.get_height()}\n"))
    area.add_controller(click)
    scroll = Gtk.EventControllerScroll.new(Gtk.EventControllerScrollFlags.VERTICAL)
    scroll.connect("scroll", lambda c, dx, dy: log.write("scroll down\n" if dy > 0 else "scroll up\n") or True)
    area.add_controller(scroll)
    box.append(entry); box.append(area); win.set_child(box); win.present(); entry.grab_focus()
app = Gtk.Application(application_id="dev.sqwrt.livetest")
app.connect("activate", activate)
app.run(None)
"#;

/// Closes the window, puts the pointer back and removes the test's files,
/// however the test ends.
struct Tidy {
    dir: PathBuf,
    pointer: (i32, i32),
}

impl Drop for Tidy {
    fn drop(&mut self) {
        // The window wrote its process id first thing.
        let logged = std::fs::read_to_string(self.dir.join("log")).unwrap_or_default();
        if let Some(pid) = logged.lines().find_map(|l| l.strip_prefix("pid ")) {
            let _ = std::process::Command::new("kill").arg(pid).status();
        }
        let (x, y) = self.pointer;
        let _ = std::process::Command::new("hyprctl").args(["dispatch", "movecursor", &x.to_string(), &y.to_string()]).output();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

async fn ours(desktop: &dyn Desktop) -> Option<Window> {
    desktop.windows().await.ok()?.into_iter().find(|w| w.title == TITLE)
}

/// Wait for a line of the log that `wanted` accepts.
async fn logged(log: &Path, wanted: impl Fn(&str) -> bool) -> Option<String> {
    for _ in 0..40 {
        let text = std::fs::read_to_string(log).unwrap_or_default();
        if let Some(line) = text.lines().rev().find(|l| wanted(l)) {
            return Some(line.to_owned());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    None
}

#[tokio::test]
#[ignore = "moves the pointer and types in a running Hyprland session"]
async fn the_pointer_and_keyboard_reach_a_window() {
    let desktop: Arc<dyn Desktop> = sqwrt_desktop::detect().unwrap();
    let dir = std::env::temp_dir().join(format!("sqwrt-live-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (script, log) = (dir.join("window.py"), dir.join("log"));
    std::fs::write(&script, WINDOW).unwrap();
    let (px, py) = desktop.pointer().await.unwrap();
    let _tidy = Tidy { dir: dir.clone(), pointer: (px as i32, py as i32) };

    let start = format!("[float; size 400 300; center] python3 {} {}", script.display(), log.display());
    assert!(std::process::Command::new("hyprctl").args(["dispatch", "exec", &start]).status().unwrap().success());
    let mut window = None;
    for _ in 0..100 {
        window = ours(desktop.as_ref()).await;
        if window.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let window = window.expect("the test window did not open");

    let tool = DesktopInput(desktop.clone());
    let ctx = ToolContext::new(".");
    let act = async |input: Value| {
        let out = tool.run(input, &ctx).await;
        assert!(!out.is_error, "{}", out.content);
        assert_eq!(out.images.len(), 1, "every action answers with a picture");
        out.content
    };

    act(json!({ "action": "focus", "window": window.id })).await;
    let seen = desktop.windows().await.unwrap();
    assert!(seen.iter().any(|w| w.title == TITLE && w.focused), "nothing is typed unless our window has the focus: {seen:?}");

    // A point in the lower part of the window, as the model would name it: in the picture's pixels.
    let view = desktop.view().await.unwrap();
    let target = (window.at.0 + window.size.0 / 2.0, window.at.1 + window.size.1 * 0.6);
    let (x, y) = view.to_shot(target.0, target.1);

    act(json!({ "action": "click", "x": x, "y": y })).await;
    let click = logged(&log, |l| l.starts_with("click 1 1 ")).await.expect("the click did not arrive as a left click");
    let numbers: Vec<f64> = click.split(' ').filter_map(|n| n.parse().ok()).collect();
    let (cx, width) = (numbers[2], numbers[4]);
    // The picture is coarser than the desktop: a pixel of it is one and a half of the desktop's.
    assert!((cx - width / 2.0).abs() <= 3.0, "the click landed at {cx} of {width}, not in the middle: {click}");
    println!("left click: {click}");

    assert!(ours(desktop.as_ref()).await.is_some_and(|w| w.focused));
    act(json!({ "action": "type", "text": "hello, sqwrt: Привет!" })).await;
    act(json!({ "action": "key", "keys": "Return" })).await;
    let text = logged(&log, |l| l.starts_with("text ")).await.expect("the typing did not arrive");
    assert_eq!(text, "text hello, sqwrt: Привет!");
    println!("typed: {text}");

    act(json!({ "action": "scroll", "x": x, "y": y, "amount": 3 })).await;
    assert!(logged(&log, |l| l == "scroll down").await.is_some(), "a positive amount scrolls down");
    assert!(!std::fs::read_to_string(&log).unwrap().contains("scroll up"), "and only down");
    act(json!({ "action": "scroll", "x": x, "y": y, "amount": -2 })).await;
    assert!(logged(&log, |l| l == "scroll up").await.is_some(), "a negative amount scrolls up");
    println!("scroll: both ways");

    act(json!({ "action": "double_click", "x": x, "y": y })).await;
    assert!(logged(&log, |l| l.starts_with("click 1 2 ")).await.is_some(), "two presses count as a double click");
    act(json!({ "action": "right_click", "x": x, "y": y })).await;
    assert!(logged(&log, |l| l.starts_with("click 3 ")).await.is_some(), "the right button is button 3");
    act(json!({ "action": "middle_click", "x": x, "y": y })).await;
    assert!(logged(&log, |l| l.starts_with("click 2 ")).await.is_some(), "the middle button is button 2");
    println!("double, right and middle clicks arrived");

    // A key with a modifier: select all, then type over it.
    act(json!({ "action": "key", "keys": "ctrl+a" })).await;
    act(json!({ "action": "type", "text": "replaced" })).await;
    act(json!({ "action": "key", "keys": "Return" })).await;
    assert!(logged(&log, |l| l == "text replaced").await.is_some(), "ctrl+a selected what was there");
    println!("ctrl+a worked");
}
