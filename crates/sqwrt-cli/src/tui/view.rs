//! Inline layout: transcript, an optional panel that drops in above the
//! prompt (approval, commands, help), the prompt box, and one status line.
//! Wide terminals get the side panel (see `side`) right of all but the
//! status line. Dialogs are centered popups on top (see `popup`). Every
//! clickable spot is recorded in `app.hits` for the mouse.

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Margin, Rect};
use ratatui::style::Modifier;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Paragraph};
use serde_json::Value;
use unicode_width::UnicodeWidthStr;

use sqwrt_protocol::Mode;

use super::app::{APPROVAL_CHOICES, App, Cached, EntryKind, Hit, Level, ToolState};
use super::mascot::{self, Mood, SPINNER};
use super::theme::{self, *};
use super::{markdown, popup, side, wrap::wrap};
use crate::run::brief;
use sqwrt_tools::builtin::{TodoStatus, todos};

/// Lines of a failed tool's output shown without expanding.
const ERROR_PREVIEW_LINES: usize = 3;
/// Command suggestions shown at once.
const COMMAND_ROWS: usize = 8;

type Hits = Vec<(Rect, Hit)>;

enum Panel<'a> {
    Approval { tool: &'a str, input: &'a Value, choice: usize, reason: Option<&'a str> },
    Commands { cmds: Vec<(String, String)>, choice: usize },
}

pub fn draw(f: &mut Frame, app: &mut App) {
    app.width = f.area().width;
    let area = f.area().inner(Margin { horizontal: 1, vertical: 0 });
    let [main, status] = Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).areas(area);
    // The side panel stands beside the transcript and the prompt; the
    // status line keeps the full width.
    let (column, side_area) = if side::shown(app.side, app.width) {
        let [column, _, side] =
            Layout::horizontal([Constraint::Min(1), Constraint::Length(1), Constraint::Length(side::WIDTH)]).areas(main);
        (column, Some(side))
    } else {
        (main, None)
    };
    // Inside the prompt box: border, a space, `› `, text.
    let text_width = column.width.saturating_sub(6) as usize;
    // Attached pictures take a row of their own above the text.
    let attach_row = u16::from(!app.attachments.is_empty());
    let input_rows = app.input.layout(text_width).0.len().clamp(1, 8) as u16 + attach_row;
    let panel_height = panel(app).map_or(0, |p| panel_height(&p, column.width));

    let [transcript, panel_area, input] = Layout::vertical([
        Constraint::Min(1),
        Constraint::Length(panel_height),
        Constraint::Length(input_rows + 2),
    ])
    .areas(column);

    let mut hits = Hits::new();
    let header_seen = draw_transcript(f, app, transcript, &mut hits);
    // Once the header is out of view Sqwrtik shows in the side panel, or
    // small in the status line without one.
    if let Some(area) = side_area {
        side::draw(f, app, area, !header_seen, &mut hits);
    }
    let tiny = side_area.is_none() && !header_seen;
    let panel = panel(app);
    if let Some(p) = &panel {
        draw_panel(f, p, panel_area, &mut hits);
    }
    let input_has_cursor = app.overlay.is_none() && !matches!(panel, Some(Panel::Approval { .. }));
    draw_input(f, app, input, input_has_cursor);
    draw_status(f, app, status, tiny, &mut hits);
    let popup = popup::draw(f, app, f.area(), &mut hits);
    app.hits = hits;
    app.popup = popup;
}

fn panel(app: &App) -> Option<Panel<'_>> {
    if app.overlay.is_some() {
        return None;
    }
    if let Some((tool, input)) = app.approval() {
        return Some(Panel::Approval { tool, input, choice: app.approval_choice, reason: app.approval_reason.as_deref() });
    }
    let cmds = app.suggestions();
    let choice = app.command_choice.min(cmds.len().saturating_sub(1));
    (!cmds.is_empty()).then_some(Panel::Commands { cmds, choice })
}

// ── transcript ──────────────────────────────────────────────────────────

/// Draws the transcript; true when Sqwrtik in the header is in view.
fn draw_transcript(f: &mut Frame, app: &mut App, area: Rect, hits: &mut Hits) -> bool {
    let width = area.width as usize;
    let height = area.height as usize;

    let mut cache = std::mem::take(&mut app.cache);
    cache.resize_with(app.entries.len(), Cached::default);
    for (i, entry) in app.entries.iter().enumerate() {
        let animated = matches!(entry.kind, EntryKind::Welcome | EntryKind::Tool { state: ToolState::Running, .. });
        let c = &mut cache[i];
        if animated || c.rev != entry.rev || c.width != width || c.expand != app.expand_tools || c.lines.is_empty() {
            *c = Cached { rev: entry.rev, width, expand: app.expand_tools, lines: entry_lines(&entry.kind, app, width) };
        }
    }
    app.cache = cache;

    // One blank line after each entry, except before a subagent's cards,
    // which hang under their task. Hidden entries take no room at all.
    let gaps: Vec<bool> = (0..app.cache.len())
        .map(|i| {
            let child_next = matches!(app.entries.get(i + 1).map(|e| &e.kind), Some(EntryKind::Tool { owner: Some(_), .. }))
                && app.cache.get(i + 1).is_some_and(|c| !c.lines.is_empty());
            !app.cache[i].lines.is_empty() && !child_next
        })
        .collect();
    let total: usize = app.cache.iter().zip(&gaps).map(|(c, g)| c.lines.len() + usize::from(*g)).sum();
    app.scroll = app.scroll.min(total.saturating_sub(height));
    let top = total.saturating_sub(height + app.scroll);

    let blank = Line::default();
    // (entry, line within it, line)
    let visible: Vec<(usize, usize, &Line)> = app
        .cache
        .iter()
        .enumerate()
        .flat_map(|(i, c)| {
            let gap = gaps[i].then_some((usize::MAX, 0, &blank));
            c.lines.iter().enumerate().map(move |(j, l)| (i, j, l)).chain(gap)
        })
        .skip(top)
        .take(height)
        .collect();
    for (y, (i, j, _)) in visible.iter().enumerate() {
        let row = |x: u16, width: u16| Rect { x: area.x + x, y: area.y + y as u16, width: width.min(area.width), height: 1 };
        match app.entries.get(*i).map(|e| &e.kind) {
            // Tool cards open and close on click.
            Some(EntryKind::Tool { .. }) => hits.push((row(0, area.width), Hit::Tool(*i))),
            // The mascot's rows: after the blank line, one cell in.
            Some(EntryKind::Welcome) if (1..=3).contains(j) => hits.push((row(1, mascot::WIDTH as u16), Hit::Mascot)),
            _ => {}
        }
    }
    let header_seen = visible.iter().any(|(i, j, _)| {
        matches!(app.entries.get(*i).map(|e| &e.kind), Some(EntryKind::Welcome)) && (1..=3).contains(j)
    });
    let lines: Vec<Line> = visible.into_iter().map(|(_, _, l)| l.clone()).collect();
    let rows = lines.iter().map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect()).collect();
    f.render_widget(Paragraph::new(lines), area);
    app.transcript = (area, rows);
    // The selection is drawn reversed over whatever is there.
    if let Some(s) = app.selection.filter(|s| s.dragged) {
        let buf = f.buffer_mut();
        for y in area.top()..area.bottom() {
            for x in area.left()..area.right() {
                if s.covers(x, y) {
                    let cell = &mut buf[(x, y)];
                    cell.set_style(cell.style().add_modifier(Modifier::REVERSED));
                }
            }
        }
    }

    if app.scroll > 0 {
        let label = format!(" ↓ {} ", app.scroll);
        let w = label.width() as u16;
        let r = Rect { x: area.right().saturating_sub(w), y: area.bottom().saturating_sub(1), width: w, height: 1 };
        f.render_widget(Paragraph::new(Span::styled(label, theme::fg(MUTED).add_modifier(Modifier::REVERSED))), r);
    }
    header_seen
}

fn entry_lines(kind: &EntryKind, app: &App, width: usize) -> Vec<Line<'static>> {
    let mut out = Vec::new();
    let mut add = |line: Line<'static>, indent: usize| out.extend(wrap(line, width, indent));

    match kind {
        EntryKind::Welcome => {
            let model = app.model.as_deref().unwrap_or("no model");
            add(Line::default(), 0);
            // The wordmark only fits next to the mascot on a wide enough terminal;
            // the version sits small at its baseline.
            let version = format!("v{}", env!("CARGO_PKG_VERSION"));
            let mark_width = 1 + mascot::WIDTH + mascot::GAP + mascot::wordmark_width();
            let show_mark = width >= mark_width;
            let show_version = width >= mark_width + 2 + version.len();
            let marks = mascot::wordmark(app.tick);
            let look = app.look();
            let rows = mascot::header(app.mood(), app.mascot_clock(), look);
            let last = rows.len() - 1;
            for (i, row) in rows.into_iter().enumerate() {
                let mut spans = vec![Span::raw(" ")];
                spans.extend(row.spans);
                if show_mark {
                    spans.push(Span::raw(" ".repeat(mascot::GAP)));
                    spans.extend(marks[i].spans.clone());
                    if show_version && i == last {
                        spans.push(Span::styled(format!("  {version}"), theme::fg(MUTED)));
                    }
                }
                add(Line::from(spans), 0);
            }
            // Running subagents drip at his feet.
            if look.drops > 0 {
                let pad = 1 + mascot::WIDTH.saturating_sub(mascot::droplets_width(look.drops)) / 2;
                let mut spans = vec![Span::raw(" ".repeat(pad))];
                spans.extend(mascot::droplets(look.drops, app.tick).spans);
                add(Line::from(spans), 0);
            } else {
                add(Line::default(), 0);
            }
            let model = if app.has_providers { model.to_owned() } else { "no provider yet — /providers".to_owned() };
            let sandbox = match &app.sandbox {
                Ok(_) => " · sandboxed",
                Err(crate::sandbox::Off::Disabled) => "",
                Err(crate::sandbox::Off::Unsupported(_)) => " · no sandbox on this system",
            };
            add(Line::from(Span::styled(format!(" {model} · {}{sandbox}", home_relative(&app.cwd)), theme::fg(MUTED))), 1);
            add(Line::from(Span::styled(" /help for commands", theme::fg(MUTED))), 1);
        }
        EntryKind::User(text) => {
            for (i, l) in text.lines().enumerate() {
                let prefix = if i == 0 { " › " } else { "   " };
                add(Line::from(vec![Span::styled(prefix, theme::fg(MUTED)), Span::styled(l.to_owned(), theme::bold(TEXT))]), 3);
            }
        }
        EntryKind::Assistant(text) => {
            for l in markdown::render(text) {
                let mut spans = vec![Span::raw("   ")];
                spans.extend(l.spans);
                add(Line::from(spans), 3);
            }
        }
        EntryKind::Tool { owner: Some(task), tool, input, state, output, open, .. } => {
            // A finished subagent folds into its task's card.
            let (task_done, task_open) = app.task_card(task);
            if task_done && !task_open && !app.expand_tools {
                return out;
            }
            let (icon, icon_style) = match state {
                ToolState::AwaitingApproval => ("?", theme::fg(ACCENT)),
                ToolState::Running => (SPINNER[app.tick % SPINNER.len()], theme::fg(ACCENT)),
                ToolState::Done { ok: true } => ("✓", theme::fg(MUTED)),
                ToolState::Done { ok: false } => ("✗", theme::fg(ERR)),
            };
            add(
                Line::from(vec![
                    Span::styled("     ⎿ ", theme::fg(MUTED)),
                    Span::styled(format!("{icon} "), icon_style),
                    Span::styled(tool.clone(), theme::fg(MUTED)),
                    Span::styled(format!("  {}", brief(input)), theme::fg(MUTED)),
                    Span::styled(if *state == ToolState::Running { "  (esc to cancel)" } else { "" }, theme::fg(MUTED)),
                ]),
                11,
            );
            let failed = matches!(state, ToolState::Done { ok: false });
            if *open || (failed && !output.is_empty()) {
                let style = theme::fg(if failed { ERR } else { MUTED });
                let n = if *open { usize::MAX } else { ERROR_PREVIEW_LINES };
                for l in output.lines().take(n) {
                    add(Line::from(vec![Span::styled("         │ ", theme::fg(MUTED)), Span::styled(l.to_owned(), style)]), 11);
                }
            }
        }
        EntryKind::Tool { tool, input, state, output, open, call_id, .. } => {
            let expanded = app.expand_tools || *open;
            let failed = matches!(state, ToolState::Done { ok: false });
            let done = matches!(state, ToolState::Done { .. });
            let (icon, icon_style) = match state {
                ToolState::AwaitingApproval => ("?", theme::fg(ACCENT)),
                ToolState::Running => (SPINNER[app.tick % SPINNER.len()], theme::fg(ACCENT)),
                ToolState::Done { ok: true } => ("✓", theme::fg(MUTED)),
                ToolState::Done { ok: false } => ("✗", theme::fg(ERR)),
            };
            let mut header = vec![
                Span::styled(format!("   {icon} "), icon_style),
                Span::styled(tool.clone(), if done { theme::fg(MUTED) } else { theme::bold(TEXT) }),
                Span::styled(format!("  {}", brief(input)), theme::fg(MUTED)),
            ];
            // Esc stops the turn, and with it whatever is running.
            if *state == ToolState::Running {
                header.push(Span::styled("  (esc to cancel)", theme::fg(MUTED)));
            }
            // A task list draws as a checklist instead of its JSON and the tool's reply.
            if let Some(todos) = (tool == "todo_write" && !failed).then(|| todos(input)).flatten() {
                add(Line::from(header), 7);
                for t in todos {
                    let (mark, style) = match t.status {
                        TodoStatus::Pending => ("☐", theme::fg(TEXT)),
                        TodoStatus::InProgress => ("▸", theme::bold(ACCENT)),
                        TodoStatus::Completed => ("☑", theme::fg(MUTED)),
                    };
                    add(Line::from(vec![Span::styled(format!("     {mark} "), style), Span::styled(t.content, style)]), 7);
                }
                return out;
            }
            let line_count = output.lines().count();
            let uses = app.subagent_calls(call_id);
            if uses > 0 {
                let s = if uses == 1 { "" } else { "s" };
                header.push(Span::styled(format!("  {uses} tool use{s}"), theme::fg(MUTED)));
            } else if done && !failed && line_count > 0 && !expanded {
                let s = if line_count == 1 { "" } else { "s" };
                header.push(Span::styled(format!("  {line_count} line{s}"), theme::fg(MUTED)));
            }
            add(Line::from(header), 7);

            let shown = match (expanded, failed) {
                (true, _) => line_count,
                (false, true) => line_count.min(ERROR_PREVIEW_LINES),
                (false, false) => 0,
            };
            let style = theme::fg(if failed { ERR } else { MUTED });
            for l in output.lines().take(shown) {
                add(Line::from(vec![Span::styled("     │ ", theme::fg(MUTED)), Span::styled(l.to_owned(), style)]), 7);
            }
            if failed && shown < line_count {
                add(Line::from(Span::styled(format!("     │ … {} more", line_count - shown), theme::fg(MUTED))), 7);
            }
        }
        EntryKind::Notice { text, level } => {
            let style = theme::fg(if *level == Level::Error { ERR } else { MUTED });
            add(Line::from(Span::styled(format!("   {text}"), style)), 3);
        }
    }
    out
}

fn home_relative(path: &std::path::Path) -> String {
    match std::env::var_os("HOME").map(std::path::PathBuf::from) {
        Some(home) if path.starts_with(&home) => {
            let rest = path.strip_prefix(&home).unwrap_or(path);
            if rest.as_os_str().is_empty() { "~".into() } else { format!("~/{}", rest.display()) }
        }
        _ => path.display().to_string(),
    }
}

// ── prompt and status ───────────────────────────────────────────────────

/// How a permission mode looks: its badge and colour. Default has no badge.
pub fn mode_style(mode: Mode) -> (&'static str, ratatui::style::Color) {
    match mode {
        Mode::Default => ("", MUTED),
        Mode::Auto => ("⏵ auto", ACCENT),
        Mode::Plan => ("⏸ plan", PLAN),
        Mode::Bypass => ("⏵⏵ bypass permissions", ERR),
    }
}

fn draw_input(f: &mut Frame, app: &App, area: Rect, show_cursor: bool) {
    // The prompt's border wears the mode's colour.
    let block = Block::bordered().border_type(BorderType::Rounded).border_style(theme::fg(mode_style(app.mode).1));
    let inner = block.inner(area).inner(Margin { horizontal: 1, vertical: 0 });
    f.render_widget(block, area);

    let ready = !app.busy() && app.approval().is_none();
    let inner = if app.attachments.is_empty() {
        inner
    } else {
        let [chips, rest] = Layout::vertical([Constraint::Length(1), Constraint::Min(1)]).areas(inner);
        let mut spans = Vec::new();
        for (name, _) in &app.attachments {
            spans.push(Span::styled(format!(" {} {name} ", super::app::IMAGE_MARK), theme::button(false)));
            spans.push(Span::raw(" "));
        }
        f.render_widget(Paragraph::new(Line::from(spans)), chips);
        rest
    };
    let [gutter, text_area] = Layout::horizontal([Constraint::Length(2), Constraint::Min(1)]).areas(inner);
    f.render_widget(Paragraph::new(Span::styled("›", theme::bold(if ready { ACCENT } else { MUTED }))), gutter);

    if app.input.is_empty() {
        let hint = if app.busy() { "queue a follow-up" } else { "ask anything  ·  / for commands" };
        f.render_widget(Paragraph::new(Span::styled(hint, theme::fg(MUTED))), text_area);
    }
    let (rows, (crow, ccol)) = app.input.layout(text_area.width as usize);
    let visible = text_area.height as usize;
    let first = crow.saturating_sub(visible.saturating_sub(1));
    if !app.input.is_empty() {
        let lines: Vec<Line> = rows[first..].iter().take(visible).map(|r| Line::raw(r.clone())).collect();
        f.render_widget(Paragraph::new(lines), text_area);
    }
    if show_cursor {
        f.set_cursor_position((text_area.x + ccol as u16, text_area.y + (crow - first) as u16));
    }
}

fn draw_status(f: &mut Frame, app: &App, area: Rect, tiny: bool, hits: &mut Hits) {
    let area = area.inner(Margin { horizontal: 1, vertical: 0 });
    let elapsed = app.turn_started.map(|t| t.elapsed().as_secs()).unwrap_or(0);
    let spin = Span::styled(format!("{} ", SPINNER[app.tick % SPINNER.len()]), theme::fg(ACCENT));
    let dim = |s: String| Span::styled(s, theme::fg(MUTED));

    let left: Vec<Span> = match app.mood() {
        Mood::Asking => vec![Span::styled("● ", theme::fg(ACCENT)), dim("waiting for you".into())],
        Mood::Working => vec![
            spin,
            Span::raw(match app.running_tool().unwrap_or("tool") {
                t @ "compacting context" => t.to_owned(),
                t => format!("running {t}"),
            }),
            dim(format!(" {elapsed}s · esc to stop")),
        ],
        Mood::Thinking => {
            let queued = if app.turns_pending > 1 { format!(" · {} queued", app.turns_pending - 1) } else { String::new() };
            vec![spin, Span::raw("thinking"), dim(format!(" {elapsed}s{queued} · esc to stop"))]
        }
        Mood::Idle | Mood::Happy | Mood::Sad => match &app.toast {
            Some(t) => vec![Span::styled(t.text.clone(), theme::fg(if t.level == Level::Error { ERR } else { MUTED }))],
            None if app.mode == Mode::Default => vec![dim("/help · shift+tab mode".into())],
            None => vec![dim("shift+tab to cycle".into())],
        },
    };
    // Small Sqwrtik, then the mode's badge, lead the line; both are clickable.
    let mut lead: Vec<Span> = Vec::new();
    if tiny {
        let him = mascot::tiny(app.mood(), app.mascot_clock(), app.look());
        let w = him.width() as u16;
        hits.push((Rect { x: area.x, y: area.y, width: w.min(area.width), height: 1 }, Hit::Mascot));
        lead.extend(him.spans);
        lead.push(Span::raw("  "));
    }
    let (badge, color) = mode_style(app.mode);
    if !badge.is_empty() {
        let x = area.x + Line::from(lead.clone()).width() as u16;
        let w = badge.width() as u16;
        hits.push((Rect { x, y: area.y, width: w.min(area.right().saturating_sub(x)), height: 1 }, Hit::Mode));
        lead.extend([Span::styled(badge, theme::bold(color)), Span::raw("  ")]);
    }
    let left = if lead.is_empty() {
        left
    } else {
        lead.extend(left);
        lead
    };
    let model = app.model.as_deref().unwrap_or("no model").to_owned();
    let w = (model.width() as u16).min(area.width);
    hits.push((Rect { x: area.right() - w, y: area.y, width: w, height: 1 }, Hit::Model));
    // The effort, when one is set, right before the model; the costly
    // levels wear the accent.
    let effort = app.effort.map(|e| {
        let text = format!("{} {}", popup::effort_glyph(e), e.name());
        let ew = text.width() as u16;
        let x = area.right().saturating_sub(w + 3 + ew);
        hits.push((Rect { x, y: area.y, width: ew.min(area.width), height: 1 }, Hit::Effort));
        let costly = e >= sqwrt_llm::Effort::XHigh;
        Span::styled(text, theme::fg(if costly { ACCENT } else { MUTED }))
    });
    // How full the context is; it turns to the accent as compaction nears.
    let mut right = Vec::new();
    if let Some((used, window)) = app.context.filter(|(_, w)| *w > 0) {
        let pct = (used * 100 / window).min(100);
        // A million-token window fills by tenths of a percent at first.
        let shown = if pct < 10 { format!("{:.1}", used as f64 * 100.0 / window as f64) } else { pct.to_string() };
        right.push(Span::styled(format!("{shown}% context"), theme::fg(if pct >= 70 { ACCENT } else { MUTED })));
        right.push(dim(" · ".into()));
    }
    // OpenAI asks apps to say when a request uses the ChatGPT plan; the
    // Google one is named the same way.
    if let Some(plan) = app.plan() {
        right.push(Span::styled(plan, theme::fg(ACCENT)));
        right.push(dim(" · ".into()));
    }
    if let Some(e) = effort {
        right.push(e);
        right.push(dim(" · ".into()));
    }
    right.push(dim(model));
    f.render_widget(Paragraph::new(Line::from(left)), area);
    f.render_widget(Paragraph::new(Line::from(right).right_aligned()), area);
}

// ── panels ──────────────────────────────────────────────────────────────

fn panel_height(panel: &Panel, width: u16) -> u16 {
    let body = match panel {
        Panel::Approval { input, reason, .. } => command_lines(input, width).len() + 2 + usize::from(reason.is_some()),
        Panel::Commands { cmds, .. } => cmds.len().min(COMMAND_ROWS),
    };
    body as u16 + 2
}

fn frame(title: &str, accent: bool) -> Block<'_> {
    let color = if accent { ACCENT } else { MUTED };
    Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(theme::fg(color))
        .title(Span::styled(format!(" {title} "), if accent { theme::bold(ACCENT) } else { theme::fg(TEXT) }))
}

fn hint(text: &str) -> Line<'_> {
    Line::from(Span::styled(format!(" {text} "), theme::fg(MUTED))).right_aligned()
}

fn draw_panel(f: &mut Frame, panel: &Panel, area: Rect, hits: &mut Hits) {
    match panel {
        Panel::Approval { tool, input, choice, reason } => {
            let title = format!("allow {tool}?");
            let block = frame(&title, true).title_bottom(hint("← → choose · enter"));
            let inner = block.inner(area).inner(Margin { horizontal: 1, vertical: 0 });
            f.render_widget(block, area);
            let mut lines: Vec<Line> = command_lines(input, area.width).into_iter().map(Line::raw).collect();
            if let Some(why) = reason {
                lines.push(Line::from(Span::styled(format!("⚠ {why}"), theme::fg(ERR))));
            }
            lines.push(Line::default());
            // Filled buttons, the highlighted one in the accent; y / a / n still work.
            let y = inner.y + lines.len() as u16;
            let mut spans = Vec::new();
            let mut x = inner.x;
            let labels = [" Allow ".to_owned(), format!(" Always allow {tool} "), " Deny ".to_owned()];
            for (i, (label, decision)) in labels.iter().zip(APPROVAL_CHOICES).enumerate() {
                let w = label.width() as u16;
                hits.push((Rect { x, y, width: w.min(inner.right().saturating_sub(x)), height: 1 }, Hit::Approve(decision)));
                spans.extend([Span::styled(label.clone(), theme::button(i == *choice)), Span::raw("  ")]);
                x += w + 2;
            }
            lines.push(Line::from(spans));
            f.render_widget(Paragraph::new(lines), inner);
        }
        Panel::Commands { cmds, choice } => {
            let block = frame("commands", false).title_bottom(hint("↑↓ choose · enter run · tab complete"));
            let inner = block.inner(area).inner(Margin { horizontal: 1, vertical: 0 });
            f.render_widget(block, area);
            // A window of rows that keeps the choice in view.
            let rows = inner.height as usize;
            let first = choice.saturating_sub(rows.saturating_sub(1));
            let w = cmds.iter().map(|(c, _)| c.width()).max().unwrap_or(0).max(12);
            let room = (inner.width as usize).saturating_sub(w + 3);
            let mut lines = Vec::new();
            for (row, (i, (cmd, desc))) in cmds.iter().enumerate().skip(first).take(rows).enumerate() {
                hits.push((Rect { y: inner.y + row as u16, height: 1, ..inner }, Hit::Command(i)));
                let (mark, style) = if i == *choice { ("› ", theme::bold(TEXT)) } else { ("  ", theme::fg(TEXT)) };
                let desc: String = desc.chars().take(room).collect();
                lines.push(Line::from(vec![
                    Span::styled(mark, theme::fg(ACCENT)),
                    Span::styled(format!("{cmd:<w$} "), style),
                    Span::styled(desc, theme::fg(MUTED)),
                ]));
            }
            f.render_widget(Paragraph::new(lines), inner);
        }
    }
}

/// What the approval panel shows: the command, the path, or the input as JSON.
fn command_lines(input: &Value, width: u16) -> Vec<String> {
    let field = |k: &str| input.get(k).and_then(|v| v.as_str());
    let text = match (field("command"), field("path"), field("old_string"), field("new_string"), field("content")) {
        (Some(cmd), ..) if input.get("background") == Some(&Value::Bool(true)) => format!("{cmd}  (in the background)"),
        (Some(cmd), ..) => cmd.to_owned(),
        // An edit reads best as a small diff.
        (None, Some(path), Some(old), Some(new), _) => {
            let mut t = path.to_owned();
            t.extend(old.lines().map(|l| format!("\n- {l}")));
            t.extend(new.lines().map(|l| format!("\n+ {l}")));
            t
        }
        (None, Some(path), _, _, Some(content)) => format!("{path}  ({} lines)", content.lines().count()),
        (None, Some(path), ..) => path.to_owned(),
        _ => match field("url").or(field("query")) {
            // What a fetch or a search sends out.
            Some(out) => out.to_owned(),
            None => serde_json::to_string_pretty(input).unwrap_or_default(),
        },
    };
    let max = width.saturating_sub(6) as usize;
    let mut lines: Vec<String> = text
        .lines()
        .flat_map(|l| wrap(Line::raw(l.to_owned()), max, 0))
        .map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect())
        .collect();
    if lines.len() > 8 {
        let more = lines.len() - 7;
        lines.truncate(7);
        lines.push(format!("… {more} more lines"));
    }
    lines
}
