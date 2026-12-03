//! Only the terminal's own 16 colors, so sqwrt wears the user's theme.
//! Light blue is the one accent: prompt, selection, buttons. The header alone
//! uses a truecolor blue-to-cyan gradient when the terminal supports it.

use ratatui::style::{Color, Modifier, Style};

pub const ACCENT: Color = Color::LightBlue;
pub const MUTED: Color = Color::DarkGray;
pub const TEXT: Color = Color::Reset;
pub const ERR: Color = Color::Red;
pub const CODE: Color = Color::Cyan;
/// Something healthy, like a connected server.
pub const OK: Color = Color::Green;
/// Plan mode: calm, clearly not the default.
pub const PLAN: Color = Color::Cyan;

pub fn fg(c: Color) -> Style {
    Style::new().fg(c)
}

/// A filled button: accent when highlighted, a grey plate otherwise.
pub fn button(highlighted: bool) -> Style {
    if highlighted {
        Style::new().fg(Color::Black).bg(ACCENT).add_modifier(Modifier::BOLD)
    } else {
        Style::new().fg(TEXT).bg(MUTED)
    }
}

pub fn bold(c: Color) -> Style {
    Style::new().fg(c).add_modifier(Modifier::BOLD)
}

/// A day of the activity grid, from no prompts (0) to the busiest (4): the
/// greens of a contributions graph.
pub fn heat(level: u8) -> Style {
    match level {
        0 => fg(MUTED),
        1 => fg(Color::Green).add_modifier(Modifier::DIM),
        2 => fg(Color::Green),
        3 => fg(Color::LightGreen),
        _ => bold(Color::LightGreen),
    }
}
