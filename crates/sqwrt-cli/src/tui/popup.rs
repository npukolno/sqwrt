//! Centered popup dialogs drawn over everything else: the model picker and
//! the provider manager. Every row and button records where it landed so
//! the mouse can use it.

use ratatui::Frame;
use ratatui::layout::{Margin, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear, Paragraph};
use sqwrt_providers::{Protocol, ProviderConfig};
use unicode_width::UnicodeWidthStr;

use super::app::{App, Hit, Overlay, Pager};
use super::dialog::{self, EffortPicker, Form, Palette, Picker, Providers, Row, View};
use super::keymap::{self, Place};
use super::mascot::spinner;
use super::theme::{self, *};
use super::{screen, tabs, wrap};
use crate::i18n::{plural, t, tr, tr_static};

const WIDTH: u16 = 72;
/// A screen of tabs is this tall whatever its tabs hold, when it fits.
const SCREEN_HEIGHT: u16 = 26;
/// The usage screen's meters take two lines each, and its grid of days eight.
const USAGE_HEIGHT: u16 = 36;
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
    if let Some(Overlay::Picture(image)) = &app.overlay {
        return Some(picture(f, app, image, area, hits));
    }
    if let Some(Overlay::Pager(p)) = &app.overlay {
        return Some(pager(f, p, area, hits));
    }
    let (title, body) = match app.overlay.as_ref()? {
        Overlay::Models(p) => (plain(t!("model")), models(p, app)),
        Overlay::Effort(p) => (plain(t!("effort")), effort(p, inner_w)),
        Overlay::Providers(d) => (title(d), providers(d, app.sqwrtik.tick, inner_w)),
        Overlay::Picture(_) | Overlay::Pager(_) => unreachable!("drawn above"),
        Overlay::Palette(p) => (plain(p.title.unwrap_or(t!("go to"))), palette(p, inner_w)),
        Overlay::Screen(s) => {
            // Border and padding, top and bottom.
            let tall = if s.kind == screen::Kind::Usage { USAGE_HEIGHT } else { SCREEN_HEIGHT };
            let height = tall.min(area.height.saturating_sub(2)).saturating_sub(4) as usize;
            s.width.set(inner_w);
            let page = tabs::page(app, s, inner_w);
            (plain(s.kind.title()), screen::body(s, &page, &tabs::counts(app, s), inner_w, height))
        }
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

/// One picture, as big as the terminal has room for, in a frame that fits it.
fn picture(f: &mut Frame, app: &App, image: &sqwrt_llm::Image, area: Rect, hits: &mut Hits) -> Rect {
    // The frame and a cell of air on each side.
    let room = ratatui::layout::Size { width: area.width.saturating_sub(8), height: area.height.saturating_sub(6) };
    let size = app.pictures.size(image, room, true);
    let (w, h) = (size.width.max(24) + 4, size.height.max(1) + 2);
    let rect = Rect { x: area.x + area.width.saturating_sub(w) / 2, y: area.y + area.height.saturating_sub(h) / 2, width: w.min(area.width), height: h.min(area.height) };
    let esc = " esc ";
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(theme::fg(MUTED))
        .title(Line::from(Span::styled(format!(" {} ", t!("picture")), theme::bold(TEXT))))
        .title(Line::from(Span::styled(esc, theme::fg(MUTED))).right_aligned());
    let inner = block.inner(rect);
    f.render_widget(Clear, rect);
    f.render_widget(block, rect);
    if size.height == 0 {
        f.render_widget(Paragraph::new(Line::from(dim(t!("this picture cannot be shown")))), inner.inner(Margin { horizontal: 1, vertical: 0 }));
    } else {
        let at = Rect { x: inner.x + inner.width.saturating_sub(size.width) / 2, width: size.width.min(inner.width), ..inner };
        app.pictures.draw(f, image, Rect { height: size.height.min(inner.height), ..at }, true);
    }
    let esc_w = esc.width() as u16;
    hits.push((Rect { x: rect.right().saturating_sub(esc_w + 1), y: rect.y, width: esc_w, height: 1 }, Hit::Close));
    rect
}

/// Text to read through, nearly as big as the terminal: a patch wears the
/// colours of one.
fn pager(f: &mut Frame, p: &Pager, area: Rect, hits: &mut Hits) -> Rect {
    let rect = area.inner(Margin { horizontal: 3.min(area.width / 8), vertical: 1 });
    let rows = rect.height.saturating_sub(2) as usize;
    p.rows.set(rows);
    // No further than leaves the last line at the bottom.
    let top = p.top.min(p.lines.len().saturating_sub(rows));
    let esc = " esc ";
    let place = format!(" {} ", t!("{}–{} of {}", top + 1, (top + rows).min(p.lines.len()), p.lines.len()));
    let width = rect.width.saturating_sub(4) as usize;
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(theme::fg(MUTED))
        .title(Line::from(Span::styled(format!(" {} ", cut(&p.title, width.saturating_sub(esc.len() + 2))), theme::bold(TEXT))))
        .title(Line::from(Span::styled(esc, theme::fg(MUTED))).right_aligned())
        .title_bottom(Line::from(dim(place)))
        .title_bottom(Line::from(dim(format!(" {} ", keymap::hint(&[Place::Pager], width.saturating_sub(24))))).right_aligned());
    let inner = block.inner(rect).inner(Margin { horizontal: 1, vertical: 0 });
    f.render_widget(Clear, rect);
    f.render_widget(block, rect);
    let lines: Vec<Line> = p
        .lines
        .iter()
        .skip(top)
        .take(rows)
        .map(|l| {
            let style = match l.as_bytes().first() {
                _ if l.starts_with("+++") || l.starts_with("---") || l.starts_with("diff ") => theme::bold(TEXT),
                Some(b'+') => theme::fg(OK),
                Some(b'-') => theme::fg(ERR),
                Some(b'@') => theme::fg(CODE),
                _ => theme::fg(TEXT),
            };
            // Tabs would draw as nothing and shift what follows.
            Line::from(Span::styled(cut(&l.replace('\t', "    "), inner.width as usize), style))
        })
        .collect();
    f.render_widget(Paragraph::new(lines), inner);
    let esc_w = esc.width() as u16;
    hits.push((Rect { x: rect.right().saturating_sub(esc_w + 1), y: rect.y, width: esc_w, height: 1 }, Hit::Close));
    rect
}

/// Popup content with its clickable spots, in content coordinates.
#[derive(Default)]
pub struct Body {
    pub lines: Vec<Line<'static>>,
    /// line, x, width, what
    pub hits: Vec<(u16, u16, u16, Hit)>,
    pub cursor: Option<(u16, u16)>,
}

impl Body {
    pub fn line(&mut self, line: Line<'static>) {
        self.lines.push(line);
    }

    /// A line that is clickable across the popup's whole width.
    pub fn row(&mut self, line: Line<'static>, hit: Hit) {
        self.hits.push((self.lines.len() as u16, 0, u16::MAX, hit));
        self.lines.push(line);
    }

    pub fn blank(&mut self) {
        self.lines.push(Line::default());
    }

    fn y(&self) -> u16 {
        self.lines.len() as u16
    }
}

pub fn marker(selected: bool) -> Span<'static> {
    Span::styled(if selected { "› " } else { "  " }, theme::fg(ACCENT))
}

pub fn item(text: impl Into<String>, selected: bool) -> Span<'static> {
    Span::styled(text.into(), if selected { theme::bold(TEXT) } else { theme::fg(TEXT) })
}

pub fn dim(text: impl Into<String>) -> Span<'static> {
    Span::styled(text.into(), theme::fg(MUTED))
}

fn short_protocol(p: Protocol) -> &'static str {
    match p {
        Protocol::OpenAi => "openai",
        Protocol::Anthropic => "anthropic",
        Protocol::Responses => "responses",
        Protocol::Google => "google",
        Protocol::Gemini => "gemini",
        Protocol::Kiro => "kiro",
        Protocol::Acp => "acp",
    }
}

// ── models ──────────────────────────────────────────────────────────────

fn models(p: &Picker, app: &App) -> Body {
    let mut b = Body::default();
    let query = if p.query.is_empty() { dim(t!("search…")) } else { Span::raw(p.query.clone()) };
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
        b.line(Line::from(dim(t!("nothing matches"))));
        return b;
    }

    let at = rows.iter().position(|(_, i)| *i == Some(p.selected)).unwrap_or(0);
    let visible = MODEL_ROWS.min(rows.len());
    // Keep the selection in view: once the list scrolls it is on the last
    // row, so the header of its group, on the row above when it is the
    // group's first item, is in view too.
    let first = at.saturating_sub(visible - 1).min(rows.len() - visible);
    for (line, i) in rows.into_iter().skip(first).take(visible) {
        match i {
            Some(i) => b.row(line, Hit::Row(i)),
            None => b.line(line),
        }
    }
    b
}

// ── palette ─────────────────────────────────────────────────────────────

/// The search box, then what it finds: the name, what is said about it,
/// and at the right edge what kind of thing it is.
fn palette(p: &Palette, width: usize) -> Body {
    let mut b = Body::default();
    let placeholder = p.placeholder.unwrap_or(t!("a command, a skill, a model, a session…"));
    let query = if p.query.is_empty() { dim(placeholder) } else { Span::raw(p.query.clone()) };
    b.line(Line::from(query));
    b.cursor = Some((p.query.width() as u16, 0));
    b.blank();
    let found = p.matches();
    if found.is_empty() {
        b.line(Line::from(dim(t!("nothing matches"))));
        return b;
    }
    let first = p.selected.saturating_sub(MODEL_ROWS - 1);
    for (i, found) in found.iter().enumerate().skip(first).take(MODEL_ROWS) {
        let sel = i == p.selected;
        let kind = tr_static(found.kind);
        let room = width.saturating_sub(2 + kind.width() + 2);
        let label = cut(&found.label, room);
        let note = cut(&found.note, room.saturating_sub(label.width() + 2));
        let pad = room.saturating_sub(label.width() + 2 + note.width()) + 2;
        b.row(Line::from(vec![marker(sel), item(label, sel), dim(format!("  {note}")), Span::raw(" ".repeat(pad)), dim(kind)]), Hit::Row(i));
    }
    b.blank();
    b.line(Line::from(dim(keymap::hint(&[Place::Picker], width))));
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
        Low => t!("quick and terse: little thinking, few tool calls"),
        Medium => t!("a balance of speed and depth for everyday work"),
        High => t!("thinks hard problems through and checks its work"),
        XHigh => t!("for long agentic runs · much more thinking, up to 32k out"),
        Max => t!("no holding back · slowest and costliest, up to 64k out"),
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
        b.line(Line::from(dim(t!("this model takes no effort setting; it thinks as it likes"))));
        b.blank();
        b.line(Line::from(dim(t!("esc close"))));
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
    let names = std::iter::once(t!("auto")).chain(p.levels.iter().map(|l| l.name()));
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
            vec![Span::styled(t!("auto"), theme::bold(TEXT)), Span::raw(t!(" · the model's own default{}; sqwrt sends nothing", default))]
        }
    };
    // A long note goes on to the next line rather than off the edge.
    for line in wrap::wrap(Line::from(note), width, 0) {
        b.line(line);
    }
    b.blank();
    // The keys give way to what is said after them.
    let kept = t!("{} · kept for this model", "").width();
    b.line(Line::from(dim(t!("{} · kept for this model", keymap::hint(&[Place::Effort], width.saturating_sub(kept))))));
    b
}

// ── shared ──────────────────────────────────────────────────────────────

/// `path` as it is shown: from `~` when it is in the home folder.
pub fn home_relative(path: &std::path::Path) -> String {
    use sqwrt_tools::platform::shown;
    match sqwrt_tools::platform::home() {
        Some(home) if path.starts_with(&home) => {
            let rest = path.strip_prefix(&home).unwrap_or(path);
            if rest.as_os_str().is_empty() { "~".into() } else { format!("~/{}", shown(rest)) }
        }
        _ => shown(path),
    }
}

/// Cut `s` to `width` cells, with an ellipsis when it did not fit. No
/// room at all is nothing, not an ellipsis that spills over. Unlike
/// `crate::text::cut`, which counts characters for what is not drawn, a
/// wide character takes two.
pub fn cut(s: &str, width: usize) -> String {
    if s.width() <= width {
        return s.to_owned();
    }
    if width == 0 {
        return String::new();
    }
    let mut out = String::new();
    let mut taken = 0;
    for c in s.chars() {
        let w = unicode_width::UnicodeWidthChar::width(c).unwrap_or(0);
        if taken + w + 1 > width {
            break;
        }
        out.push(c);
        taken += w;
    }
    out.push('…');
    out
}

/// The end of `s` that fits in `width`, after a `…` when it is longer: a
/// line being typed keeps its last characters in view.
pub fn cut_start(s: &str, width: usize) -> String {
    if s.width() <= width {
        return s.to_owned();
    }
    let mut out = Vec::new();
    let mut taken = 1;
    for c in s.chars().rev() {
        let w = unicode_width::UnicodeWidthChar::width(c).unwrap_or(0);
        if taken + w > width {
            break;
        }
        out.push(c);
        taken += w;
    }
    std::iter::once('…').chain(out.into_iter().rev()).collect()
}

// ── providers ───────────────────────────────────────────────────────────

fn title(d: &Providers) -> Vec<Span<'static>> {
    let crumb = |a: String, b: String| vec![Span::styled(format!(" {a}"), theme::fg(MUTED)), Span::styled(format!(" › {b} "), theme::bold(TEXT))];
    let providers = || t!("providers").to_owned();
    match &d.view {
        View::List => vec![Span::styled(format!(" {} ", providers()), theme::bold(TEXT))],
        View::Detail(id) => crumb(providers(), id.clone()),
        View::Catalog(_) | View::AddProvider(_, None) => crumb(providers(), t!("add").into()),
        View::AddProvider(_, Some(p)) => crumb(providers(), p.name.into()),
        View::AddKey(id, _) => crumb(id.clone(), t!("add key").into()),
        View::SignIn(s) => crumb(providers(), sign_in_as(&s.provider).into()),
        View::Risk(_) => crumb(providers(), t!("before you sign in").into()),
    }
}

/// How a sign-in provider is named in the UI.
fn sign_in_as(provider: &str) -> &'static str {
    crate::signin::name(provider)
}

/// Where a sign-in provider's plan limits are shown.
fn usage_url(provider: &str) -> &'static str {
    crate::signin::usage_url(provider)
}

fn providers(d: &Providers, tick: usize, inner_w: usize) -> Body {
    let mut b = Body::default();
    match &d.view {
        View::List => list(&mut b, d),
        View::Detail(id) => match d.provider(id) {
            Some(p) => detail(&mut b, d, p),
            None => b.line(Line::from(dim(t!("`{}` is gone", id)))),
        },
        View::Catalog(q) => catalog(&mut b, d, q),
        View::AddProvider(form, preset) => {
            let tip = match preset {
                Some(p) => {
                    b.line(Line::from(vec![Span::raw("  "), dim(p.url)]));
                    b.blank();
                    match p.key_url {
                        Some(url) => t!("get a key: {}", url),
                        None => t!("start {} first; no key needed", p.name),
                    }
                }
                None => t!("OpenAI-compatible or Anthropic · models are fetched automatically").to_owned(),
            };
            fields(&mut b, form);
            b.blank();
            footer(&mut b, d, tick, &tip);
            b.blank();
            button(&mut b, t!("connect"), t!("tab next · enter connect · esc back"));
        }
        View::AddKey(_, form) => {
            fields(&mut b, form);
            b.blank();
            footer(&mut b, d, tick, t!("the key joins the pool; requests fail over between keys"));
            b.blank();
            button(&mut b, t!("add key"), t!("tab next · enter add · esc back"));
        }
        View::SignIn(s) => sign_in(&mut b, d, s, tick, inner_w),
        View::Risk(r) => risk(&mut b, r, inner_w),
    }
    if matches!(d.view, View::List | View::Detail(_)) {
        b.blank();
        let hint = match &d.view {
            View::Detail(id) if Providers::signs_in(id) => match d.rows(id).get(d.selected) {
                Some(Row::Key(_)) => t!("enter use · s sign in again · d sign out · a add account"),
                _ => t!("enter select · a add account · esc back"),
            },
            View::Detail(id) => match d.rows(id).get(d.selected) {
                Some(Row::Strategy) => t!("enter switch · esc back"),
                Some(Row::Key(_)) => t!("d remove key · a add key · esc back"),
                _ => t!("enter select · esc back"),
            },
            _ => t!("enter open · a add · d remove"),
        };
        footer(&mut b, d, tick, hint);
    }
    b
}

/// Spinner, error, pending confirmation or a hint: one place at the bottom.
fn footer(b: &mut Body, d: &Providers, tick: usize, hint: &str) {
    if let Some(busy) = &d.busy {
        b.line(Line::from(vec![
            Span::styled(format!("{} ", spinner(tick)), theme::fg(ACCENT)),
            dim(busy.clone()),
        ]));
    } else if let Some(err) = &d.error {
        for l in tr(err).lines() {
            b.line(Line::from(Span::styled(l.to_owned(), theme::fg(ERR))));
        }
    } else if let Some(info) = &d.info {
        b.line(Line::from(Span::styled(info.clone(), theme::bold(ACCENT))));
    } else if d.confirm.is_some() {
        b.line(Line::from(Span::styled(t!("press again to remove"), theme::fg(ERR))));
    } else {
        b.line(Line::from(dim(hint.to_owned())));
    }
}

const CATALOG_ROWS: usize = 12;

fn catalog(b: &mut Body, d: &Providers, query: &str) {
    let q = if query.is_empty() { dim(t!("search…")) } else { Span::raw(query.to_owned()) };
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
                let how = match p.id {
                    "chatgpt" => t!("Continue with ChatGPT").to_owned(),
                    id if p.sign_in => t!("sign in with {}", crate::signin::name(id)),
                    _ if p.local() => t!("local, no key").to_owned(),
                    _ => t!("api key").to_owned(),
                };
                Line::from(vec![marker(sel), item(format!("{:<w$}  ", p.name), sel), dim(how)])
            }
            None => Line::from(vec![
                marker(sel),
                Span::styled(t!("+ custom URL"), if sel { theme::bold(ACCENT) } else { theme::fg(ACCENT) }),
                dim(t!("  any OpenAI-compatible or Anthropic endpoint")),
            ]),
        };
        b.row(line, Hit::Row(i));
    }
    b.blank();
    footer(b, d, 0, t!("type to search · enter pick · esc back"));
}

fn list(b: &mut Body, d: &Providers) {
    let w = d.list.iter().map(|p| p.id.width()).max().unwrap_or(0).max(8);
    for (i, p) in d.list.iter().enumerate() {
        let sel = i == d.selected;
        let local = p.accounts.iter().all(|a| d.keys.get(&(p.id.clone(), a.clone())).is_none_or(|k| k == "no key"));
        let n = p.accounts.len() as u64;
        let keys = match () {
            _ if Providers::signs_in(&p.id) => plural(n, "{} account", "{} accounts"),
            _ if local => t!("local").to_owned(),
            _ => plural(n, "{} key", "{} keys"),
        };
        let models = plural(p.models.len() as u64, "{} model", "{} models");
        let info = format!("{} · {keys} · {models}", short_protocol(p.protocol));
        b.row(Line::from(vec![marker(sel), item(format!("{:<w$}  ", p.id), sel), dim(info)]), Hit::Row(i));
    }
    let i = d.list.len();
    let sel = d.selected == i;
    b.row(Line::from(vec![marker(sel), Span::styled(t!("+ add provider"), if sel { theme::bold(ACCENT) } else { theme::fg(ACCENT) })]), Hit::Row(i));
}

fn detail(b: &mut Body, d: &Providers, p: &ProviderConfig) {
    let rows = d.rows(&p.id);
    let sel = |r: &Row| rows.get(d.selected) == Some(r);
    let field = |k: &'static str| dim(format!("{:<10}", tr_static(k)));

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
    b.line(Line::from(vec![Span::raw("  "), dim(if plan { t!("accounts · the first one is used") } else { t!("keys") })]));
    let w = p.accounts.iter().map(|a| a.width()).max().unwrap_or(0).max(8);
    for (i, row) in rows.iter().enumerate() {
        match row {
            Row::Key(label) => {
                let s = sel(row);
                let masked = d.keys.get(&(p.id.clone(), label.clone())).cloned().unwrap_or_default();
                let mut line = vec![marker(s), item(format!("{label:<w$}  "), s)];
                if plan {
                    let active = p.accounts.first() == Some(label);
                    let status = tr(masked.rsplit(" · ").next().unwrap_or_default()).into_owned();
                    let active_w = t!("● active").width().max(8) + 2;
                    line.push(if active { Span::styled(format!("{:<active_w$}", t!("● active")), theme::fg(ACCENT)) } else { dim(" ".repeat(active_w)) });
                    line.push(dim(status));
                } else {
                    line.push(dim(tr(&masked).into_owned()));
                }
                b.row(Line::from(line), Hit::Row(i));
            }
            Row::AddKey => {
                let s = sel(row);
                let label = if plan { t!("+ add account · Continue with {}", sign_in_as(&p.id)) } else { t!("+ add key").to_owned() };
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
    let refresh = t!("↻ refresh models ({})", p.models.len());
    let remove = if plan { t!("✕ sign out all") } else { t!("✕ remove provider") };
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
        Some(label) => t!("Sign {} in again with {}.", label, who),
        None => t!("Continue with {} to use your plan in sqwrt.", who),
    };
    b.line(Line::from(Span::styled(what, theme::bold(TEXT))));
    b.line(Line::from(dim(t!("Requests then use your plan; its limits apply."))));
    b.blank();
    match &s.url {
        None => b.line(Line::from(vec![Span::styled(format!("{} ", spinner(tick)), theme::fg(ACCENT)), dim(t!("starting…"))])),
        Some(_) => {
            let how = if s.opened { t!("Opened in your browser") } else { t!("Could not open a browser") };
            b.line(Line::from(vec![
                Span::styled(format!("{} ", spinner(tick)), theme::fg(ACCENT)),
                Span::raw(format!("{how} · {}", t!("waiting for you to sign in"))),
            ]));
            b.line(Line::from(vec![dim(t!("  ctrl+y copies the link · it also opens in another browser"))]));
        }
    }
    b.blank();
    if s.polls {
        // A device sign-in: the page asks for the code, and sqwrt notices by itself.
        if let Some(code) = &s.code {
            b.line(Line::from(vec![dim(t!("The page asks for this code:  ")), Span::styled(code.clone(), theme::bold(ACCENT))]));
            b.blank();
        }
        b.line(Line::from(dim(t!("Sign in on any device; this finishes by itself."))));
        b.blank();
        footer(b, d, tick, t!("esc cancels"));
    } else {
        fields(b, &s.paste);
        b.blank();
        footer(b, d, tick, t!("enter uses a pasted address · esc cancels"));
    }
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
        let value = if f.value.is_empty() { dim(tr(&f.placeholder).into_owned()) } else { Span::raw(f.shown()) };
        let label = tr_static(f.label);
        // A label longer than the column pushes its value along.
        let room = LABEL.max(label.width() + 1);
        if focused {
            b.cursor = Some((2 + room as u16 + f.shown().width() as u16, b.y()));
        }
        let label = Span::styled(format!("{label:<room$}"), if focused { theme::bold(TEXT) } else { theme::fg(MUTED) });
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
    b.line(Line::from(Span::styled(t!("!!! ACCOUNT BAN RISK !!!"), theme::bold(ERR))));
    b.blank();
    for para in dialog::risk_notice(&r.provider).unwrap_or_default().lines() {
        for line in wrap::wrap(Line::from(Span::styled(para.to_owned(), theme::fg(TEXT))), inner_w, 0) {
            b.line(line);
        }
        b.blank();
    }
    let (yes, no) = (format!(" {} ", t!("continue")), format!(" {} ", t!("cancel")));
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cut_keeps_to_the_width_with_its_ellipsis() {
        assert_eq!(cut("summarize", 20), "summarize");
        assert_eq!(cut("summarize", 5), "summ…");
        assert_eq!(cut("日本語", 4), "日…", "a wide character that does not fit stays out");
        assert_eq!(cut("summarize", 0), "", "no room is nothing");
    }
}
