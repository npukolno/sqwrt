//! Inline layout: transcript, an optional panel that drops in above the
//! prompt (approval, commands, help), the prompt box, and one status line.
//! Wide terminals get the side panel (see `side`) right of all but the
//! status line. Dialogs are centered popups on top (see `popup`). Every
//! clickable spot is recorded in `app.drawn.hits` for the mouse.

use std::rc::Rc;

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Margin, Rect};
use ratatui::style::Modifier;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear, Paragraph};
use serde_json::Value;
use unicode_width::UnicodeWidthStr;

use sqwrt_protocol::Mode;

use super::app::{App, Around, Cached, Choice, EntryKind, Hit, Level, Outline, Placed, RulesEdit, ToolState};
use super::keymap::{self, Place};
use super::mascot::{self, Mood, spinner};
use super::theme::{self, *};
use super::wrap::{text_of, wrap};
use super::{errors, markdown, pictures, popup, side};
use crate::front::{About, about, brief, question};
use crate::i18n::{plural, t, tr};
use sqwrt_tools::builtin::{TodoStatus, todos};

/// Lines of a failed tool's output shown without expanding.
const ERROR_PREVIEW_LINES: usize = 3;
/// Command suggestions shown at once.
const COMMAND_ROWS: usize = 8;

type Hits = Vec<(Rect, Hit)>;

/// What drops in above the prompt, as the frame found it: it is made once
/// and drawn after the transcript, which changes the app.
enum Panel {
    Find { query: String, at: usize, count: usize },
    Approval {
        tool: String,
        lines: Rc<[String]>,
        choice: usize,
        reason: Option<String>,
        /// The buttons, and the rules "always" keeps.
        choices: Vec<Choice>,
        suggested: Vec<String>,
        /// The rules being written in place of the buttons.
        editing: Option<RulesEdit>,
        /// Where its keys are looked up.
        place: Place,
    },
    Commands { cmds: Vec<(String, String)>, choice: usize },
}

pub fn draw(f: &mut Frame, app: &mut App) {
    app.drawn.width = f.area().width;
    let area = f.area().inner(Margin { horizontal: 1, vertical: 0 });
    let [main, status] = Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).areas(area);
    // The side panel stands beside the transcript and the prompt; the
    // status line keeps the full width.
    let (column, side_area) = if side::shown(app.side, app.drawn.width) {
        let [column, _, side] =
            Layout::horizontal([Constraint::Min(1), Constraint::Length(1), Constraint::Length(side::WIDTH)]).areas(main);
        (column, Some(side))
    } else {
        (main, None)
    };
    // Inside the prompt box: border, a space, `› `, text.
    let text_width = column.width.saturating_sub(6) as usize;
    // Attached pictures show above the text, with their names under them.
    let attach_row = if app.attachments.is_empty() { 0 } else { pictures::ATTACHED.height + 2 };
    let input_rows = app.input.layout(text_width).0.len().clamp(1, 8) as u16 + attach_row;
    let mut panel = panel(app, column.width);
    let panel_height = panel.as_ref().map_or(0, panel_height);

    let [transcript, panel_area, input] = Layout::vertical([
        Constraint::Min(1),
        Constraint::Length(panel_height),
        Constraint::Length(input_rows + 2),
    ])
    .areas(column);

    let mut hits = Hits::new();
    let header_seen = draw_transcript(f, app, transcript, &mut hits);
    // The search counts what it finds as the transcript is drawn.
    if let (Some(Panel::Find { at, count, .. }), Some(find)) = (&mut panel, &app.find) {
        (*at, *count) = (find.at, find.count);
    }
    // Once the header is out of view Sqwrtik shows in the side panel, or
    // small in the status line without one.
    if let Some(area) = side_area {
        side::draw(f, app, area, !header_seen, &mut hits);
    }
    let tiny = side_area.is_none() && !header_seen;
    if let Some(p) = &panel {
        draw_panel(f, p, panel_area, &mut hits);
    }
    let input_has_cursor = app.overlay.is_none() && !matches!(panel, Some(Panel::Approval { .. } | Panel::Find { .. }));
    draw_input(f, app, input, input_has_cursor, &mut hits);
    draw_status(f, app, status, tiny, &mut hits);
    // Over the transcript whatever goes on in it; a popup stays on top.
    draw_toast(f, app, Rect { height: input.y.saturating_sub(column.y), ..column });
    let popup = popup::draw(f, app, f.area(), &mut hits);
    app.drawn.hits = hits;
    app.drawn.popup = popup;
}

/// The toast, in a box at the bottom right of `area`, which it ends at.
fn draw_toast(f: &mut Frame, app: &App, area: Rect) {
    let Some(toast) = &app.toast else { return };
    let color = if toast.level == Level::Error { ERR } else { MUTED };
    let room = area.width.saturating_sub(4) as usize;
    let lines = wrap(Line::from(Span::styled(toast.text.clone(), theme::fg(if toast.level == Level::Error { ERR } else { TEXT }))), room, 0);
    let width = lines.iter().map(Line::width).max().unwrap_or(0) as u16 + 4;
    let height = lines.len() as u16 + 2;
    if room == 0 || area.height < height {
        return;
    }
    let r = Rect { x: area.right() - width, y: area.bottom() - height, width, height };
    let block = Block::bordered().border_type(BorderType::Rounded).border_style(theme::fg(color));
    f.render_widget(Clear, r);
    f.render_widget(Paragraph::new(lines).block(block.padding(ratatui::widgets::Padding::horizontal(1))), r);
}

fn panel(app: &App, width: u16) -> Option<Panel> {
    if app.overlay.is_some() {
        return None;
    }
    if let Some((tool, input)) = app.approval() {
        // The call asked about changes only with an event, and the app's
        // stamp with it.
        let lines = app.asking.get((app.stamp, width), || command_lines(input, width).into());
        let reason = app.approval_reason.clone();
        let suggested = app.asked().map(|a| a.suggested.clone()).unwrap_or_default();
        let (choices, editing, place) = (app.approval_choices(), app.approval_edit.clone(), app.approval_place());
        return Some(Panel::Approval { tool: tool.to_owned(), lines, choice: app.approval_choice, reason, choices, suggested, editing, place });
    }
    if let Some(find) = &app.find {
        return Some(Panel::Find { query: find.query.clone(), at: find.at, count: find.count });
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
    let around = arounds(&app.entries);
    for ((entry, c), around) in app.entries.iter().zip(&mut cache).zip(around) {
        let animated = matches!(
            entry.kind,
            EntryKind::Welcome | EntryKind::Tool { state: ToolState::Running, .. } | EntryKind::Thought { since: Some(_), .. }
        );
        if animated || !c.drawn || c.rev != entry.rev || c.width != width || c.expand != app.expand_tools || c.around != around {
            let (mut pictures, mut links) = (Vec::new(), Vec::new());
            let lines = entry_lines(&entry.kind, app, around, width, &mut pictures, &mut links);
            *c = Cached { drawn: true, rev: entry.rev, width, expand: app.expand_tools, around, lines, pictures, links };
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
    // The line every entry begins at, and of those the user's prompts.
    let starts: Vec<usize> = app
        .cache
        .iter()
        .zip(&gaps)
        .scan(0, |at, (c, gap)| {
            let start = *at;
            *at += c.lines.len() + usize::from(*gap);
            Some(start)
        })
        .collect();
    let prompts: Vec<(usize, usize)> =
        app.entries.iter().enumerate().filter(|(_, e)| matches!(e.kind, EntryKind::User(_))).map(|(i, _)| (starts[i], i)).collect();
    // Scrolled up, what is in view stays put while the answer grows below
    // it: the distance from the bottom grows with the lines. Wrapped anew
    // to another width, the old count says nothing.
    let before = &app.drawn.outline;
    if app.scroll > 0 && before.width == width {
        app.scroll = (app.scroll + total).saturating_sub(before.total);
    }
    app.drawn.outline = Outline { total, height, width, prompts: prompts.iter().map(|(line, _)| *line).collect() };
    // An entry asked for is brought to the top, under the line that the
    // pinned prompt may take.
    if let Some(line) = app.drawn.goto.take().and_then(|i| starts.get(i)) {
        app.scroll = total.saturating_sub(height + line.saturating_sub(1));
    }

    // The lines that have what is searched for; the current one is
    // brought to the middle when it was just moved to.
    let query = app.find.as_ref().map(|f| f.query.to_lowercase()).filter(|q| !q.is_empty());
    if let Some(find) = &mut app.find {
        let found: Vec<usize> = match &query {
            Some(q) => app
                .cache
                .iter()
                .zip(&starts)
                .flat_map(|(c, start)| c.lines.iter().enumerate().filter(|(_, l)| !finds(&text_of(l), q).is_empty()).map(move |(j, _)| start + j))
                .collect(),
            None => Vec::new(),
        };
        find.count = found.len();
        find.at = find.at.min(found.len().saturating_sub(1));
        if let Some(line) = found.get(find.at).filter(|_| std::mem::take(&mut find.jump)) {
            app.scroll = total.saturating_sub(line + height.div_ceil(2));
        }
    }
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
            // Tool cards and thoughts open and close on click.
            Some(EntryKind::Tool { .. } | EntryKind::Thought { .. }) => hits.push((row(0, area.width), Hit::Tool(*i))),
            // The mascot's rows: after the blank line, one cell in.
            Some(EntryKind::Welcome) if (1..=3).contains(j) => hits.push((row(1, mascot::WIDTH as u16), Hit::Mascot)),
            _ => {}
        }
        if let Some((_, hit)) = app.cache.get(*i).and_then(|c| c.links.iter().find(|(line, _)| line == j)) {
            hits.push((row(0, area.width), *hit));
        }
    }
    let header_seen = visible.iter().any(|(i, j, _)| {
        matches!(app.entries.get(*i).map(|e| &e.kind), Some(EntryKind::Welcome)) && (1..=3).contains(j)
    });
    // Pictures whose lines are all in view; one cut by an edge waits.
    let shown: Vec<(Rect, usize, usize)> = visible
        .iter()
        .enumerate()
        .filter_map(|(y, (i, j, _))| {
            let p = app.cache.get(*i)?.pictures.iter().find(|p| p.line == *j)?;
            let at = Rect { x: area.x + 7, y: area.y + y as u16, width: p.size.width, height: p.size.height };
            (at.bottom() <= area.bottom() && at.right() <= area.right()).then_some((at, *i, p.image))
        })
        .collect();
    f.render_widget(Paragraph::new(visible.iter().map(|(_, _, l)| borrowed(l)).collect::<Vec<_>>()), area);
    app.drawn.transcript = (area, visible.iter().map(|(i, j, _)| (*i, *j)).collect());
    for (at, entry, image) in shown {
        if let Some(EntryKind::Tool { images, .. }) = app.entries.get(entry).map(|e| &e.kind)
            && let Some(picture) = images.get(image)
        {
            app.pictures.draw(f, picture, at, false);
            hits.push((at, Hit::Picture(entry, image)));
        }
    }
    // What is searched for stands out wherever it is in view.
    if let Some(q) = &query {
        let buf = f.buffer_mut();
        for (y, (_, _, line)) in visible.iter().enumerate() {
            for (x, w) in finds(&text_of(line), q) {
                for x in x..x + w {
                    if let Some(cell) = buf.cell_mut((area.x + x, area.y + y as u16)).filter(|_| x < area.width) {
                        cell.set_style(theme::fg(ratatui::style::Color::Black).bg(ACCENT));
                    }
                }
            }
        }
    }
    // The prompt the lines in view answer stays at the top once it has
    // scrolled away, so it is plain what is being read.
    if let Some((_, entry)) = prompts.iter().rev().find(|(line, _)| *line <= top).filter(|(line, _)| *line < top)
        && let Some(EntryKind::User(text)) = app.entries.get(*entry).map(|e| &e.kind)
        && height > 2
    {
        let first = text.lines().find(|l| !l.trim().is_empty()).unwrap_or_default().trim();
        let pinned = format!(" › {:<w$}", popup::cut(first, width.saturating_sub(4)), w = width.saturating_sub(3));
        f.render_widget(Paragraph::new(Span::styled(pinned, theme::button(false))), Rect { height: 1, ..area });
    }
    // The selection is drawn reversed over whatever is there.
    if let Some(s) = app.pointer.selection.filter(|s| s.dragged) {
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

/// What each entry's card shows of the cards around it, found in one
/// pass over the entries rather than one per card.
fn arounds(entries: &[super::app::Entry]) -> Vec<Around> {
    use std::collections::HashMap;
    let mut tasks: HashMap<&str, (bool, bool)> = HashMap::new();
    let mut uses: HashMap<&str, usize> = HashMap::new();
    for e in entries {
        match &e.kind {
            EntryKind::Tool { call_id, owner: None, state, open, .. } => {
                tasks.entry(call_id).or_insert((matches!(state, ToolState::Done { .. }), *open));
            }
            EntryKind::Tool { owner: Some(task), .. } => *uses.entry(task).or_default() += 1,
            _ => {}
        }
    }
    entries
        .iter()
        .map(|e| match &e.kind {
            // A task whose card is gone counts as finished and closed.
            EntryKind::Tool { owner: Some(task), .. } => Around { task: tasks.get(task.as_str()).copied().unwrap_or((true, false)), uses: 0 },
            EntryKind::Tool { call_id, owner: None, .. } => Around { task: (false, false), uses: uses.get(call_id.as_str()).copied().unwrap_or(0) },
            _ => Around::default(),
        })
        .collect()
}

/// `line` again, with its text borrowed instead of copied.
fn borrowed<'a>(line: &'a Line) -> Line<'a> {
    Line { spans: line.spans.iter().map(|s| Span::styled(s.content.as_ref(), s.style)).collect(), ..*line }
}

/// Where `query`, in lower case, is in `row` whatever the case there: the
/// column each find begins at and how many cells it takes.
fn finds(row: &str, query: &str) -> Vec<(u16, u16)> {
    use unicode_width::UnicodeWidthChar;
    let mut found = Vec::new();
    let mut col = 0;
    for (i, c) in row.char_indices() {
        let mut rest = row[i..].chars().flat_map(char::to_lowercase);
        if query.chars().all(|q| rest.next() == Some(q)) {
            let taken = row[i..].chars().take(query.chars().count()).map(|c| c.width().unwrap_or(0)).sum::<usize>();
            found.push((col as u16, taken as u16));
        }
        col += c.width().unwrap_or(0);
    }
    found
}

/// The entry's lines; pictures it shows are put in `placed`, each over
/// as many blank lines as it is tall, and lines that answer a click in
/// `links`.
fn entry_lines(
    kind: &EntryKind,
    app: &App,
    around: Around,
    width: usize,
    placed: &mut Vec<Placed>,
    links: &mut Vec<(usize, Hit)>,
) -> Vec<Line<'static>> {
    let mut out = Vec::new();
    let count_lines = std::cell::Cell::new(0);
    let mut add = |line: Line<'static>, indent: usize| {
        let before = out.len();
        out.extend(wrap(line, width, indent));
        count_lines.set(count_lines.get() + out.len() - before);
    };

    match kind {
        EntryKind::Welcome => {
            let model = app.model.as_deref().unwrap_or(t!("no model"));
            add(Line::default(), 0);
            // The wordmark only fits next to the mascot on a wide enough terminal;
            // the version sits small at its baseline.
            let version = format!("v{}", env!("CARGO_PKG_VERSION"));
            let mark_width = 1 + mascot::WIDTH + mascot::GAP + mascot::wordmark_width();
            let show_mark = width >= mark_width;
            let show_version = width >= mark_width + 2 + version.len();
            let marks = mascot::wordmark(app.sqwrtik.tick);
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
                spans.extend(mascot::droplets(look.drops, app.sqwrtik.tick).spans);
                add(Line::from(spans), 0);
            } else {
                add(Line::default(), 0);
            }
            let model = if app.has_providers { model.to_owned() } else { t!("no provider yet — /providers").to_owned() };
            let sandbox = match &app.sandbox {
                Ok(_) => t!(" · sandboxed"),
                Err(crate::sandbox::Off::Disabled) => "",
                Err(crate::sandbox::Off::System | crate::sandbox::Off::Unsupported(_)) => t!(" · no sandbox on this system"),
            };
            add(Line::from(Span::styled(format!(" {model} · {}{sandbox}", popup::home_relative(&app.cwd)), theme::fg(MUTED))), 1);
            // Until something is asked: where the folder stands, what is
            // connected, and what was last worked on here.
            let fresh = app.title().is_none();
            let count = |n: usize, one, many| (n > 0).then(|| plural(n as u64, one, many));
            let around: Vec<String> = [
                app.branch.as_ref().map(|b| format!("{} {b}", t!("on"))),
                count(app.mcp.servers().len(), "{} MCP server", "{} MCP servers"),
                count(app.skills.len(), "{} skill", "{} skills"),
                count(app.hooks.hooks().len(), "{} hook", "{} hooks"),
            ]
            .into_iter()
            .flatten()
            .collect();
            if fresh && !around.is_empty() {
                add(Line::from(Span::styled(format!(" {}", around.join(" · ")), theme::fg(MUTED))), 1);
            }
            add(Line::from(Span::styled(t!(" /help for commands · ctrl+k goes anywhere"), theme::fg(MUTED))), 1);
            if fresh && !app.recent.is_empty() {
                add(Line::default(), 0);
                add(Line::from(Span::styled(t!(" last here"), theme::fg(MUTED))), 1);
                for (i, s) in app.recent.iter().enumerate() {
                    let when = crate::text::ago(s.modified);
                    let room = width.saturating_sub(3 + when.width() + 2);
                    let title = popup::cut(&s.title, room);
                    links.push((count_lines.get(), Hit::Recent(i)));
                    add(
                        Line::from(vec![
                            Span::styled(format!("   {title:<room$}  "), theme::fg(TEXT)),
                            Span::styled(when, theme::fg(MUTED)),
                        ]),
                        3,
                    );
                }
            }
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
        EntryKind::Thought { text, since, took, open } => {
            // While it goes on: the spinner and the seconds. After: how
            // long it took. What was thought shows when it is opened.
            let head = match (since, took) {
                (Some(at), _) => vec![
                    Span::styled(format!("   {} ", spinner(app.sqwrtik.tick)), theme::fg(ACCENT)),
                    Span::styled(t!("Thinking"), theme::bold(TEXT)),
                    Span::styled(format!("  {}", seconds(at.elapsed().as_secs())), theme::fg(MUTED)),
                ],
                (None, took) => vec![
                    Span::styled("   ✻ ", theme::fg(MUTED)),
                    Span::styled(t!("Thought"), theme::fg(MUTED)),
                    Span::styled(took.map_or(String::new(), |t| format!(" · {}", lasted(t))), theme::fg(MUTED)),
                ],
            };
            add(Line::from(head), 5);
            if *open || app.expand_tools {
                let style = theme::fg(MUTED).add_modifier(Modifier::ITALIC);
                for l in text.trim().lines() {
                    add(Line::from(vec![Span::styled("     │ ", theme::fg(MUTED)), Span::styled(l.to_owned(), style)]), 7);
                }
            }
        }
        EntryKind::Tool { owner: Some(_), tool, input, state, output, open, .. } => {
            // A finished subagent folds into its task's card.
            let (task_done, task_open) = around.task;
            if task_done && !task_open && !app.expand_tools {
                return out;
            }
            let (icon, icon_style) = tool_icon(*state, app.sqwrtik.tick);
            add(
                Line::from(vec![
                    Span::styled("     ⎿ ", theme::fg(MUTED)),
                    Span::styled(format!("{icon} "), icon_style),
                    Span::styled(tool.clone(), theme::fg(MUTED)),
                    Span::styled(told(input), theme::fg(MUTED)),
                    Span::styled(if *state == ToolState::Running { t!("  (esc to cancel)") } else { "" }, theme::fg(MUTED)),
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
        EntryKind::Tool { tool, input, state, output, open, images, .. } => {
            let expanded = app.expand_tools || *open;
            let failed = matches!(state, ToolState::Done { ok: false });
            let done = matches!(state, ToolState::Done { .. });
            let (icon, icon_style) = tool_icon(*state, app.sqwrtik.tick);
            let mut header = vec![
                Span::styled(format!("   {icon} "), icon_style),
                Span::styled(card_name(tool), if done { theme::fg(MUTED) } else { theme::bold(TEXT) }),
                Span::styled(told(input), theme::fg(MUTED)),
            ];
            // Esc stops the turn, and with it whatever is running.
            if *state == ToolState::Running {
                header.push(Span::styled(t!("  (esc to cancel)"), theme::fg(MUTED)));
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
            let uses = around.uses;
            if uses > 0 {
                header.push(Span::styled(format!("  {}", plural(uses as u64, "{} tool use", "{} tool uses")), theme::fg(MUTED)));
            } else if done && !failed && line_count > 0 && !expanded {
                header.push(Span::styled(format!("  {}", plural(line_count as u64, "{} line", "{} lines")), theme::fg(MUTED)));
            }
            add(Line::from(header), 7);
            // What it saw: a screenshot, an image it read.
            for (image, picture) in images.iter().enumerate() {
                let size = app.pictures.size(picture, pictures::CARD, false);
                if size.height > 0 && size.width as usize + 7 <= width {
                    placed.push(Placed { line: count_lines.get(), image, size });
                    (0..size.height).for_each(|_| add(Line::default(), 0));
                }
            }

            let style = theme::fg(if failed { ERR } else { MUTED });
            // A refusal that came as JSON is its one line.
            if let Some(brief) = errors::of_json(output).filter(|_| failed && !expanded) {
                add(Line::from(vec![Span::styled("     │ ", theme::fg(MUTED)), Span::styled(brief, style)]), 7);
                return out;
            }
            let shown = match (expanded, failed) {
                (true, _) => line_count,
                (false, true) => line_count.min(ERROR_PREVIEW_LINES),
                (false, false) => 0,
            };
            for l in output.lines().take(shown) {
                add(Line::from(vec![Span::styled("     │ ", theme::fg(MUTED)), Span::styled(l.to_owned(), style)]), 7);
            }
            if failed && shown < line_count {
                add(Line::from(Span::styled(format!("     │ {}", t!("… {} more", line_count - shown)), theme::fg(MUTED))), 7);
            }
        }
        EntryKind::Notice { text, level, times } => {
            let style = theme::fg(if *level == Level::Error { ERR } else { MUTED });
            // A page of JSON reads as the line that matters in it until it
            // is asked for in full.
            let brief = errors::of_json(text).filter(|_| !app.expand_tools);
            for (i, l) in brief.as_deref().unwrap_or(text).lines().enumerate() {
                let mut spans = vec![Span::styled(format!("   {l}"), style)];
                if i == 0 && *times > 1 {
                    spans.push(Span::styled(format!("  ×{times}"), theme::bold(TEXT)));
                }
                if i == 0 && brief.is_some() {
                    spans.push(Span::styled(t!("  ctrl+o for all of it"), theme::fg(MUTED)));
                }
                add(Line::from(spans), 3);
            }
        }
    }
    out
}

/// The glyph a card's state wears, and its colour.
/// A card's name: the tool's, or what the app's own cards stand for, in
/// the user's language. The app knows its cards by their English names.
fn card_name(tool: &str) -> String {
    match tool {
        "compacting context" => t!("compacting context").to_owned(),
        "context compacted" => t!("context compacted").to_owned(),
        tool => tool.to_owned(),
    }
}

fn tool_icon(state: ToolState, tick: usize) -> (&'static str, ratatui::style::Style) {
    match state {
        ToolState::AwaitingApproval => ("?", theme::fg(ACCENT)),
        ToolState::Running => (spinner(tick), theme::fg(ACCENT)),
        ToolState::Done { ok: true } => ("✓", theme::fg(MUTED)),
        ToolState::Done { ok: false } => ("✗", theme::fg(ERR)),
    }
}

/// What a call is about, set off from the tool's name; nothing for a
/// call that takes no input.
fn told(input: &Value) -> String {
    Some(brief(input)).filter(|b| !b.is_empty()).map_or(String::new(), |b| format!("  {b}"))
}

/// `3.3s`, `1m 05s`.
fn lasted(t: std::time::Duration) -> String {
    match t.as_secs() {
        0..60 => format!("{:.1}{}", t.as_secs_f64(), t!("s")),
        s => format!("{}{} {:02}{}", s / 60, t!("m"), s % 60, t!("s")),
    }
}

/// `12s`: seconds as the status line and a thought count them.
fn seconds(s: u64) -> String {
    format!("{s}{}", t!("s"))
}


// ── prompt and status ───────────────────────────────────────────────────

/// How a permission mode looks: its badge and colour. Default has no badge.
pub fn mode_style(mode: Mode) -> (&'static str, ratatui::style::Color) {
    match mode {
        Mode::Default => ("", MUTED),
        Mode::Auto => (t!("⏵ auto"), ACCENT),
        Mode::Plan => (t!("⏸ plan"), PLAN),
        Mode::Bypass => (t!("⏵⏵ bypass permissions"), ERR),
    }
}

fn draw_input(f: &mut Frame, app: &App, area: Rect, show_cursor: bool, hits: &mut Hits) {
    // The prompt's border wears the mode's colour.
    let block = Block::bordered().border_type(BorderType::Rounded).border_style(theme::fg(mode_style(app.mode).1));
    let inner = block.inner(area).inner(Margin { horizontal: 1, vertical: 0 });
    f.render_widget(block, area);

    let ready = !app.busy() && app.approval().is_none();
    let inner = if app.attachments.is_empty() {
        inner
    } else {
        // Each picture stands over its name, a line of air between them
        // and two cells between neighbours; a click on either shows it big.
        let [thumbs, _, names, rest] =
            Layout::vertical([Constraint::Length(pictures::ATTACHED.height), Constraint::Length(1), Constraint::Length(1), Constraint::Min(1)])
                .areas(inner);
        let mut spans = Vec::new();
        let mut x = names.x;
        for (i, (name, image)) in app.attachments.iter().enumerate() {
            let w = (name.width() as u16).max(pictures::ATTACHED.width).min(names.right().saturating_sub(x));
            let column = Rect { x, y: thumbs.y, width: w, height: thumbs.height + 2 };
            if w > 0 {
                app.pictures.draw(f, image, Rect { height: thumbs.height, ..column }, false);
                hits.push((column, Hit::Attachment(i)));
            }
            spans.push(Span::styled(format!("{name:<width$}  ", width = pictures::ATTACHED.width as usize), theme::fg(MUTED)));
            x += w + 2;
        }
        f.render_widget(Paragraph::new(Line::from(spans)), names);
        rest
    };
    let [gutter, text_area] = Layout::horizontal([Constraint::Length(2), Constraint::Min(1)]).areas(inner);
    f.render_widget(Paragraph::new(Span::styled("›", theme::bold(if ready { ACCENT } else { MUTED }))), gutter);

    if app.input.is_empty() {
        let hint = if app.busy() { t!("queue a follow-up") } else { t!("ask anything  ·  / for commands") };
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
    let spin = Span::styled(format!("{} ", spinner(app.sqwrtik.tick)), theme::fg(ACCENT));
    let dim = |s: String| Span::styled(s, theme::fg(MUTED));

    let left: Vec<Span> = match app.mood() {
        Mood::Asking => vec![Span::styled("● ", theme::fg(ACCENT)), dim(t!("waiting for you").into())],
        Mood::Working => vec![
            spin,
            Span::raw(match app.running_tool().unwrap_or(t!("tool")) {
                "compacting context" => t!("compacting context").to_owned(),
                tool => t!("running {}", tool),
            }),
            dim(format!(" {} · {}", seconds(elapsed), t!("esc to stop"))),
        ],
        Mood::Thinking => {
            let queued = if app.turns_pending > 1 { format!(" · {}", t!("{} queued", app.turns_pending - 1)) } else { String::new() };
            vec![spin, Span::raw(t!("thinking")), dim(format!(" {}{queued} · {}", seconds(elapsed), t!("esc to stop")))]
        }
        Mood::Idle | Mood::Happy | Mood::Sad if app.mode == Mode::Default => vec![dim(t!("/help · shift+tab mode").into())],
        Mood::Idle | Mood::Happy | Mood::Sad => vec![dim(t!("shift+tab to cycle").into())],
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
    let model = app.model.as_deref().unwrap_or(t!("no model")).to_owned();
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
        right.push(Span::styled(t!("{}% context", shown), theme::fg(if pct >= 70 { ACCENT } else { MUTED })));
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
    // The left gives way to the right: the model is always told.
    let right = Line::from(right).right_aligned();
    let room = area.width.saturating_sub(right.width() as u16 + 2);
    f.render_widget(Paragraph::new(Line::from(left)), Rect { width: room, ..area });
    f.render_widget(Paragraph::new(right), area);
}

// ── panels ──────────────────────────────────────────────────────────────

fn panel_height(panel: &Panel) -> u16 {
    let body = match panel {
        Panel::Find { .. } => 1,
        Panel::Approval { lines, reason, editing, .. } => {
            lines.len() + 2 + usize::from(reason.is_some()) + usize::from(editing.as_ref().is_some_and(|e| e.error.is_some()))
        }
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
        Panel::Find { query, at, count } => {
            let keys = keymap::hint(&[Place::Find], area.width.saturating_sub(6) as usize);
            let block = frame(t!("search the transcript"), false).title_bottom(hint(&keys));
            let inner = block.inner(area).inner(Margin { horizontal: 1, vertical: 0 });
            f.render_widget(block, area);
            let tally = match (query.is_empty(), count) {
                (true, _) => String::new(),
                (false, 0) => t!("nothing").to_owned(),
                (false, n) => format!("{}/{n}", at + 1),
            };
            f.render_widget(Paragraph::new(Line::from(vec![Span::styled("/ ", theme::fg(ACCENT)), Span::raw(query.to_string())])), inner);
            f.render_widget(Paragraph::new(Line::from(Span::styled(tally, theme::fg(MUTED))).right_aligned()), inner);
            // A query longer than the box keeps the cursor at its edge.
            let at = (2 + query.width() as u16).min(inner.width.saturating_sub(1));
            f.set_cursor_position((inner.x + at, inner.y));
        }
        Panel::Approval { tool, lines: command, choice, reason, choices, suggested, editing, place } => {
            let title = question(tool);
            let place = if editing.is_some() { Place::Edit } else { *place };
            let keys = keymap::hint(&[place], area.width.saturating_sub(6) as usize);
            let block = frame(&title, true).title_bottom(hint(&keys));
            let inner = block.inner(area).inner(Margin { horizontal: 1, vertical: 0 });
            f.render_widget(block, area);
            let mut lines: Vec<Line> = command.iter().map(|l| Line::raw(l.as_str())).collect();
            if let Some(why) = reason {
                lines.push(Line::from(Span::styled(format!("⚠ {}", tr(why)), theme::fg(ERR))));
            }
            lines.push(Line::default());
            let y = inner.y + lines.len() as u16;
            if let Some(edit) = editing {
                // The rules to keep, written over the buttons.
                let label = format!("{} ", t!("always:"));
                let room = (inner.width as usize).saturating_sub(label.width() + 1);
                let text = popup::cut_start(&edit.text, room);
                f.set_cursor_position((inner.x + (label.width() + text.width()) as u16, y));
                lines.push(Line::from(vec![Span::styled(label, theme::fg(ACCENT)), Span::raw(text)]));
                if let Some(why) = &edit.error {
                    lines.push(Line::from(Span::styled(popup::cut(why, inner.width as usize), theme::fg(ERR))));
                }
                f.render_widget(Paragraph::new(lines), inner);
                return;
            }
            // Filled buttons, the highlighted one in the accent; the keys still work.
            let label = |c: Choice, rules: &str| match c {
                Choice::Allow => format!(" {} ", t!("Allow")),
                Choice::Always => format!(" {} ", t!("Always: {}", rules)),
                Choice::Session => format!(" {} ", t!("This session")),
                Choice::Deny => format!(" {} ", t!("Deny")),
            };
            // The rules get what room the other buttons leave.
            let others: usize = choices.iter().filter(|c| **c != Choice::Always).map(|c| label(*c, "").width() + 2).sum();
            let bare = label(Choice::Always, "").width() + 2;
            let rules = popup::cut(&suggested.join(", "), (inner.width as usize).saturating_sub(others + bare).max(8));
            let mut spans = Vec::new();
            let mut x = inner.x;
            for (i, c) in choices.iter().enumerate() {
                let label = label(*c, &rules);
                let w = label.width() as u16;
                hits.push((Rect { x, y, width: w.min(inner.right().saturating_sub(x)), height: 1 }, Hit::Approve(*c)));
                spans.extend([Span::styled(label, theme::button(i == *choice)), Span::raw("  ")]);
                x += w + 2;
            }
            lines.push(Line::from(spans));
            f.render_widget(Paragraph::new(lines), inner);
        }
        Panel::Commands { cmds, choice } => {
            let keys = keymap::hint(&[Place::Commands], area.width.saturating_sub(6) as usize);
            let title = if cmds.iter().all(|(_, does)| does.is_empty()) { t!("files") } else { t!("commands") };
            let block = frame(title, false).title_bottom(hint(&keys));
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
                let desc = popup::cut(desc, room);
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
    let text = match about(input) {
        About::Command { command, background: true } => format!("{command}  {}", t!("(in the background)")),
        About::Command { command, background: false } => command.to_owned(),
        // An edit reads best as a small diff.
        About::Edit { path, old, new } => {
            let mut t = path.to_owned();
            t.extend(old.lines().map(|l| format!("\n- {l}")));
            t.extend(new.lines().map(|l| format!("\n+ {l}")));
            t
        }
        About::Write { path, content } => format!("{path}  ({})", plural(content.lines().count() as u64, "{} line", "{} lines")),
        About::Path(path) | About::Search { path: Some(path), .. } => path.to_owned(),
        // What a fetch or a search sends out.
        About::Out(out) => out.to_owned(),
        _ => serde_json::to_string_pretty(input).unwrap_or_default(),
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
        lines.push(plural(more as u64, "… {} more line", "… {} more lines"));
    }
    lines
}
