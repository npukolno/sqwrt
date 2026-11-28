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
    /// A turn just finished.
    Happy,
    /// A turn just failed.
    Sad,
}

/// Where an animation is: the global clock, how long the mood has lasted,
/// and how long ago he was clicked. All in ticks of 80 ms.
#[derive(Debug, Clone, Copy)]
pub struct Clock {
    pub tick: usize,
    pub since: usize,
    pub poked: Option<usize>,
}

/// How long a click animation lasts.
pub const POKE_TICKS: usize = 12;

const COLOR: Color = Color::LightBlue;

// `#` is body, `.` is empty; the eyes are holes. 12×6 pixels → 12×3 cells.
type Bitmap = [&'static str; 6];
const STAND: Bitmap = [".....##.....", "....####....", "...######...", "..##.##.##..", "..########..", "...######..."];
const BLINK: Bitmap = [".....##.....", "....####....", "...######...", "..########..", "..########..", "...######..."];
const SQUINT: Bitmap = [".....##.....", "....####....", "...######...", "..#..##..#..", "..########..", "...######..."];
const WIDE: Bitmap = [".....##.....", "....####....", "...######...", "..##.##.##..", "..##.##.##..", "...######..."];
const LOOK_LEFT: Bitmap = [".....##.....", "....####....", "...######...", "..#.##.###..", "..########..", "...######..."];
const LOOK_RIGHT: Bitmap = [".....##.....", "....####....", "...######...", "..###.##.#..", "..########..", "...######..."];
// The top half leans while the base stays put.
const LEAN_LEFT: Bitmap = ["....##......", "...####.....", "..######....", "..#.##.###..", "..########..", "...######..."];
const LEAN_RIGHT: Bitmap = ["......##....", ".....####...", "....######..", "..###.##.#..", "..########..", "...######..."];
// Squashed flat before and after a hop.
const SQUASH: Bitmap = ["............", ".....##.....", "...######...", "..##.##.##..", ".##########.", "..########.."];
const SQUASH_SQUINT: Bitmap = ["............", ".....##.....", "...######...", ".##..##..##.", ".##########.", "..########.."];
const SQUASH_WIDE: Bitmap = ["............", ".....##.....", "...######...", "..##.##.##..", ".###.##.###.", "..########.."];
// In the air, eyes squeezed happy.
const JUMP: Bitmap = ["....####....", "...######...", "..#..##..#..", "..########..", "...######...", "............"];
// Melting into a puddle and back.
const MELT: Bitmap = ["............", "............", "....####....", "..##.##.##..", ".##########.", "############"];
const PUDDLE: Bitmap = ["............", "............", "............", "...#.##.#...", ".##########.", "############"];
const PUDDLE_BLINK: Bitmap = ["............", "............", "............", "...######...", ".##########.", "############"];

pub const WIDTH: usize = 12;

/// Plays `steps` of (frame, ticks) once; None once it is over.
fn play(steps: &[(&'static Bitmap, usize)], t: usize) -> Option<&'static Bitmap> {
    let mut end = 0;
    steps.iter().find(|(_, d)| {
        end += d;
        t < end
    }).map(|(f, _)| *f)
}

fn frame(mood: Mood, c: Clock) -> &'static Bitmap {
    // A click beats everything: squish, wobble, shake it off.
    if let Some(p) = c.poked
        && let Some(f) = play(
            &[(&SQUASH_SQUINT, 2), (&LEAN_LEFT, 2), (&LEAN_RIGHT, 2), (&LEAN_LEFT, 2), (&SQUINT, 4)],
            p,
        )
    {
        return f;
    }
    let blink = c.tick % 60 < 2;
    let t = c.since;
    match mood {
        Mood::Thinking if blink => &BLINK,
        Mood::Thinking => [&LOOK_LEFT, &LOOK_LEFT, &STAND, &LOOK_RIGHT, &LOOK_RIGHT, &STAND][(c.tick / 5) % 6],
        // Waddles from side to side.
        Mood::Working => [&LEAN_LEFT, &STAND, &LEAN_RIGHT, &STAND][(c.tick / 3) % 4],
        // Wide-eyed, bouncing on the spot to get attention.
        Mood::Asking => match t % 14 {
            0 | 1 => &SQUASH_WIDE,
            _ => &WIDE,
        },
        // Two happy hops.
        Mood::Happy => play(
            &[
                (&SQUASH_SQUINT, 2),
                (&JUMP, 3),
                (&SQUASH_SQUINT, 2),
                (&SQUINT, 3),
                (&SQUASH_SQUINT, 2),
                (&JUMP, 3),
                (&SQUASH_SQUINT, 2),
            ],
            t,
        )
        .unwrap_or(&SQUINT),
        // Melts into a puddle, sulks, pulls himself together at the end.
        Mood::Sad => play(&[(&STAND, 2), (&SQUASH, 3), (&MELT, 3)], t).unwrap_or(match t {
            26.. => &MELT,
            _ if blink => &PUDDLE_BLINK,
            _ => &PUDDLE,
        }),
        Mood::Idle if blink => &BLINK,
        // Now and then he looks around or stretches.
        Mood::Idle => match c.tick % 150 {
            100..106 => &LOOK_LEFT,
            106..112 => &LOOK_RIGHT,
            130..133 => &LEAN_LEFT,
            133..136 => &LEAN_RIGHT,
            _ => &STAND,
        },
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
pub fn header(mood: Mood, clock: Clock) -> Vec<Line<'static>> {
    half_blocks(frame(mood, clock)).into_iter().map(|row| paint(row, 0, clock.tick)).collect()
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

    fn at(tick: usize, since: usize, poked: Option<usize>) -> Clock {
        Clock { tick, since, poked }
    }

    #[test]
    fn header_sqwrtik() {
        assert_eq!(text(&header(Mood::Idle, at(10, 0, None))), ["    ▄██▄    ", "  ▄█▀██▀█▄  ", "  ▀██████▀  "]);
        assert_eq!(text(&header(Mood::Idle, at(0, 0, None)))[1], "  ▄██████▄  ");
    }

    #[test]
    fn moods_play_their_animations() {
        let f = |mood, c| *frame(mood, c);
        assert_eq!(f(Mood::Happy, at(10, 3, None)), JUMP);
        assert_eq!(f(Mood::Happy, at(10, 40, None)), SQUINT);
        assert_eq!(f(Mood::Sad, at(10, 12, None)), PUDDLE);
        assert_eq!(f(Mood::Sad, at(10, 27, None)), MELT);
        assert_eq!(f(Mood::Asking, at(10, 14, None)), SQUASH_WIDE);
        // A click wins over any mood until it is over.
        assert_eq!(f(Mood::Working, at(10, 0, Some(0))), SQUASH_SQUINT);
        assert_ne!(f(Mood::Idle, at(10, 0, Some(POKE_TICKS))), SQUINT);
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
        for f in [
            &STAND, &BLINK, &SQUINT, &WIDE, &LOOK_LEFT, &LOOK_RIGHT, &LEAN_LEFT, &LEAN_RIGHT, &SQUASH, &SQUASH_SQUINT,
            &SQUASH_WIDE, &JUMP, &MELT, &PUDDLE, &PUDDLE_BLINK,
        ] {
            assert!(f.iter().all(|r| r.len() == WIDTH && r.bytes().all(|b| b == b'#' || b == b'.')));
        }
        for l in &LETTERS {
            assert!(l.iter().all(|r| r.len() == l[0].len() && r.bytes().all(|b| b == b'#' || b == b'.')));
        }
    }
}
