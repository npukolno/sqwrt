//! Only the terminal's own 16 colors, so sqwrt wears the user's theme.
//! Yellow is reserved for Sqwrtik and the prompt; the header alone uses a
//! truecolor amber gradient when the terminal supports it.

use ratatui::style::{Color, Modifier, Style};

pub const ACCENT: Color = Color::Yellow;
pub const MUTED: Color = Color::DarkGray;
pub const TEXT: Color = Color::Reset;
pub const ERR: Color = Color::Red;
pub const CODE: Color = Color::Cyan;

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
