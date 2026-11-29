//! Full-screen terminal UI.

mod app;
mod dialog;
mod input;
mod markdown;
mod mascot;
mod popup;
mod side;
mod theme;
mod view;
mod wrap;

#[cfg(test)]
mod tests;

use std::io::{self, BufWriter, Stdout};
use std::time::Duration;

use anyhow::Result;
use crossterm::event::{
    DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture, EventStream,
    KeyboardEnhancementFlags, PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
};
use crossterm::execute;
use crossterm::terminal::{
    BeginSynchronizedUpdate, EndSynchronizedUpdate, EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode,
    enable_raw_mode, supports_keyboard_enhancement,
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
    let keyboard_enhanced = supports_keyboard_enhancement().unwrap_or(false);
    install_panic_hook(keyboard_enhanced);
    let mut terminal = setup(keyboard_enhanced)?;
    let result = tokio::select! {
        result = event_loop(&mut terminal, store, model, yolo) => result,
        // The terminal is put back and the sessions end as on /quit.
        () = crate::asked_to_stop() => Ok(()),
    };
    restore(keyboard_enhanced);
    terminal.show_cursor()?;
    result
}

async fn event_loop(terminal: &mut Term, store: Store, model: Option<String>, yolo: bool) -> Result<()> {
    let (events_tx, mut events) = unbounded_channel();
    let (bg_tx, mut bg) = unbounded_channel();
    let mut app = App::new(store, model, yolo, events_tx, bg_tx)?;
    app.refresh_stale_models();
    let mut input = EventStream::new();
    let mut tick = tokio::time::interval(Duration::from_millis(80));
    let mut dirty = true;

    while !app.quit {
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

fn setup(keyboard_enhanced: bool) -> Result<Term> {
    enable_raw_mode()?;
    let mut out = io::stdout();
    execute!(out, EnterAlternateScreen, EnableMouseCapture, EnableBracketedPaste)?;
    if keyboard_enhanced {
        // Lets shift+enter be told apart from enter.
        execute!(out, PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES))?;
    }
    Ok(Terminal::new(CrosstermBackend::new(BufWriter::with_capacity(1 << 16, out)))?)
}

fn restore(keyboard_enhanced: bool) {
    let mut out = io::stdout();
    if keyboard_enhanced {
        let _ = execute!(out, PopKeyboardEnhancementFlags);
    }
    let _ = execute!(out, DisableBracketedPaste, DisableMouseCapture, LeaveAlternateScreen);
    let _ = disable_raw_mode();
}

fn install_panic_hook(keyboard_enhanced: bool) {
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        restore(keyboard_enhanced);
        prev(info);
    }));
}
