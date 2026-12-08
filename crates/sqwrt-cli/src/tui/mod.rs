//! Full-screen terminal UI.

mod app;
mod dialog;
mod errors;
mod input;
mod keymap;
mod markdown;
mod mascot;
mod memo;
mod permissions;
mod pictures;
mod popup;
mod screen;
mod side;
mod tabs;
mod usage;
mod theme;
mod view;
mod wrap;

#[cfg(test)]
mod tests;

use std::io::{self, BufWriter, Stdout};
use std::time::Duration;

use anyhow::Result;
use crossterm::event::{
    DisableBracketedPaste, DisableFocusChange, DisableMouseCapture, EnableBracketedPaste, EnableFocusChange, EnableMouseCapture,
    EventStream, KeyboardEnhancementFlags, PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
};
use crossterm::execute;
use crossterm::terminal::{
    BeginSynchronizedUpdate, Clear, ClearType, EndSynchronizedUpdate, EnterAlternateScreen, LeaveAlternateScreen, SetTitle,
    disable_raw_mode, enable_raw_mode, supports_keyboard_enhancement,
};
use futures::StreamExt;
use sqwrt_providers::Store;
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use tokio::sync::mpsc::unbounded_channel;

use app::App;

/// Buffered so a frame leaves in one write instead of 1 KiB chunks: the header
/// gradient alone is a few KiB of colour codes per frame.
type Term = Terminal<CrosstermBackend<BufWriter<Stdout>>>;

pub async fn run(store: Store, model: Option<String>, yolo: bool) -> Result<()> {
    // It fails only when the terminal answers nothing it is asked.
    let asked = supports_keyboard_enhancement();
    let (answers, keyboard_enhanced) = (asked.is_ok(), asked.unwrap_or(false));
    install_panic_hook(keyboard_enhanced);
    let mut terminal = setup(keyboard_enhanced)?;
    let result = tokio::select! {
        result = event_loop(&mut terminal, store, model, yolo, keyboard_enhanced, answers) => result,
        // The terminal is put back and the sessions end as on /quit.
        () = crate::asked_to_stop() => Ok(()),
    };
    restore(keyboard_enhanced);
    terminal.show_cursor()?;
    result
}

async fn event_loop(
    terminal: &mut Term,
    store: Store,
    model: Option<String>,
    yolo: bool,
    keyboard_enhanced: bool,
    answers: bool,
) -> Result<()> {
    let (events_tx, mut events) = unbounded_channel();
    let (bg_tx, mut bg) = unbounded_channel();
    let mut app = App::new(store, model, yolo, events_tx, bg_tx)?;
    // The terminal answers on stdin, so it is asked before keys are read;
    // one that never answers is not asked, since the wait for it would
    // swallow the first key typed. Such a one gets half blocks.
    if answers {
        app.pictures = pictures::Pictures::of_terminal();
    }
    app.refresh_stale_models();
    let mut input = EventStream::new();
    let mut tick = tokio::time::interval(Duration::from_millis(80));
    let mut dirty = true;
    let mut title = String::new();

    while !app.quit {
        if app.wants_editor {
            app.wants_editor = false;
            // The editor reads the keys itself: this stream lets go of
            // stdin, and a new one takes it up afterwards.
            drop(input);
            let written = edit(app.input.text(), keyboard_enhanced);
            input = EventStream::new();
            // The screen came back empty: both of the buffers forget what
            // they drew, so the next frame is drawn whole. (`clear` would
            // ask the terminal where its cursor is and wait for an answer.)
            execute!(terminal.backend_mut(), Clear(ClearType::All))?;
            terminal.swap_buffers();
            terminal.swap_buffers();
            match written {
                Ok(text) => app.input.set(text.trim_end().to_owned()),
                Err(e) => app.toast(format!("{e:#}"), app::Level::Error),
            }
            dirty = true;
        }
        // The title says whether sqwrt needs the user, for when it is in
        // another tab; a notice goes to the desktop when it is out of sight.
        let now = app.window_title();
        if now != title {
            execute!(terminal.backend_mut(), SetTitle(&now))?;
            title = now;
        }
        if let Some(text) = app.notify.take() {
            notify(terminal.backend_mut(), &text)?;
        }
        if dirty {
            // The terminal holds the screen until the whole frame has arrived,
            // so a half-drawn frame never shows.
            execute!(terminal.backend_mut(), BeginSynchronizedUpdate)?;
            terminal.draw(|f| view::draw(f, &mut app))?;
            execute!(terminal.backend_mut(), EndSynchronizedUpdate)?;
            dirty = false;
        }
        tokio::select! {
            ev = input.next() => match ev {
                Some(Ok(ev)) => {
                    app.on_terminal(ev);
                    dirty = true;
                }
                Some(Err(e)) => return Err(e.into()),
                None => break,
            },
            // `sqwrt stop`: esc from anywhere, for when the agent has the
            // pointer and keyboard and this terminal does not have the focus.
            () = crate::running::asked_to_interrupt() => {
                app.interrupt();
                dirty = true;
            }
            Some(ev) = events.recv() => {
                app.on_event(ev);
                // Drain the burst so a fast stream costs one redraw, not one per token.
                while let Ok(ev) = events.try_recv() {
                    app.on_event(ev);
                }
                dirty = true;
            }
            Some(b) = bg.recv() => {
                app.on_bg(b);
                dirty = true;
            }
            _ = tick.tick() => dirty |= app.on_tick(),
        }
    }
    Ok(())
}

/// A notice for the desktop: OSC 9, which kitty, iTerm2, WezTerm and
/// ghostty show, and the bell, which marks the window in the others.
fn notify(out: &mut impl io::Write, text: &str) -> io::Result<()> {
    let text: String = text.chars().filter(|c| !c.is_control()).take(200).collect();
    write!(out, "\x1b]9;sqwrt · {text}\x07\x07")?;
    out.flush()
}

/// Hand the terminal to `$VISUAL` or `$EDITOR` with `text` in a file, and
/// take it back with what the file holds then.
fn edit(text: &str, keyboard_enhanced: bool) -> Result<String> {
    use anyhow::Context;
    let editor = ["VISUAL", "EDITOR"].iter().find_map(|v| std::env::var(v).ok().filter(|e| !e.trim().is_empty()));
    let editor = editor.context(crate::i18n::t!("set $EDITOR to write the prompt in it"))?;
    let file = std::env::temp_dir().join(format!("sqwrt-prompt-{}.md", std::process::id()));
    std::fs::write(&file, text)?;
    restore(keyboard_enhanced);
    // The variable may carry arguments, as in `code --wait`.
    let shell = sqwrt_tools::platform::Shell::get();
    let ran = if shell.is_posix() {
        std::process::Command::new(shell.program()).arg("-c").arg(format!("{editor} \"$1\"")).arg("sh").arg(&file).status()
    } else {
        shell.std_command(&format!("{editor} '{}'", file.display().to_string().replace('\'', "''"))).status()
    };
    let back = resume(keyboard_enhanced);
    let written = std::fs::read_to_string(&file);
    let _ = std::fs::remove_file(&file);
    back?;
    let status = ran.with_context(|| crate::i18n::t!("running {}", editor))?;
    anyhow::ensure!(status.success(), crate::i18n::t!("{} ended with {}; the prompt is as it was", editor, status));
    Ok(written?)
}

fn setup(keyboard_enhanced: bool) -> Result<Term> {
    // Half taken is put back: raw mode left on would leave the shell deaf.
    resume(keyboard_enhanced).inspect_err(|_| restore(keyboard_enhanced))?;
    Ok(Terminal::new(CrosstermBackend::new(BufWriter::with_capacity(1 << 16, io::stdout())))?)
}

/// Take the terminal: the other screen, the mouse, pastes, the focus.
fn resume(keyboard_enhanced: bool) -> Result<()> {
    enable_raw_mode()?;
    let mut out = io::stdout();
    // The title that was there is put by, to be put back on the way out.
    io::Write::write_all(&mut out, b"\x1b[22;0t")?;
    execute!(out, EnterAlternateScreen, EnableMouseCapture, EnableBracketedPaste, EnableFocusChange)?;
    if keyboard_enhanced {
        // Lets shift+enter be told apart from enter.
        execute!(out, PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES))?;
    }
    Ok(())
}

fn restore(keyboard_enhanced: bool) {
    let mut out = io::stdout();
    if keyboard_enhanced {
        let _ = execute!(out, PopKeyboardEnhancementFlags);
    }
    let _ = execute!(out, DisableFocusChange, DisableBracketedPaste, DisableMouseCapture, LeaveAlternateScreen);
    let _ = io::Write::write_all(&mut out, b"\x1b[23;0t");
    let _ = io::Write::flush(&mut out);
    let _ = disable_raw_mode();
}

fn install_panic_hook(keyboard_enhanced: bool) {
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        restore(keyboard_enhanced);
        prev(info);
    }));
}
