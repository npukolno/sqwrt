//! Sqwrtik, the drop: a one-colour pixel silhouette with his eyes cut out, drawn with half blocks (two pixels per cell). He lives in
//! the header, next to the SQWRT wordmark.

use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mood {
    Idle,
    /// Waiting on the model.
    Thinking,
    /// A tool is running.
    Working,
    /// Waiting for the user to approve something.
    Asking,
    Happy,
    Sad,
}

const COLOR: Color = Color::LightBlue;

// `#` is body, `.` is empty; the eyes are holes. 12×6 pixels → 12×3 cells.
type Bitmap = [&'static str; 6];
const STAND: Bitmap = [".....##.....", "....####....", "...######...", "..##.##.##..", "..########..", "...######..."];
const BLINK: Bitmap = [".....##.....", "....####....", "...######...", "..########..", "..########..", "...######..."];
const LOOK_LEFT: Bitmap = [".....##.....", "....####....", "...######...", "..#.##.###..", "..########..", "...######..."];
const LOOK_RIGHT: Bitmap = [".....##.....", "....####....", "...######...", "..###.##.#..", "..########..", "...######..."];
// While a tool runs the tip sways from side to side.
const SWAY_LEFT: Bitmap = ["....##......", "....####....", "...######...", "..#.##.###..", "..########..", "...######..."];
const SWAY_RIGHT: Bitmap = ["......##....", "....####....", "...######...", "..###.##.#..", "..########..", "...######..."];

pub const WIDTH: usize = 12;

fn frame(mood: Mood, tick: usize) -> &'static Bitmap {
    if tick % 60 < 2 {
        return &BLINK;
    }
    match mood {
        Mood::Thinking => [&LOOK_LEFT, &LOOK_LEFT, &STAND, &LOOK_RIGHT, &LOOK_RIGHT, &STAND][(tick / 5) % 6],
        Mood::Working => [&SWAY_LEFT, &SWAY_RIGHT][(tick / 3) % 2],
        _ => &STAND,
    }
}

/// Packs a bitmap with an even number of rows into half-block text.
fn half_blocks(rows: &[&str]) -> Vec<String> {
    let on = |x: usize, y: usize| rows[y].as_bytes()[x] == b'#';
    (0..rows.len())
        .step_by(2)
        .map(|y| {
            (0..rows[y].len())
                .map(|x| match (on(x, y), on(x, y + 1)) {
                    (true, true) => '█',
                    (true, false) => '▀',
                    (false, true) => '▄',
                    (false, false) => ' ',
                })
                .collect()
        })
        .collect()
}

/// Three lines tall, in the same flowing gradient as the wordmark.
pub fn header(mood: Mood, tick: usize) -> Vec<Line<'static>> {
    half_blocks(frame(mood, tick)).into_iter().map(|row| paint(row, 0, tick)).collect()
}

// ── wordmark ────────────────────────────────────────────────────────────

// 6 pixels tall, 2px strokes, one empty column between letters.
const LETTERS: [Bitmap; 5] = [
    [".#####", "##....", ".####.", "....##", "....##", "#####."],
    [".####.", "##..##", "##..##", "##..##", "##.##.", ".##.##"],
    ["##...##", "##...##", "##.#.##", "##.#.##", "#######", ".##.##."],
    ["#####.", "##..##", "#####.", "##.##.", "##..##", "##..##"],
    ["######", "..##..", "..##..", "..##..", "..##..", "..##.."],
];

fn wordmark_text() -> Vec<String> {
    let rows: Vec<String> =
        (0..6).map(|y| LETTERS.iter().map(|l| l[y]).collect::<Vec<_>>().join(".")).collect();
    half_blocks(&rows.iter().map(String::as_str).collect::<Vec<_>>())
}

pub fn wordmark_width() -> usize {
    LETTERS.iter().map(|l| l[0].len()).sum::<usize>() + LETTERS.len() - 1
}

/// The terminal can show 24-bit colour.
fn truecolor() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("COLORTERM").is_ok_and(|v| v == "truecolor" || v == "24bit"))
}

/// Blue to cyan.
const GRADIENT: [(f32, f32, f32); 2] = [(143.0, 179.0, 255.0), (127.0, 216.0, 230.0)];

/// Colour of header column `x` at `tick`: a soft blue-to-cyan gradient flowing left
/// to right.
fn shade(x: usize, tick: usize) -> Color {
    let wave = 0.5 + 0.5 * ((x as f32 * 0.16) - tick as f32 * 0.12).sin();
    let [a, b] = GRADIENT;
    let mix = |p: f32, q: f32| (p + (q - p) * wave) as u8;
    Color::Rgb(mix(a.0, b.0), mix(a.1, b.1), mix(a.2, b.2))
}

/// One header row whose first cell sits at column `x0`. The gradient needs
/// truecolor and falls back to the accent blue.
fn paint(row: String, x0: usize, tick: usize) -> Line<'static> {
    if !truecolor() {
        return Line::from(Span::styled(row, Style::new().fg(COLOR)));
    }
    Line::from(
        row.chars()
            .enumerate()
            .map(|(x, c)| match c {
                ' ' => Span::raw(" "),
                _ => Span::styled(c.to_string(), Style::new().fg(shade(x0 + x, tick))),
            })
            .collect::<Vec<_>>(),
    )
}

/// Cells between the mascot and the wordmark.
pub const GAP: usize = 3;

/// SQWRT in a bold bitmap, three lines tall, continuing the mascot's gradient.
pub fn wordmark(tick: usize) -> Vec<Line<'static>> {
    wordmark_text().into_iter().map(|row| paint(row, WIDTH + GAP, tick)).collect()
}

pub const SPINNER: [&str; 8] = ["⣾", "⣽", "⣻", "⢿", "⡿", "⣟", "⣯", "⣷"];

#[cfg(test)]
mod tests {
    use super::*;

    fn text(lines: &[Line]) -> Vec<String> {
        lines.iter().map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect()).collect()
    }

    #[test]
    fn header_sqwrtik() {
        assert_eq!(text(&header(Mood::Idle, 10)), ["    ▄██▄    ", "  ▄█▀██▀█▄  ", "  ▀██████▀  "]);
        assert_eq!(text(&header(Mood::Idle, 0))[1], "  ▄██████▄  ");
    }

    #[test]
    fn wordmark_spells_sqwrt() {
        assert_eq!(
            text(&wordmark(0)),
            [
                "▄█▀▀▀▀ ▄█▀▀█▄ ██   ██ ██▀▀█▄ ▀▀██▀▀",
                " ▀▀▀█▄ ██  ██ ██ █ ██ ██▀██    ██  ",
                "▄▄▄▄█▀ ▀█▄▀█▄ ▀██▀██▀ ██  ██   ██  ",
            ]
        );
        assert!(text(&wordmark(0)).iter().all(|r| r.chars().count() == wordmark_width()));
    }

    #[test]
    fn bitmaps_are_well_formed() {
        for f in [&STAND, &BLINK, &LOOK_LEFT, &LOOK_RIGHT, &SWAY_LEFT, &SWAY_RIGHT] {
            assert!(f.iter().all(|r| r.len() == WIDTH && r.bytes().all(|b| b == b'#' || b == b'.')));
        }
        for l in &LETTERS {
            assert!(l.iter().all(|r| r.len() == l[0].len() && r.bytes().all(|b| b == b'#' || b == b'.')));
        }
    }
}
