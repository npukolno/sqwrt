//! Sqwrtik, the drop: a one-colour pixel silhouette with his eyes cut out, drawn with half blocks (two pixels per cell). He lives in
//! the header, next to the SQWRT wordmark, and shows how the session is
//! doing: his mood, how full the context is (he gets rounder), how hard the
//! model works (he sweats), and running subagents (small drops beside him).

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
/// Sweat stands apart from his blue.
const SWEAT: Color = Color::Cyan;

/// How full the context is, in his figure.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub enum Fullness {
    #[default]
    Slim,
    Plump,
    Round,
    /// From where compaction kicks in (80 %); after it he is slim again.
    Stuffed,
}

impl Fullness {
    /// The stage for context use `(used, window)` of the last response.
    pub fn of(context: Option<(u64, u64)>) -> Self {
        let Some((used, window)) = context.filter(|(_, w)| *w > 0) else { return Self::Slim };
        match used.saturating_mul(100) / window {
            0..40 => Self::Slim,
            40..65 => Self::Plump,
            65..80 => Self::Round,
            _ => Self::Stuffed,
        }
    }

    /// Pixels added on each side of each row, top to bottom: the belly
    /// fills first, then the shoulders.
    fn bulge(self) -> [usize; 6] {
        match self {
            Self::Slim => [0; 6],
            Self::Plump => [0, 0, 0, 1, 1, 0],
            Self::Round => [0, 0, 1, 1, 1, 1],
            Self::Stuffed => [0, 1, 1, 2, 2, 1],
        }
    }
}

/// How hard he works while the model thinks or a tool runs, from the effort.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Pace {
    /// Low effort: slow glances.
    Relaxed,
    #[default]
    Normal,
    /// xhigh and max: quick and sweating.
    Hard,
}

/// What he shows besides his mood.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Look {
    pub fullness: Fullness,
    pub pace: Pace,
    /// Subagents running now.
    pub drops: usize,
}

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
const HEIGHT: usize = 6;

/// Plays `steps` of (frame, ticks) once; None once it is over.
fn play(steps: &[(&'static Bitmap, usize)], t: usize) -> Option<&'static Bitmap> {
    let mut end = 0;
    steps.iter().find(|(_, d)| {
        end += d;
        t < end
    }).map(|(f, _)| *f)
}

fn frame(mood: Mood, c: Clock, pace: Pace) -> &'static Bitmap {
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
        // Glances side to side; at low effort he takes his time.
        Mood::Thinking => match pace {
            Pace::Relaxed => [&STAND, &STAND, &LOOK_LEFT, &STAND, &STAND, &LOOK_RIGHT][(c.tick / 8) % 6],
            Pace::Normal => [&LOOK_LEFT, &LOOK_LEFT, &STAND, &LOOK_RIGHT, &LOOK_RIGHT, &STAND][(c.tick / 5) % 6],
            Pace::Hard => [&LOOK_LEFT, &STAND, &LOOK_RIGHT, &STAND][(c.tick / 2) % 4],
        },
        // Waddles from side to side.
        Mood::Working => {
            let step = match pace {
                Pace::Relaxed => 5,
                Pace::Normal => 3,
                Pace::Hard => 2,
            };
            [&LEAN_LEFT, &STAND, &LEAN_RIGHT, &STAND][(c.tick / step) % 4]
        }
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

/// Packs pixels, `on(x, y)`, `w` wide and an even `h` tall, into half-block text.
fn half_blocks(w: usize, h: usize, on: impl Fn(usize, usize) -> bool) -> Vec<String> {
    (0..h)
        .step_by(2)
        .map(|y| {
            (0..w)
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

/// His body this tick, filled out to the context stage.
fn body(mood: Mood, c: Clock, look: Look) -> [[bool; WIDTH]; HEIGHT] {
    let bitmap = frame(mood, c, look.pace);
    let mut px = [[false; WIDTH]; HEIGHT];
    for (y, row) in bitmap.iter().enumerate() {
        let row = row.as_bytes();
        let (Some(first), Some(last)) = (row.iter().position(|b| *b == b'#'), row.iter().rposition(|b| *b == b'#')) else {
            continue;
        };
        let grow = look.fullness.bulge()[y];
        for (x, p) in px[y].iter_mut().enumerate() {
            // Holes (his eyes) stay holes; only the outline moves out.
            *p = row[x] == b'#' || (x + grow >= first && x < first) || (x > last && x <= last + grow);
        }
    }
    px
}

/// A sweat drop running down beside his head, at high effort while he works.
fn sweat(mood: Mood, c: Clock, look: Look) -> Option<(usize, usize)> {
    let working = matches!(mood, Mood::Thinking | Mood::Working) && c.poked.is_none();
    if look.pace != Pace::Hard || !working {
        return None;
    }
    // Three pixels down, then a pause before the next one.
    let y = (c.tick % 8) / 2;
    (y < 3).then_some((WIDTH - 1, y))
}

/// His rows as half blocks with the sweat, which is its own colour: body
/// cells first, the sweat only where no body is.
fn rows(mood: Mood, c: Clock, look: Look) -> Vec<Vec<(char, bool)>> {
    let px = body(mood, c, look);
    let drop = sweat(mood, c, look);
    let body = half_blocks(WIDTH, HEIGHT, |x, y| px[y][x]);
    let wet = half_blocks(WIDTH, HEIGHT, |x, y| drop == Some((x, y)));
    body.iter()
        .zip(&wet)
        .map(|(b, w)| b.chars().zip(w.chars()).map(|(b, w)| if b == ' ' && w != ' ' { (w, true) } else { (b, false) }).collect())
        .collect()
}

/// Three lines tall, in the same flowing gradient as the wordmark.
pub fn header(mood: Mood, clock: Clock, look: Look) -> Vec<Line<'static>> {
    rows(mood, clock, look).into_iter().map(|row| paint_cells(&row, 0, clock.tick)).collect()
}

/// One line of him for tight spots: the row with his eyes, which still
/// blinks, glances, sweats and widens as he fills up, then a dot per
/// running subagent.
pub fn tiny(mood: Mood, clock: Clock, look: Look) -> Line<'static> {
    let row = rows(mood, clock, look).swap_remove(1);
    let first = row.iter().position(|(c, _)| *c != ' ').unwrap_or(0);
    let last = row.iter().rposition(|(c, _)| *c != ' ').map_or(0, |l| l + 1);
    let mut line = paint_cells(&row[first..last.max(first)], first, clock.tick);
    if look.drops > 0 {
        line.spans.push(Span::raw(" "));
        let dots = "▄".repeat(look.drops.min(MAX_DROPS));
        line.spans.push(Span::styled(dots, Style::new().fg(COLOR)));
        if look.drops > MAX_DROPS {
            line.spans.push(Span::styled(format!("+{}", look.drops - MAX_DROPS), Style::new().fg(super::theme::MUTED)));
        }
    }
    line
}

/// Drops drawn at most; more are counted as `+n`.
pub const MAX_DROPS: usize = 3;

/// The small drops for running subagents, one line tall, each bobbing in
/// turn: `▄█▄` with its tip up, `▄▄▄` pulled in.
pub fn droplets(n: usize, tick: usize) -> Line<'static> {
    let mut spans = Vec::new();
    for i in 0..n.min(MAX_DROPS) {
        if i > 0 {
            spans.push(Span::raw(" "));
        }
        let up = !(tick / 4 + i).is_multiple_of(3);
        spans.push(Span::styled(if up { "▄█▄" } else { "▄▄▄" }, Style::new().fg(COLOR)));
    }
    if n > MAX_DROPS {
        spans.push(Span::styled(format!(" +{}", n - MAX_DROPS), Style::new().fg(super::theme::MUTED)));
    }
    Line::from(spans)
}

/// Cells of `droplets(n)`.
pub fn droplets_width(n: usize) -> usize {
    let shown = n.min(MAX_DROPS);
    let more = if n > MAX_DROPS { format!(" +{}", n - MAX_DROPS).len() } else { 0 };
    (shown * 4).saturating_sub(1) + more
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
    half_blocks(rows[0].len(), rows.len(), |x, y| rows[y].as_bytes()[x] == b'#')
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

/// Header cells whose first sits at column `x0`; sweat (`true`) keeps its
/// own colour.
fn paint_cells(cells: &[(char, bool)], x0: usize, tick: usize) -> Line<'static> {
    let body: String = cells.iter().map(|(c, wet)| if *wet { ' ' } else { *c }).collect();
    let mut spans = paint(body, x0, tick).spans;
    if cells.iter().any(|(_, wet)| *wet) {
        // Split the painted body into cells so a drop can take its place.
        let mut out: Vec<Span<'static>> = Vec::new();
        let mut x = 0;
        for span in spans {
            for ch in span.content.chars() {
                let (c, wet) = cells[x];
                out.push(if wet { Span::styled(c.to_string(), Style::new().fg(SWEAT)) } else { Span::styled(ch.to_string(), span.style) });
                x += 1;
            }
        }
        spans = out;
    }
    Line::from(spans)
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
        let look = Look::default();
        assert_eq!(text(&header(Mood::Idle, at(10, 0, None), look)), ["    ▄██▄    ", "  ▄█▀██▀█▄  ", "  ▀██████▀  "]);
        assert_eq!(text(&header(Mood::Idle, at(0, 0, None), look))[1], "  ▄██████▄  ");
    }

    #[test]
    fn moods_play_their_animations() {
        let f = |mood, c| *frame(mood, c, Pace::Normal);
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
    fn context_stages() {
        let of = |used| Fullness::of(Some((used, 100)));
        assert_eq!([of(0), of(39), of(40), of(64), of(65), of(79), of(80), of(100)].map(|f| f as u8), [0, 0, 1, 1, 2, 2, 3, 3]);
        assert_eq!(Fullness::of(None), Fullness::Slim);
        assert_eq!(Fullness::of(Some((5, 0))), Fullness::Slim, "no window known");
        assert_eq!(Fullness::of(Some((u64::MAX, 1_000_000))), Fullness::Stuffed);
    }

    #[test]
    fn he_fills_out_with_the_context() {
        let draw = |fullness| text(&header(Mood::Idle, at(10, 0, None), Look { fullness, ..Look::default() }));
        let stages = [Fullness::Slim, Fullness::Plump, Fullness::Round, Fullness::Stuffed].map(draw);
        for s in &stages {
            println!("{}\n", s.join("\n"));
        }
        assert_eq!(stages[0], ["    ▄██▄    ", "  ▄█▀██▀█▄  ", "  ▀██████▀  "]);
        assert_eq!(stages[1], ["    ▄██▄    ", " ▄▄█▀██▀█▄▄ ", " ▀▀██████▀▀ "]);
        assert_eq!(stages[2], ["    ▄██▄    ", " ▄██▀██▀██▄ ", " ▀████████▀ "]);
        assert_eq!(stages[3], ["   ▄▄██▄▄   ", "▄▄██▀██▀██▄▄", "▀▀████████▀▀"]);
        // Wider at every stage, his eyes always there.
        let ink = |fullness| body(Mood::Idle, at(10, 0, None), Look { fullness, ..Look::default() }).iter().flatten().filter(|p| **p).count();
        let inks = [Fullness::Slim, Fullness::Plump, Fullness::Round, Fullness::Stuffed].map(ink);
        assert!(inks.windows(2).all(|w| w[0] < w[1]), "{inks:?}");
        assert!(stages.iter().all(|s| s[1].contains("▀██▀")));
    }

    #[test]
    fn high_effort_makes_him_hurry_and_sweat() {
        let thinking = |pace, tick| *frame(Mood::Thinking, at(tick, 0, None), pace);
        let changes = |pace| (3..40).filter(|t| thinking(pace, *t) != thinking(pace, t - 1)).count();
        assert!(changes(Pace::Hard) > changes(Pace::Normal) && changes(Pace::Normal) > changes(Pace::Relaxed));

        let hard = Look { pace: Pace::Hard, ..Look::default() };
        assert_eq!(sweat(Mood::Thinking, at(0, 0, None), hard), Some((WIDTH - 1, 0)));
        assert_eq!(sweat(Mood::Thinking, at(4, 0, None), hard), Some((WIDTH - 1, 2)));
        assert_eq!(sweat(Mood::Thinking, at(6, 0, None), hard), None, "a pause between drops");
        assert_eq!(sweat(Mood::Idle, at(0, 0, None), hard), None, "only while he works");
        assert_eq!(sweat(Mood::Thinking, at(0, 0, None), Look::default()), None);
        let wet = header(Mood::Thinking, at(0, 0, None), hard);
        let drop = wet[0].spans.iter().find(|s| s.style.fg == Some(SWEAT)).expect("a drop");
        assert_eq!(drop.content, "▀");
        assert_eq!(text(&wet)[0].chars().nth(WIDTH - 1), Some('▀'));
    }

    #[test]
    fn drops_count_subagents() {
        let count = |l: &Line| text(std::slice::from_ref(l))[0].matches("▄█▄").count() + text(std::slice::from_ref(l))[0].matches("▄▄▄").count();
        assert_eq!(count(&droplets(0, 0)), 0);
        assert_eq!(count(&droplets(2, 0)), 2);
        assert_eq!(count(&droplets(3, 5)), 3);
        assert_eq!(count(&droplets(7, 0)), MAX_DROPS);
        assert!(text(&[droplets(7, 0)])[0].ends_with(" +4"));
        for n in 0..8 {
            assert_eq!(text(&[droplets(n, 0)])[0].chars().count(), droplets_width(n));
        }
        // They bob in turn.
        assert_ne!(text(&[droplets(3, 0)]), text(&[droplets(3, 4)]));
    }

    #[test]
    fn tiny_is_his_eye_row() {
        let look = Look::default();
        assert_eq!(text(&[tiny(Mood::Idle, at(10, 0, None), look)])[0], "▄█▀██▀█▄");
        let stuffed = Look { fullness: Fullness::Stuffed, drops: 2, ..look };
        assert_eq!(text(&[tiny(Mood::Idle, at(10, 0, None), stuffed)])[0], "▄▄██▀██▀██▄▄ ▄▄");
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
