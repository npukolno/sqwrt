//! Centered popup dialogs drawn over everything else: the model picker and
//! the provider manager. Every row and button records where it landed so
//! the mouse can use it.

use ratatui::Frame;
use ratatui::layout::{Margin, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear, Paragraph};
use sqwrt_providers::{Protocol, ProviderConfig};
use unicode_width::UnicodeWidthStr;

use super::app::{App, COMMANDS, Hit, Overlay};
use super::dialog::{self, EffortPicker, Form, Picker, Providers, Row, SessionPicker, View};
use super::mascot::SPINNER;
use super::theme::{self, *};
use super::wrap;

const WIDTH: u16 = 72;
const MODEL_ROWS: usize = 14;
/// Form labels are padded to this many cells.
const LABEL: usize = 7;

type Hits = Vec<(Rect, Hit)>;

/// Draws the open popup, if any, and returns where it is.
pub fn draw(f: &mut Frame, app: &App, area: Rect, hits: &mut Hits) -> Option<Rect> {
    let w = WIDTH.min(area.width.saturating_sub(4));
    // Border and padding.
    let inner_w = w.saturating_sub(6) as usize;
    let plain = |t: &str| vec![Span::styled(format!(" {t} "), theme::bold(TEXT))];
    let (title, body) = match app.overlay.as_ref()? {
        Overlay::Models(p) => (plain("model"), models(p, app)),
        Overlay::Effort(p) => (plain("effort"), effort(p, inner_w)),
        Overlay::Providers(d) => (title(d), providers(d, app.tick, inner_w)),
        Overlay::Help(sel) => (plain("help"), help(*sel)),
        Overlay::Sessions(p) => (plain("resume"), sessions(p, inner_w)),
        Overlay::Memory { selected, confirm } => (plain("memory"), memory(app, *selected, *confirm, inner_w)),
        Overlay::Trail { selected, confirm } => (plain("trail"), trail(app, *selected, *confirm, inner_w)),
        Overlay::Skills(sel) => (plain("skills"), skills(app, *sel, inner_w)),
        Overlay::Mcp(sel) => (plain("mcp"), mcp(app, *sel, inner_w)),
        Overlay::Hooks(sel) => (plain("hooks"), hooks(app, *sel, inner_w)),
        Overlay::Rewind(sel) => (plain("rewind"), rewind(app, *sel, inner_w)),
        Overlay::Agents(defs, sel) => (plain("agents"), agents(defs, *sel, inner_w)),
    };

    let h = (body.lines.len() as u16 + 4).min(area.height.saturating_sub(2));
    let rect = Rect { x: area.x + (area.width - w) / 2, y: area.y + (area.height - h) / 2, width: w, height: h };

    let esc = " esc ";
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(theme::fg(MUTED))
        .title(Line::from(title.clone()))
        .title(Line::from(Span::styled(esc, theme::fg(MUTED))).right_aligned());
    let inner = block.inner(rect).inner(Margin { horizontal: 2, vertical: 1 });
    f.render_widget(Clear, rect);
    f.render_widget(block, rect);
    f.render_widget(Paragraph::new(body.lines), inner);

    // Titles start one cell in; "providers" in a breadcrumb leads back.
    if title.len() > 1 {
        let back = title[0].content.width() as u16;
        hits.push((Rect { x: rect.x + 1, y: rect.y, width: back, height: 1 }, Hit::Back));
    }
    let esc_w = esc.width() as u16;
    hits.push((Rect { x: rect.right().saturating_sub(esc_w + 1), y: rect.y, width: esc_w, height: 1 }, Hit::Close));
    for (line, x, width, hit) in body.hits {
        if line < inner.height && x < inner.width {
            let width = width.min(inner.width - x);
            hits.push((Rect { x: inner.x + x, y: inner.y + line, width, height: 1 }, hit));
        }
    }
    if let Some((x, y)) = body.cursor
        && y < inner.height
    {
        f.set_cursor_position((inner.x + x.min(inner.width), inner.y + y));
    }
    Some(rect)
}

/// Popup content with its clickable spots, in content coordinates.
#[derive(Default)]
struct Body {
    lines: Vec<Line<'static>>,
    /// line, x, width, what
    hits: Vec<(u16, u16, u16, Hit)>,
    cursor: Option<(u16, u16)>,
}

impl Body {
    fn line(&mut self, line: Line<'static>) {
        self.lines.push(line);
    }

    /// A line that is clickable across the popup's whole width.
    fn row(&mut self, line: Line<'static>, hit: Hit) {
        self.hits.push((self.lines.len() as u16, 0, u16::MAX, hit));
        self.lines.push(line);
    }

    fn blank(&mut self) {
        self.lines.push(Line::default());
    }

    fn y(&self) -> u16 {
        self.lines.len() as u16
    }
}

fn marker(selected: bool) -> Span<'static> {
    Span::styled(if selected { "› " } else { "  " }, theme::fg(ACCENT))
}

fn item(text: impl Into<String>, selected: bool) -> Span<'static> {
    Span::styled(text.into(), if selected { theme::bold(TEXT) } else { theme::fg(TEXT) })
}

fn dim(text: impl Into<String>) -> Span<'static> {
    Span::styled(text.into(), theme::fg(MUTED))
}

fn short_protocol(p: Protocol) -> &'static str {
    match p {
        Protocol::OpenAi => "openai",
        Protocol::Anthropic => "anthropic",
        Protocol::Responses => "responses",
        Protocol::Google => "google",
    }
}

// ── models ──────────────────────────────────────────────────────────────

fn models(p: &Picker, app: &App) -> Body {
    let mut b = Body::default();
    let query = if p.query.is_empty() { dim("search…") } else { Span::raw(p.query.clone()) };
    b.line(Line::from(query));
    b.cursor = Some((p.query.width() as u16, 0));
    b.blank();

    // Rows with provider headers between groups; the item index for selectable ones.
    let mut rows: Vec<(Line<'static>, Option<usize>)> = Vec::new();
    let mut group = "";
    let items = p.filtered();
    for (i, (id, name)) in items.iter().enumerate() {
        let (provider, model) = id.split_once('/').unwrap_or(("", id));
        if provider != group {
            group = provider;
            rows.push((Line::from(Span::styled(provider.to_owned(), theme::fg(ACCENT))), None));
        }
        let sel = i == p.selected;
        let mut spans = vec![marker(sel), item(model.to_owned(), sel)];
        if let Some(name) = name.as_ref().filter(|n| n.as_str() != model) {
            spans.push(dim(format!("  {name}")));
        }
        if app.model.as_deref() == Some(id.as_str()) {
            spans.push(Span::styled("  ●", theme::fg(ACCENT)));
        }
        rows.push((Line::from(spans), Some(i)));
    }
    if rows.is_empty() {
        b.line(Line::from(dim("nothing matches")));
        return b;
    }

    let at = rows.iter().position(|(_, i)| *i == Some(p.selected)).unwrap_or(0);
    let visible = MODEL_ROWS.min(rows.len());
    // Keep the selection in view, and its group header when it is the first item.
    let mut first = at.saturating_sub(visible - 1);
    if at > 0 && first == at && rows[at - 1].1.is_none() {
        first -= 1;
    }
    let first = first.min(rows.len() - visible);
    for (line, i) in rows.into_iter().skip(first).take(visible) {
        match i {
            Some(i) => b.row(line, Hit::Row(i)),
            None => b.line(line),
        }
    }
    b
}

// ── effort ──────────────────────────────────────────────────────────────

const BAR_W: usize = 5;

/// The glyph the status line shows for a level: its bar's height.
pub fn effort_glyph(e: sqwrt_llm::Effort) -> char {
    use sqwrt_llm::Effort::*;
    match e {
        Low => '▂',
        Medium => '▄',
        High => '▆',
        XHigh => '▇',
        Max => '█',
    }
}

fn effort_note(e: sqwrt_llm::Effort) -> &'static str {
    use sqwrt_llm::Effort::*;
    match e {
        Low => "quick and terse: little thinking, few tool calls",
        Medium => "a balance of speed and depth for everyday work",
        High => "thinks hard problems through and checks its work",
        XHigh => "for long agentic runs · much more thinking, up to 32k out",
        Max => "no holding back · slowest and costliest, up to 64k out",
    }
}

/// One column per stop: `auto`, then a bar per level that grows like a
/// signal meter, lit up to the choice, its name underneath.
fn effort(p: &EffortPicker, width: usize) -> Body {
    let mut b = Body::default();
    let (provider, model) = p.model.split_once('/').unwrap_or(("", p.model.as_str()));
    b.line(Line::from(vec![Span::styled(provider.to_owned(), theme::fg(ACCENT)), dim(" / "), Span::raw(model.to_owned())]));
    b.blank();
    if p.levels.is_empty() {
        b.line(Line::from(dim("this model takes no effort setting; it thinks as it likes")));
        b.blank();
        b.line(Line::from(dim("esc close")));
        return b;
    }

    let n = p.levels.len();
    let col = (width / (n + 1)).max(BAR_W + 1);
    // Text centered in column `i`, padded to the column's width.
    let centered = |text: &str| {
        let w = text.width();
        let left = col.saturating_sub(w) / 2;
        format!("{}{text}{}", " ".repeat(left), " ".repeat(col.saturating_sub(w + left)))
    };
    let lit = |j: usize| j < p.choice;

    // Each level is half a row taller than the one before it.
    let halves = |j: usize| j + 2;
    let rows = halves(n - 1).div_ceil(2);
    let top = b.y();
    for row in 0..rows {
        let mut spans = vec![Span::raw(" ".repeat(col))];
        for j in 0..n {
            let below = (rows - 1 - row) * 2;
            let glyph = match halves(j).saturating_sub(below) {
                0 => ' ',
                1 => '▄',
                _ => '█',
            };
            let bar: String = std::iter::repeat_n(glyph, BAR_W).collect();
            spans.push(Span::styled(centered(&bar), theme::fg(if lit(j) { ACCENT } else { MUTED })));
        }
        b.line(Line::from(spans));
    }
    let names = std::iter::once("auto").chain(p.levels.iter().map(|l| l.name()));
    let mut labels = Vec::new();
    let mut marks = Vec::new();
    for (i, name) in names.enumerate() {
        let chosen = i == p.choice;
        labels.push(Span::styled(centered(name), if chosen { theme::bold(ACCENT) } else { theme::fg(TEXT) }));
        let mark = if chosen { "━".repeat(name.width() + 2) } else { String::new() };
        marks.push(Span::styled(centered(&mark), theme::fg(ACCENT)));
    }
    b.line(Line::from(labels));
    b.line(Line::from(marks));
    // A column clicks to its stop, bars and name alike.
    for line in top..b.y() {
        for i in 0..=n {
            b.hits.push((line, (i * col) as u16, col as u16, Hit::Row(i)));
        }
    }

    b.blank();
    let note = match p.effort() {
        Some(e) => vec![Span::styled(e.name(), theme::bold(TEXT)), Span::raw(format!(" · {}", effort_note(e)))],
        None => {
            let default = p.default.map_or(String::new(), |d| format!(" ({d})"));
            vec![Span::styled("auto", theme::bold(TEXT)), Span::raw(format!(" · the model's own default{default}; sqwrt sends nothing"))]
        }
    };
    b.line(Line::from(note));
    b.blank();
    b.line(Line::from(dim("← → choose · enter set · kept for this model")));
    b
}

// ── sessions ────────────────────────────────────────────────────────────

const SESSION_ROWS: usize = 12;

fn sessions(p: &SessionPicker, width: usize) -> Body {
    let mut b = Body::default();
    let query = if p.query.is_empty() { dim("search…") } else { Span::raw(p.query.clone()) };
    b.line(Line::from(query));
    b.cursor = Some((p.query.width() as u16, 0));
    b.blank();

    let items = p.filtered();
    if items.is_empty() {
        b.line(Line::from(dim("nothing matches")));
        return b;
    }
    let first = p.selected.saturating_sub(SESSION_ROWS - 1);
    for (i, s) in items.iter().enumerate().skip(first).take(SESSION_ROWS) {
        let sel = i == p.selected;
        let n = if s.prompts == 1 { "1 prompt".to_owned() } else { format!("{} prompts", s.prompts) };
        let meta = format!("{n} · {}", crate::sessions::ago(s.modified));
        // Title on the left, cut to fit; when and how long on the right.
        let room = width.saturating_sub(2 + meta.width() + 2);
        let title = cut(&s.title, room);
        let pad = room.saturating_sub(title.width()) + 2;
        b.row(Line::from(vec![marker(sel), item(title, sel), Span::raw(" ".repeat(pad)), dim(meta)]), Hit::Row(i));
    }
    b.blank();
    b.line(Line::from(dim("↑↓ choose · enter resume · esc close")));
    b
}

/// Cut `s` to `width` cells, with an ellipsis when it did not fit.
pub(super) fn cut(s: &str, width: usize) -> String {
    if s.width() <= width {
        return s.to_owned();
    }
    let mut out = String::new();
    for c in s.chars() {
        if out.width() + unicode_width::UnicodeWidthChar::width(c).unwrap_or(0) + 1 > width {
            break;
        }
        out.push(c);
    }
    out.push('…');
    out
}

// ── memory ──────────────────────────────────────────────────────────────

fn memory(app: &App, selected: usize, confirm: bool, width: usize) -> Body {
    let mut b = Body::default();
    let ctx = app.context();
    b.line(Line::from(dim("instructions")));
    let files = ctx.instruction_files();
    if files.is_empty() {
        b.line(Line::from(vec![Span::raw("  "), dim("none — add AGENTS.md, SQWRT.md or CLAUDE.md to the project")]));
    }
    let home = std::env::var("HOME").unwrap_or_default();
    for f in files {
        let shown = f.display().to_string().replacen(&home, "~", 1);
        b.line(Line::from(vec![Span::raw("  "), Span::raw(cut(&shown, width.saturating_sub(2)))]));
    }
    b.blank();
    b.line(Line::from(dim("remembered")));
    let memories = app.memories();
    if memories.is_empty() {
        b.line(Line::from(vec![Span::raw("  "), dim("nothing yet — the agent saves facts as it learns them")]));
    }
    for (i, (scope, fact)) in memories.iter().enumerate() {
        let sel = i == selected;
        let tag = format!("{:<9}", scope.name());
        let room = width.saturating_sub(2 + tag.width());
        b.row(Line::from(vec![marker(sel), dim(tag), item(cut(fact, room), sel)]), Hit::Row(i));
    }
    b.blank();
    let hint = if confirm {
        Span::styled("press d again to forget it", theme::fg(ERR))
    } else {
        dim("# fact in the prompt remembers here · ## everywhere · d forget")
    };
    b.line(Line::from(hint));
    b
}

// ── trail ───────────────────────────────────────────────────────────────

const TRAIL_ROWS: usize = 14;
const WEIGHT_W: usize = 6;

/// `weight` of `top` as a bar of eighths, so the strongest fills it.
fn weight_bar(weight: f64, top: f64) -> Vec<Span<'static>> {
    let eighths = if top > 0.0 { ((weight / top) * (WEIGHT_W * 8) as f64).round().max(1.0) as usize } else { 0 };
    let (full, part) = (eighths / 8, eighths % 8);
    let mut lit = "█".repeat(full);
    if part > 0 {
        lit.push([' ', '▏', '▎', '▍', '▌', '▋', '▊', '▉'][part]);
    }
    let rest = WEIGHT_W.saturating_sub(lit.chars().count());
    vec![Span::styled(lit, theme::fg(ACCENT)), dim("░".repeat(rest)), Span::raw(" ")]
}

/// Files, then dead ends, each with a bar for how strong it still is; the
/// line under the list tells more about the selected one.
fn trail(app: &App, selected: usize, confirm: bool, width: usize) -> Body {
    use crate::trail::{age, uses};

    let mut b = Body::default();
    let data = app.trail();
    let now = crate::trail::now();
    let files = data.files.len();
    let total = files + data.dead_ends.len();
    if total == 0 {
        b.line(Line::from(dim("nothing yet — sqwrt lays it down as the agent reads, edits and fails here")));
        b.blank();
        b.line(Line::from(dim("esc close")));
        return b;
    }
    let top = |ws: &mut dyn Iterator<Item = f64>| ws.fold(0.0, f64::max);
    let top_file = top(&mut data.files.iter().map(|f| f.weight_at(now)));
    let top_end = top(&mut data.dead_ends.iter().map(|d| d.weight_at(now)));

    let first = selected.saturating_sub(TRAIL_ROWS - 1);
    for i in first..total.min(first + TRAIL_ROWS) {
        let sel = i == selected;
        if i == first && i < files {
            b.line(Line::from(dim(format!("files · {files}"))));
        }
        if i == files {
            if i > first {
                b.blank();
            }
            b.line(Line::from(dim(format!("dead ends · {}", total - files))));
        }
        let mut spans = vec![marker(sel)];
        let (text, meta) = match data.files.get(i) {
            Some(f) => {
                spans.extend(weight_bar(f.weight_at(now), top_file));
                (f.path.clone(), uses(f))
            }
            None => {
                let d = &data.dead_ends[i - files];
                spans.extend(weight_bar(d.weight_at(now), top_end));
                spans.push(dim(format!("{:<5}", d.kind.name())));
                let times = if d.count > 1 { format!("{}× · ", d.count) } else { String::new() };
                (d.what.clone(), format!("{times}{}", age(now, d.at)))
            }
        };
        let used: usize = spans.iter().map(|s| s.content.width()).sum();
        let room = width.saturating_sub(used + meta.width() + 2);
        let text = cut(&text, room);
        let pad = room.saturating_sub(text.width()) + 2;
        spans.extend([item(text, sel), Span::raw(" ".repeat(pad)), dim(meta)]);
        b.row(Line::from(spans), Hit::Row(i));
    }

    b.blank();
    let detail = match data.files.get(selected) {
        Some(f) => format!("{} · last {}", f.path, age(now, f.at)),
        None => data.dead_ends.get(selected - files).map_or(String::new(), |d| match d.why.as_str() {
            "" => d.what.clone(),
            why => format!("→ {why}"),
        }),
    };
    b.line(Line::from(dim(cut(&detail, width))));
    let hint = if confirm {
        Span::styled("press d again to forget it", theme::fg(ERR))
    } else {
        dim("↑↓ choose · d forget · the rest fades by itself")
    };
    b.line(Line::from(hint));
    b
}

// ── skills ──────────────────────────────────────────────────────────────

const SKILL_ROWS: usize = 12;

fn skills(app: &App, selected: usize, width: usize) -> Body {
    let mut b = Body::default();
    let w = app.skills.iter().map(|s| s.name.width()).max().unwrap_or(0).min(24);
    let first = selected.saturating_sub(SKILL_ROWS - 1);
    for (i, s) in app.skills.iter().enumerate().skip(first).take(SKILL_ROWS) {
        let sel = i == selected;
        let tag = format!("  {:<8}", s.source);
        let room = width.saturating_sub(2 + w + 2 + tag.width());
        b.row(
            Line::from(vec![
                marker(sel),
                item(format!("{:<w$}  ", cut(&s.name, w)), sel),
                dim(cut(&s.description, room)),
                dim(tag),
            ]),
            Hit::Row(i),
        );
    }
    b.blank();
    b.line(Line::from(dim("enter puts /name in the prompt · the agent also loads them by itself")));
    b
}

// ── rewind ──────────────────────────────────────────────────────────────

fn rewind(app: &App, selected: usize, width: usize) -> Body {
    let mut b = Body::default();
    let first = selected.saturating_sub(SKILL_ROWS - 1);
    for (i, m) in app.marks.iter().rev().enumerate().skip(first).take(SKILL_ROWS) {
        let sel = i == selected;
        let what = match m.entry {
            Some(_) => m.text.lines().next().unwrap_or_default().trim().to_owned(),
            None => "the files as the last rewind found them".to_owned(),
        };
        let tag = if m.files { "  files" } else { "" };
        let room = width.saturating_sub(2 + tag.width());
        b.row(Line::from(vec![marker(sel), item(format!("{:<room$}", cut(&what, room)), sel), dim(tag)]), Hit::Row(i));
    }
    b.blank();
    let hint = match app.marks.iter().rev().nth(selected) {
        Some(m) if m.entry.is_none() => "enter puts the files back as they were before the rewind",
        Some(m) if m.files => "enter goes back to before it · c the conversation only · f the files only",
        _ => "enter forgets the conversation from it on · files are saved inside a git repository only",
    };
    b.line(Line::from(dim(hint)));
    b
}

// ── agents ──────────────────────────────────────────────────────────────

fn agents(defs: &[sqwrt_core::AgentDef], selected: usize, width: usize) -> Body {
    let mut b = Body::default();
    let w = defs.iter().map(|d| d.name.width()).max().unwrap_or(0).min(20);
    let first = selected.saturating_sub(SKILL_ROWS - 1);
    for (i, d) in defs.iter().enumerate().skip(first).take(SKILL_ROWS) {
        let sel = i == selected;
        let tag = format!("  {:>8}", d.source);
        let room = width.saturating_sub(2 + w + 2 + tag.width());
        b.row(
            Line::from(vec![
                marker(sel),
                item(format!("{:<w$}  ", cut(&d.name, w)), sel),
                dim(format!("{:<room$}", cut(&d.description, room))),
                dim(tag),
            ]),
            Hit::Row(i),
        );
    }
    if let Some(d) = defs.get(selected) {
        b.blank();
        let tools = d.tools.as_ref().map_or("all tools".to_owned(), |t| t.join(", "));
        let model = d.model.clone().unwrap_or_else(|| "the current model".into());
        b.line(Line::from(dim(cut(&format!("{tools} · {model}"), width))));
    }
    b.blank();
    b.line(Line::from(dim("the model starts them with its task tool · .sqwrt/agents/*.md")));
    b
}

// ── hooks ───────────────────────────────────────────────────────────────

fn hooks(app: &App, selected: usize, width: usize) -> Body {
    use crate::hooks::Scope;
    let mut b = Body::default();
    let hooks = app.hooks.hooks();
    let ew = hooks.iter().map(|h| h.event.width()).max().unwrap_or(0);
    let mw = hooks.iter().map(|h| h.matcher.width().max(1)).max().unwrap_or(1).min(16);
    let first = selected.saturating_sub(SKILL_ROWS - 1);
    for (i, h) in hooks.iter().enumerate().skip(first).take(SKILL_ROWS) {
        let sel = i == selected;
        let scope = match (h.scope, h.active) {
            (Scope::User, _) => "user",
            (Scope::Project, true) => "project",
            (Scope::Project, false) => "project · off",
        };
        let tag = format!("  {scope}");
        let matcher = if h.matcher.is_empty() { "*" } else { h.matcher.as_str() };
        let room = width.saturating_sub(2 + ew + 2 + mw + 2 + tag.width());
        let style = if h.active { theme::fg(TEXT) } else { theme::fg(MUTED) };
        b.row(
            Line::from(vec![
                marker(sel),
                if h.active { item(format!("{:<ew$}  ", h.event), sel) } else { dim(format!("{:<ew$}  ", h.event)) },
                Span::styled(format!("{:<mw$}  ", cut(matcher, mw)), theme::fg(CODE)),
                Span::styled(format!("{:<room$}", cut(&h.command, room)), style),
                dim(tag),
            ]),
            Hit::Row(i),
        );
    }
    if let Some(h) = hooks.get(selected) {
        b.blank();
        for l in super::wrap::wrap(Line::from(Span::styled(h.command.clone(), theme::fg(TEXT))), width, 0).into_iter().take(3) {
            b.line(l);
        }
        b.line(Line::from(dim(format!("timeout {}s", h.timeout.as_secs_f64()))));
    }
    for e in app.hooks.errors() {
        b.blank();
        b.line(Line::from(Span::styled(cut(&e, width), theme::fg(ERR))));
    }
    b.blank();
    if app.hooks.untrusted() {
        b.line(Line::from(vec![
            dim("project hooks run repo code, so they are off · "),
            Span::styled("t", theme::bold(ACCENT)),
            dim(" trust"),
        ]));
        b.hits.push((b.y() - 1, 0, u16::MAX, Hit::Submit));
    } else {
        b.line(Line::from(dim("from .sqwrt/settings.json and ~/.config/sqwrt/settings.json")));
    }
    b
}

// ── mcp ─────────────────────────────────────────────────────────────────

/// Lines of detail under the list: an error or the tool names.
const MCP_DETAIL: usize = 3;

fn mcp(app: &App, selected: usize, width: usize) -> Body {
    use sqwrt_mcp::Status;
    let mut b = Body::default();
    let servers = app.mcp.servers();
    let w = servers.iter().map(|s| s.name.width()).max().unwrap_or(0).min(24);
    let first = selected.saturating_sub(SKILL_ROWS - 1);
    for (i, s) in servers.iter().enumerate().skip(first).take(SKILL_ROWS) {
        let sel = i == selected;
        let (glyph, state) = match &s.status {
            Status::Connecting => (
                Span::styled(SPINNER[app.tick % SPINNER.len()], theme::fg(ACCENT)),
                dim("connecting…"),
            ),
            Status::Ready => (
                Span::styled("●", theme::fg(ACCENT)),
                dim(match s.tools.len() {
                    1 => "1 tool".to_owned(),
                    n => format!("{n} tools"),
                }),
            ),
            Status::Failed(_) => (Span::styled("✕", theme::fg(ERR)), Span::styled("failed", theme::fg(ERR))),
            Status::Untrusted => (Span::styled("○", theme::fg(MUTED)), dim("off")),
        };
        let scope = if s.origin.file_name().is_some_and(|f| f == ".mcp.json") { "project" } else { "user" };
        let tag = format!("{scope:>9}");
        let room = width.saturating_sub(2 + 2 + w + 2 + state.content.width() + tag.width());
        b.row(
            Line::from(vec![
                marker(sel),
                glyph,
                Span::raw(" "),
                item(format!("{:<w$}  ", cut(&s.name, w)), sel),
                state,
                Span::raw(" ".repeat(room)),
                dim(tag),
            ]),
            Hit::Row(i),
        );
    }

    if let Some(s) = servers.get(selected) {
        b.blank();
        let target = if s.confined { format!("sandboxed · {}", s.target) } else { s.target.clone() };
        b.line(Line::from(dim(cut(&target, width))));
        let (text, style) = match &s.status {
            Status::Failed(why) => (why.clone(), theme::fg(ERR)),
            Status::Ready if s.tools.is_empty() => ("no tools".to_owned(), theme::fg(MUTED)),
            Status::Ready => (s.tools.join(", "), theme::fg(TEXT)),
            Status::Connecting => (String::new(), theme::fg(MUTED)),
            Status::Untrusted => ("not started: it comes with the repository".to_owned(), theme::fg(MUTED)),
        };
        let mut lines = super::wrap::wrap(Line::from(Span::styled(text, style)), width, 0);
        if lines.len() > MCP_DETAIL {
            lines.truncate(MCP_DETAIL);
            lines.push(Line::from(dim("…")));
        }
        for l in lines {
            b.line(l);
        }
    }
    for e in app.mcp.config_errors() {
        b.blank();
        b.line(Line::from(Span::styled(cut(e, width), theme::fg(ERR))));
    }
    b.blank();
    if app.mcp.untrusted() {
        b.line(Line::from(vec![
            dim("project servers run repo code, so they are off · "),
            Span::styled("t", theme::bold(ACCENT)),
            dim(" trust"),
        ]));
        b.hits.push((b.y() - 1, 0, u16::MAX, Hit::Submit));
    } else {
        b.line(Line::from(dim("enter reconnects · from .mcp.json and ~/.config/sqwrt/mcp.json")));
    }
    b
}

// ── help ────────────────────────────────────────────────────────────────

const KEYS: [(&str, &str); 13] = [
    ("enter", "send"),
    ("shift+enter", "newline"),
    ("esc", "stop the agent"),
    ("ctrl+c", "clear · quit"),
    ("shift+tab", "permission mode"),
    ("ctrl+p", "switch model"),
    ("ctrl+t", "effort"),
    ("ctrl+o", "all tool output"),
    ("ctrl+b", "side panel"),
    ("↑ ↓", "history"),
    ("pgup pgdn", "scroll"),
    ("click", "open one tool"),
    ("drag", "select and copy"),
];

fn help(sel: usize) -> Body {
    let mut b = Body::default();
    b.line(Line::from(vec![Span::raw("  "), dim("commands")]));
    for (i, (cmd, desc)) in COMMANDS.iter().enumerate() {
        let s = i == sel;
        b.row(Line::from(vec![marker(s), item(format!("{cmd:<12}"), s), dim(*desc)]), Hit::Row(i));
    }
    b.blank();
    b.line(Line::from(vec![Span::raw("  "), dim("keys")]));
    // Two columns of keys.
    let half = KEYS.len().div_ceil(2);
    for r in 0..half {
        let mut spans = vec![Span::raw("  ")];
        for (k, d) in [KEYS.get(r), KEYS.get(r + half)].into_iter().flatten() {
            spans.push(Span::raw(format!("{k:<12}")));
            spans.push(dim(format!("{d:<20}")));
            spans.push(Span::raw("  "));
        }
        b.line(Line::from(spans));
    }
    b.blank();
    b.line(Line::from(dim("↑↓ choose · enter run · esc close")));
    b
}

// ── providers ───────────────────────────────────────────────────────────

fn title(d: &Providers) -> Vec<Span<'static>> {
    let crumb = |a: String, b: String| vec![Span::styled(format!(" {a}"), theme::fg(MUTED)), Span::styled(format!(" › {b} "), theme::bold(TEXT))];
    match &d.view {
        View::List => vec![Span::styled(" providers ", theme::bold(TEXT))],
        View::Detail(id) => crumb("providers".into(), id.clone()),
        View::Catalog(_) | View::AddProvider(_, None) => crumb("providers".into(), "add".into()),
        View::AddProvider(_, Some(p)) => crumb("providers".into(), p.name.into()),
        View::AddKey(id, _) => crumb(id.clone(), "add key".into()),
        View::SignIn(s) => crumb("providers".into(), sign_in_as(&s.provider).into()),
        View::Risk(_) => crumb("providers".into(), "before you sign in".into()),
    }
}

/// How a sign-in provider is named in the UI.
fn sign_in_as(provider: &str) -> &'static str {
    match provider {
        "chatgpt" => "ChatGPT",
        _ => "Google",
    }
}

/// Where a sign-in provider's plan limits are shown.
fn usage_url(provider: &str) -> &'static str {
    match provider {
        "chatgpt" => sqwrt_providers::chatgpt::USAGE_URL,
        _ => sqwrt_providers::google::USAGE_URL,
    }
}

fn providers(d: &Providers, tick: usize, inner_w: usize) -> Body {
    let mut b = Body::default();
    match &d.view {
        View::List => list(&mut b, d),
        View::Detail(id) => match d.provider(id) {
            Some(p) => detail(&mut b, d, p),
            None => b.line(Line::from(dim(format!("`{id}` is gone")))),
        },
        View::Catalog(q) => catalog(&mut b, d, q),
        View::AddProvider(form, preset) => {
            let tip = match preset {
                Some(p) => {
                    b.line(Line::from(vec![Span::raw("  "), dim(p.url)]));
                    b.blank();
                    match p.key_url {
                        Some(url) => format!("get a key: {url}"),
                        None => format!("start {} first; no key needed", p.name),
                    }
                }
                None => "OpenAI-compatible or Anthropic · models are fetched automatically".to_owned(),
            };
            fields(&mut b, form);
            b.blank();
            footer(&mut b, d, tick, &tip);
            b.blank();
            button(&mut b, "connect", "tab next · enter connect · esc back");
        }
        View::AddKey(_, form) => {
            fields(&mut b, form);
            b.blank();
            footer(&mut b, d, tick, "the key joins the pool; requests fail over between keys");
            b.blank();
            button(&mut b, "add key", "tab next · enter add · esc back");
        }
        View::SignIn(s) => sign_in(&mut b, d, s, tick, inner_w),
        View::Risk(r) => risk(&mut b, r, inner_w),
    }
    if matches!(d.view, View::List | View::Detail(_)) {
        b.blank();
        let hint = match &d.view {
            View::Detail(id) if Providers::signs_in(id) => match d.rows(id).get(d.selected) {
                Some(Row::Key(_)) => "enter use · s sign in again · d sign out · a add account",
                _ => "enter select · a add account · esc back",
            },
            View::Detail(id) => match d.rows(id).get(d.selected) {
                Some(Row::Strategy) => "enter switch · esc back",
                Some(Row::Key(_)) => "d remove key · a add key · esc back",
                _ => "enter select · esc back",
            },
            _ => "enter open · a add · d remove",
        };
        footer(&mut b, d, tick, hint);
    }
    b
}

/// Spinner, error, pending confirmation or a hint: one place at the bottom.
fn footer(b: &mut Body, d: &Providers, tick: usize, hint: &str) {
    if let Some(busy) = &d.busy {
        b.line(Line::from(vec![
            Span::styled(format!("{} ", SPINNER[tick % SPINNER.len()]), theme::fg(ACCENT)),
            dim(busy.clone()),
        ]));
    } else if let Some(err) = &d.error {
        for l in err.lines() {
            b.line(Line::from(Span::styled(l.to_owned(), theme::fg(ERR))));
        }
    } else if let Some(info) = &d.info {
        b.line(Line::from(Span::styled(info.clone(), theme::bold(ACCENT))));
    } else if d.confirm.is_some() {
        b.line(Line::from(Span::styled("press again to remove", theme::fg(ERR))));
    } else {
        b.line(Line::from(dim(hint.to_owned())));
    }
}

const CATALOG_ROWS: usize = 12;

fn catalog(b: &mut Body, d: &Providers, query: &str) {
    let q = if query.is_empty() { dim("search…") } else { Span::raw(query.to_owned()) };
    b.cursor = Some((query.width() as u16, b.y()));
    b.line(Line::from(q));
    b.blank();
    let presets = dialog::catalog(query);
    let w = presets.iter().map(|p| p.name.width()).max().unwrap_or(0).max(14);
    // The custom row is always there, after the presets.
    let total = presets.len() + 1;
    let first = d.selected.saturating_sub(CATALOG_ROWS - 1).min(total.saturating_sub(CATALOG_ROWS));
    for i in (first..total).take(CATALOG_ROWS) {
        let sel = i == d.selected;
        let line = match presets.get(i) {
            Some(p) => {
                let how = if p.sign_in {
                    match p.id {
                        "chatgpt" => "Continue with ChatGPT",
                        _ => "sign in with Google",
                    }
                } else if p.local() {
                    "local, no key"
                } else {
                    "api key"
                };
                Line::from(vec![marker(sel), item(format!("{:<w$}  ", p.name), sel), dim(how)])
            }
            None => Line::from(vec![
                marker(sel),
                Span::styled("+ custom URL", if sel { theme::bold(ACCENT) } else { theme::fg(ACCENT) }),
                dim("  any OpenAI-compatible or Anthropic endpoint"),
            ]),
        };
        b.row(line, Hit::Row(i));
    }
    b.blank();
    footer(b, d, 0, "type to search · enter pick · esc back");
}

fn list(b: &mut Body, d: &Providers) {
    let w = d.list.iter().map(|p| p.id.width()).max().unwrap_or(0).max(8);
    for (i, p) in d.list.iter().enumerate() {
        let sel = i == d.selected;
        let local = p.accounts.iter().all(|a| d.keys.get(&(p.id.clone(), a.clone())).is_none_or(|k| k == "no key"));
        let keys = match p.accounts.len() {
            1 if Providers::signs_in(&p.id) => "1 account".to_owned(),
            n if Providers::signs_in(&p.id) => format!("{n} accounts"),
            _ if local => "local".to_owned(),
            1 => "1 key".to_owned(),
            n => format!("{n} keys"),
        };
        let models = match p.models.len() {
            1 => "1 model".to_owned(),
            n => format!("{n} models"),
        };
        let info = format!("{} · {keys} · {models}", short_protocol(p.protocol));
        b.row(Line::from(vec![marker(sel), item(format!("{:<w$}  ", p.id), sel), dim(info)]), Hit::Row(i));
    }
    let i = d.list.len();
    let sel = d.selected == i;
    b.row(Line::from(vec![marker(sel), Span::styled("+ add provider", if sel { theme::bold(ACCENT) } else { theme::fg(ACCENT) })]), Hit::Row(i));
}

fn detail(b: &mut Body, d: &Providers, p: &ProviderConfig) {
    let rows = d.rows(&p.id);
    let sel = |r: &Row| rows.get(d.selected) == Some(r);
    let field = |k: &str| dim(format!("{k:<10}"));

    let plan = Providers::signs_in(&p.id);
    b.line(Line::from(vec![Span::raw("  "), field("url"), Span::raw(p.base_url.clone())]));
    b.line(Line::from(vec![Span::raw("  "), field("protocol"), Span::raw(p.protocol.to_string())]));
    if plan {
        b.line(Line::from(vec![Span::raw("  "), field("usage"), Span::raw(usage_url(&p.id))]));
    } else {
        let s = sel(&Row::Strategy);
        b.row(
            Line::from(vec![
                marker(s),
                field("strategy"),
                dim("‹ "),
                item(dialog::strategy_name(p.strategy), s),
                dim(" ›"),
            ]),
            Hit::Row(0),
        );
    }
    b.blank();
    b.line(Line::from(vec![Span::raw("  "), dim(if plan { "accounts · the first one is used" } else { "keys" })]));
    let w = p.accounts.iter().map(|a| a.width()).max().unwrap_or(0).max(8);
    for (i, row) in rows.iter().enumerate() {
        match row {
            Row::Key(label) => {
                let s = sel(row);
                let masked = d.keys.get(&(p.id.clone(), label.clone())).cloned().unwrap_or_default();
                let mut line = vec![marker(s), item(format!("{label:<w$}  "), s)];
                if plan {
                    let active = p.accounts.first() == Some(label);
                    let status = masked.rsplit(" · ").next().unwrap_or_default().to_owned();
                    line.push(if active { Span::styled("● active  ", theme::fg(ACCENT)) } else { dim("          ") });
                    line.push(dim(status));
                } else {
                    line.push(dim(masked));
                }
                b.row(Line::from(line), Hit::Row(i));
            }
            Row::AddKey => {
                let s = sel(row);
                let label = if plan { format!("+ add account · Continue with {}", sign_in_as(&p.id)) } else { "+ add key".to_owned() };
                b.row(Line::from(vec![marker(s), Span::styled(label, if s { theme::bold(ACCENT) } else { theme::fg(ACCENT) })]), Hit::Row(i));
            }
            _ => {}
        }
    }
    b.blank();

    // Two buttons on one line.
    let refresh_i = rows.iter().position(|r| *r == Row::Refresh).unwrap_or(0);
    let remove_i = rows.iter().position(|r| *r == Row::Remove).unwrap_or(0);
    let (rs, xs) = (sel(&Row::Refresh), sel(&Row::Remove));
    let refresh = format!("↻ refresh models ({})", p.models.len());
    let remove = if plan { "✕ sign out all" } else { "✕ remove provider" };
    let y = b.y();
    let gap = "    ";
    let refresh_w = 2 + refresh.width() as u16;
    b.hits.push((y, 0, refresh_w, Hit::Row(refresh_i)));
    b.hits.push((y, refresh_w + gap.len() as u16, 2 + remove.width() as u16, Hit::Row(remove_i)));
    b.line(Line::from(vec![
        marker(rs),
        item(refresh, rs),
        Span::raw(gap),
        marker(xs),
        Span::styled(remove, if xs { theme::bold(ERR) } else { theme::fg(ERR) }),
    ]));
}

fn sign_in(b: &mut Body, d: &Providers, s: &dialog::SignIn, tick: usize, inner_w: usize) {
    let who = sign_in_as(&s.provider);
    let what = match &s.again {
        Some(label) => format!("Sign {label} in again with {who}."),
        None => format!("Continue with {who} to use your plan in sqwrt."),
    };
    b.line(Line::from(Span::styled(what, theme::bold(TEXT))));
    b.line(Line::from(dim("Requests then use your plan; its limits apply.")));
    b.blank();
    match &s.url {
        None => b.line(Line::from(vec![Span::styled(format!("{} ", SPINNER[tick % SPINNER.len()]), theme::fg(ACCENT)), dim("starting…")])),
        Some(_) => {
            let how = if s.opened { "Opened in your browser" } else { "Could not open a browser" };
            b.line(Line::from(vec![
                Span::styled(format!("{} ", SPINNER[tick % SPINNER.len()]), theme::fg(ACCENT)),
                Span::raw(format!("{how} · waiting for you to sign in")),
            ]));
            b.line(Line::from(vec![dim("  ctrl+y copies the link · it also opens in another browser")]));
        }
    }
    b.blank();
    fields(b, &s.paste);
    b.blank();
    footer(b, d, tick, "enter uses a pasted address · esc cancels");
    // Last, so a short terminal clips the tail of a long link rather than the
    // controls. It is here whole so it can be selected by hand when neither
    // the clipboard nor the default browser cooperates.
    if let Some(url) = &s.url {
        b.blank();
        for line in wrap::wrap(Line::from(Span::styled(url.clone(), theme::fg(MUTED))), inner_w, 0) {
            b.line(line);
        }
    }
}

fn fields(b: &mut Body, form: &Form) {
    for (i, f) in form.fields.iter().enumerate() {
        let focused = i == form.focus;
        let value = if f.value.is_empty() { dim(f.placeholder.clone()) } else { Span::raw(f.shown()) };
        if focused {
            b.cursor = Some((2 + LABEL as u16 + f.shown().width() as u16, b.y()));
        }
        let label = Span::styled(format!("{:<LABEL$}", f.label), if focused { theme::bold(TEXT) } else { theme::fg(MUTED) });
        b.row(Line::from(vec![marker(focused), label, value]), Hit::Field(i));
    }
}

fn button(b: &mut Body, label: &str, hint: &str) {
    let text = format!("[ {label} ]");
    b.hits.push((b.y(), 0, text.width() as u16, Hit::Submit));
    b.line(Line::from(vec![Span::styled(text, theme::bold(ACCENT)), dim(format!("   {hint}"))]));
}

/// The notice a provider's sign-in has to clear first: red heading, what it
/// risks, and two buttons.
fn risk(b: &mut Body, r: &dialog::Risk, inner_w: usize) {
    b.line(Line::from(Span::styled("!!! ACCOUNT BAN RISK !!!", theme::bold(ERR))));
    b.blank();
    for para in dialog::risk_notice(&r.provider).unwrap_or_default().lines() {
        for line in wrap::wrap(Line::from(Span::styled(para.to_owned(), theme::fg(TEXT))), inner_w, 0) {
            b.line(line);
        }
        b.blank();
    }
    let (yes, no) = (" continue ", " cancel ");
    let (w1, w2) = (yes.width() as u16, no.width() as u16);
    let y = b.y();
    b.hits.push((y, 0, w1, Hit::Submit));
    b.hits.push((y, w1 + 2, w2, Hit::Back));
    b.line(Line::from(vec![
        Span::styled(yes, theme::button(r.selected == 0)),
        Span::raw("  "),
        Span::styled(no, theme::button(r.selected == 1)),
    ]));
}
