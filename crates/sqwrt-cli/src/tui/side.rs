//! The side panel on wide terminals, after opencode's sidebar: the session's
//! title, how full its context is, the MCP servers, and the todo list and
//! tokens spent once those are filled in. Sqwrtik moves to its foot when the
//! header has scrolled out of view, so he stays in sight during work.

use ratatui::Frame;
use ratatui::layout::{Margin, Rect};
use ratatui::style::Modifier;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Paragraph};
use unicode_width::UnicodeWidthStr;

use sqwrt_mcp::Status;

use super::app::{App, Hit, Section, TodoStatus};
use super::mascot::{self, SPINNER};
use super::popup::{cut, effort_glyph};
use super::theme::{self, *};
use super::wrap::wrap;

/// Columns the panel takes, border included.
pub const WIDTH: u16 = 32;
/// From this terminal width the panel shows by itself.
pub const AUTO: u16 = 120;
/// ctrl+b can force it on down to this width; below, the transcript would
/// be too narrow to read.
pub const MIN: u16 = 80;
/// Lines of the title shown at most.
const TITLE_LINES: usize = 2;

type Hits = Vec<(Rect, Hit)>;

/// Whether the panel shows: the user's ctrl+b choice, else the width decides.
pub fn shown(choice: Option<bool>, width: u16) -> bool {
    match choice {
        Some(true) => width >= MIN,
        Some(false) => false,
        None => width >= AUTO,
    }
}

/// Lines with the clickable ones marked by line index.
#[derive(Default)]
struct Body {
    lines: Vec<Line<'static>>,
    hits: Vec<(usize, Hit)>,
}

impl Body {
    fn line(&mut self, line: Line<'static>) {
        self.lines.push(line);
    }

    fn row(&mut self, line: Line<'static>, hit: Hit) {
        self.hits.push((self.lines.len(), hit));
        self.lines.push(line);
    }

    fn blank(&mut self) {
        self.lines.push(Line::default());
    }
}

fn dim(text: impl Into<String>) -> Span<'static> {
    Span::styled(text.into(), theme::fg(MUTED))
}

/// `left` and `right` on one line `width` wide, the right one flush right.
fn spread(mut left: Vec<Span<'static>>, right: Vec<Span<'static>>, width: usize) -> Line<'static> {
    let used: usize = left.iter().chain(&right).map(|s| s.content.width()).sum();
    left.push(Span::raw(" ".repeat(width.saturating_sub(used).max(1))));
    left.extend(right);
    Line::from(left)
}

/// A section's muted header; a foldable one wears ▼ or ▶ and folds on click.
fn header(b: &mut Body, app: &App, name: &str, fold: Option<Section>, note: String, width: usize) -> bool {
    let folded = fold.is_some_and(|s| app.folded.contains(&s));
    let arrow = match fold {
        Some(_) if folded => "▶ ",
        Some(_) => "▼ ",
        None => "",
    };
    let line = spread(vec![Span::styled(format!("{arrow}{name}"), theme::bold(MUTED))], vec![dim(note)], width);
    match fold {
        Some(s) => b.row(line, Hit::Fold(s)),
        None => b.line(line),
    }
    folded
}

/// `950`, `90.0k`, `128k`, `1.0M`.
pub fn tokens(n: u64) -> String {
    match n {
        0..1_000 => n.to_string(),
        1_000..10_000 => format!("{:.1}k", n as f64 / 1e3),
        10_000..1_000_000 => format!("{}k", n / 1_000),
        _ => format!("{:.1}M", n as f64 / 1e6),
    }
}

pub fn draw(f: &mut Frame, app: &App, area: Rect, with_mascot: bool, hits: &mut Hits) {
    let block = Block::bordered().border_type(BorderType::Rounded).border_style(theme::fg(MUTED));
    let inner = block.inner(area).inner(Margin { horizontal: 1, vertical: 0 });
    f.render_widget(block, area);
    let w = inner.width as usize;

    let mut b = Body::default();
    title(&mut b, app, w);
    b.blank();
    context(&mut b, app, w);
    mcp(&mut b, app, w);
    todo(&mut b, app, w);
    spent(&mut b, app, w);

    // Sqwrtik stands at the foot, with a blank line above him, when there
    // is room.
    let height = inner.height as usize;
    let mascot_rows = 3;
    let mascot_at = (with_mascot && b.lines.len() < height.saturating_sub(mascot_rows)).then(|| height - mascot_rows);

    b.lines.truncate(height);
    for (i, hit) in &b.hits {
        if *i < height {
            hits.push((Rect { x: inner.x, y: inner.y + *i as u16, width: inner.width, height: 1 }, *hit));
        }
    }
    f.render_widget(Paragraph::new(b.lines), inner);

    if let Some(top) = mascot_at {
        let look = app.look();
        let mut rows = mascot::header(app.mood(), app.mascot_clock(), look);
        // His drops sit beside him on the ground.
        if look.drops > 0 {
            let drops = mascot::droplets(look.drops, app.tick);
            rows[2].spans.push(Span::raw(" "));
            rows[2].spans.extend(drops.spans);
        }
        let r = Rect { x: inner.x, y: inner.y + top as u16, width: inner.width, height: mascot_rows as u16 };
        f.render_widget(Paragraph::new(rows), r);
        hits.push((Rect { width: (mascot::WIDTH as u16).min(inner.width), ..r }, Hit::Mascot));
    }
}

/// The first prompt, or "new session" and when it began.
fn title(b: &mut Body, app: &App, w: usize) {
    let Some(text) = app.title() else {
        b.line(Line::from(Span::styled("new session", theme::bold(TEXT))));
        b.line(Line::from(dim(format!("started {}", crate::sessions::ago(app.started)))));
        return;
    };
    let mut lines = wrap(Line::from(Span::styled(text.to_owned(), theme::bold(TEXT))), w, 0);
    if lines.len() > TITLE_LINES {
        lines.truncate(TITLE_LINES);
        let last: String = lines[TITLE_LINES - 1].spans.iter().map(|s| s.content.as_ref()).collect();
        let last = cut(&format!("{}…", last.trim_end()), w);
        lines[TITLE_LINES - 1] = Line::from(Span::styled(last, theme::bold(TEXT)));
    }
    for l in lines {
        b.line(l);
    }
}

fn context(b: &mut Body, app: &App, w: usize) {
    header(b, app, "Context", None, String::new(), w);
    match app.context.filter(|(_, window)| *window > 0) {
        Some((used, window)) => {
            let pct = (used * 100 / window).min(100);
            // Like the status line: tenths while a big window fills.
            let shown = if pct < 10 { format!("{:.1}%", used as f64 * 100.0 / window as f64) } else { format!("{pct}%") };
            let hot = pct >= 70;
            b.line(spread(
                vec![Span::raw(format!("{} / {}", tokens(used), tokens(window))), dim(" tokens")],
                vec![Span::styled(shown, theme::fg(if hot { ACCENT } else { MUTED }))],
                w,
            ));
            let filled = (pct as usize * w).div_ceil(100).min(w);
            b.line(Line::from(vec![
                Span::styled("━".repeat(filled), theme::fg(if hot { ACCENT } else { TEXT })),
                Span::styled("─".repeat(w - filled), theme::fg(MUTED)),
            ]));
        }
        None => b.line(Line::from(dim("nothing sent yet"))),
    }
    let model = app.model.as_deref().unwrap_or("no model");
    b.row(Line::from(Span::raw(cut(model, w))), Hit::Model);
    let effort = match app.effort {
        Some(e) => {
            let costly = e >= sqwrt_llm::Effort::XHigh;
            Span::styled(format!("{} {} effort", effort_glyph(e), e.name()), theme::fg(if costly { ACCENT } else { MUTED }))
        }
        None => dim("auto effort"),
    };
    b.row(Line::from(effort), Hit::Effort);
    // The subscription that pays, as the status line names it.
    if let Some(plan) = app.plan() {
        for l in wrap(Line::from(Span::styled(plan.to_owned(), theme::fg(ACCENT))), w, 0) {
            b.line(l);
        }
    }
}

fn mcp(b: &mut Body, app: &App, w: usize) {
    let servers = app.mcp.servers();
    if servers.is_empty() {
        return;
    }
    b.blank();
    let ready = servers.iter().filter(|s| s.status == Status::Ready).count();
    if header(b, app, "MCP", Some(Section::Mcp), format!("{ready}/{}", servers.len()), w) {
        return;
    }
    for (i, s) in servers.iter().enumerate() {
        let (dot, state) = match &s.status {
            Status::Ready => (Span::styled("●", theme::fg(OK)), dim("connected")),
            Status::Untrusted => (Span::styled("○", theme::fg(MUTED)), dim("off")),
            Status::Connecting => (Span::styled(SPINNER[app.tick % SPINNER.len()], theme::fg(ACCENT)), dim("connecting…")),
            Status::Failed(_) => (Span::styled("●", theme::fg(ERR)), Span::styled("error", theme::fg(ERR))),
        };
        let room = w.saturating_sub(2 + 1 + state.content.width());
        b.row(spread(vec![dot, Span::raw(" "), Span::raw(cut(&s.name, room))], vec![state], w), Hit::McpServer(i));
    }
}

fn todo(b: &mut Body, app: &App, w: usize) {
    let todos = app.todos();
    if todos.is_empty() {
        return;
    }
    b.blank();
    let done = todos.iter().filter(|(_, s)| *s == TodoStatus::Completed).count();
    if header(b, app, "Todo", Some(Section::Todo), format!("{done}/{}", todos.len()), w) {
        return;
    }
    for (text, status) in &todos {
        let text = cut(text, w.saturating_sub(2));
        let (mark, style) = match status {
            TodoStatus::Pending => (Span::styled("○ ", theme::fg(MUTED)), theme::fg(TEXT)),
            TodoStatus::InProgress => (Span::styled("▸ ", theme::bold(ACCENT)), theme::bold(TEXT)),
            TodoStatus::Completed => (Span::styled("✓ ", theme::fg(MUTED)), theme::fg(MUTED).add_modifier(Modifier::CROSSED_OUT)),
        };
        b.line(Line::from(vec![mark, Span::styled(text, style)]));
    }
}

fn spent(b: &mut Body, app: &App, w: usize) {
    let spent = app.spent;
    if spent == sqwrt_llm::Tokens::default() {
        return;
    }
    b.blank();
    let total = match app.cost {
        Some(usd) if usd >= 0.01 => format!("${usd:.2}"),
        Some(usd) if usd > 0.0 => "<$0.01".into(),
        _ => tokens(spent.input + spent.output),
    };
    header(b, app, "Spent", None, total, w);
    b.line(Line::from(vec![
        Span::raw(tokens(spent.input)),
        dim(" in · "),
        Span::raw(tokens(spent.output)),
        dim(" out"),
    ]));
    if spent.cache_read > 0 {
        b.line(Line::from(vec![Span::raw(tokens(spent.cache_read)), dim(" from cache")]));
    }
    if let Some(left) = app.limits.and_then(|l| l.percent_left()) {
        b.line(Line::from(vec![Span::raw(format!("{left}%")), dim(" of the rate limit left")]));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shows_by_width_unless_chosen() {
        assert!(!shown(None, 90) && !shown(None, AUTO - 1) && shown(None, AUTO));
        assert!(shown(Some(true), 90) && !shown(Some(true), MIN - 1));
        assert!(!shown(Some(false), 200));
    }

    #[test]
    fn token_counts_read_short() {
        assert_eq!([0, 950, 1_280, 90_000, 128_000, 1_048_576].map(tokens), ["0", "950", "1.3k", "90k", "128k", "1.0M"]);
    }
}
