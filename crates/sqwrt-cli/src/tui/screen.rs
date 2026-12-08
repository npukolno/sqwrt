//! The one popup for everything that comes as a list: tabs across the top,
//! a filter, rows in sections, and what is known about the selected row
//! underneath. What the rows are is `tabs`' business and what their keys
//! do is `app::screens`'; this is the frame they share, so every list
//! moves, filters and scrolls the same way.

use std::cell::Cell as Scroll;
use std::rc::Rc;

use ratatui::style::Style;
use ratatui::text::{Line, Span};
use sqwrt_protocol::SessionId;
use unicode_width::UnicodeWidthStr;

use super::app::Hit;
use super::keymap::{self, Place};
use super::memo::Memo;
use super::popup::{Body, cut, dim, item, marker};
use super::theme::{self, *};
use crate::context::Scope;
use sqwrt_core::List as Rules;
use crate::i18n::{t, tr_static};
use crate::market;
use crate::sessions::{Activity, Summary};
use crate::trail::Kind as Failure;

/// A column other than the last is no wider than this.
const COLUMN_MAX: usize = 24;
/// Lines about the selected row under the list.
pub const DETAIL_LINES: usize = 3;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    /// What the agent is extended with: `/mcp`, `/skills`, `/agents`, `/hooks`.
    Extensions,
    /// What was said and learned here: `/resume`, `/rewind`, `/memory`, `/trail`.
    Past,
    /// What runs beside the conversation: `/tasks`.
    Tasks,
    /// What the plans have used, and what was done: `/usage`, `/stats`.
    Usage,
    /// What calls may do without asking, and where commands run:
    /// `/permissions`, `/sandbox`.
    Permissions,
    Help,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tab {
    Servers,
    Skills,
    Agents,
    Hooks,
    Discover,
    History,
    Memory,
    Subagents,
    Shells,
    Limits,
    Activity,
    Rules,
    Sandbox,
    Commands,
    Keys,
}

impl Kind {
    /// The popup's title, in the user's language.
    pub fn title(self) -> &'static str {
        tr_static(match self {
            Kind::Extensions => "extensions",
            Kind::Past => "resume",
            Kind::Tasks => "tasks",
            Kind::Usage => "usage",
            Kind::Permissions => "permissions",
            Kind::Help => "help",
        })
    }

    pub fn tabs(self) -> &'static [Tab] {
        match self {
            Kind::Extensions => &[Tab::Servers, Tab::Skills, Tab::Agents, Tab::Hooks, Tab::Discover],
            Kind::Past => &[Tab::History, Tab::Memory],
            Kind::Tasks => &[Tab::Subagents, Tab::Shells],
            Kind::Usage => &[Tab::Limits, Tab::Activity],
            Kind::Permissions => &[Tab::Rules, Tab::Sandbox],
            Kind::Help => &[Tab::Commands, Tab::Keys],
        }
    }
}

impl Tab {
    /// The tab's name, in the user's language.
    pub fn name(self) -> &'static str {
        tr_static(match self {
            Tab::Servers => "Servers",
            Tab::Skills => "Skills",
            Tab::Agents => "Agents",
            Tab::Hooks => "Hooks",
            Tab::Discover => "Discover",
            Tab::History => "History",
            Tab::Memory => "Memory",
            Tab::Subagents => "Subagents",
            Tab::Shells => "Shells",
            Tab::Limits => "Limits",
            Tab::Activity => "Activity",
            Tab::Rules => "Rules",
            Tab::Sandbox => "Sandbox",
            Tab::Commands => "Commands",
            Tab::Keys => "Keys",
        })
    }
}

/// What a row stands for, and so what its keys act on.
#[derive(Clone, PartialEq, Debug)]
pub enum Target {
    /// By index in `Mcp::servers()`.
    Server(usize),
    /// By index in `App::skills`.
    Skill(usize),
    /// By index in `Agents::listed()`.
    Agent(usize),
    /// By index in `HookRunner::hooks()`.
    Hook(usize),
    /// A point to go back to, by the core's name for it.
    Mark(u32),
    Session(SessionId),
    Instructions,
    Fact(Scope, String),
    File(String),
    DeadEnd(Failure, String),
    /// By index in `COMMANDS`.
    Command(usize),
    /// A key, told and nothing more.
    Key,
    /// By index in `Discover::found`.
    Found(usize),
    /// A subagent's task, by the index of its card among the entries.
    Task(usize),
    /// A background command, by its id.
    Shell(String),
    /// A signed-in account's limit: the account by index in `Plans::accounts`,
    /// and which of its limits, when it told any.
    Limit(usize, Option<usize>),
    /// A folder sessions were held in, by index in `Activity::folders`.
    Folder(usize),
    /// A model the sessions spent on, by index in `Activity::models`.
    Spend(usize),
    /// A permission rule: where it holds, its list, as it is written.
    Rule(Reach, Rules, String),
    /// A setting of the sandbox's that is on or off.
    Toggle(Toggle),
    /// One of a sandbox list's entries, as it is written.
    Entry(Paths, String),
    /// The row that adds to a sandbox list.
    AddTo(Paths),
}

/// Where a rule holds.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Reach {
    /// The project's own, under `permissions.projects`.
    Project,
    /// Every project's.
    All,
    /// What "this session only" allowed: gone with the session.
    Session,
}

/// The sandbox's switches.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Toggle {
    /// `sandbox.enabled`: commands run confined.
    Sandbox,
    /// `sandbox.network`: they may connect out.
    Network,
    /// `sandbox.mcp.enabled`: MCP servers run confined.
    Mcp,
    /// `lsp.enabled`: language servers check what is written.
    Lsp,
}

/// The sandbox's lists.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Paths {
    /// `sandbox.writable`: more places commands may write.
    Writable,
    /// `sandbox.mcp.unconfined`: servers, by name, left out of the sandbox.
    Unconfined,
    /// `sandbox.mcp.hidden`: more places MCP servers may not read.
    Hidden,
}

impl Paths {
    /// Where it is in settings.json.
    pub fn keys(self) -> &'static [&'static str] {
        match self {
            Paths::Writable => &["sandbox", "writable"],
            Paths::Unconfined => &["sandbox", "mcp", "unconfined"],
            Paths::Hidden => &["sandbox", "mcp", "hidden"],
        }
    }
}

/// A line being written on a screen, and what it is for.
#[derive(Clone, PartialEq, Debug)]
pub enum Edit {
    /// A rule, for the list and the place it goes to.
    Rule { list: Rules, reach: Reach },
    /// An entry of a sandbox list.
    Entry(Paths),
}

#[derive(Clone, PartialEq, Debug)]
pub struct Editing {
    pub edit: Edit,
    pub text: String,
    /// Why what is written cannot be kept, said under it.
    pub error: Option<String>,
}

impl Target {
    /// Where its own keys are looked up; None when it has none.
    pub fn place(&self) -> Option<Place> {
        Some(match self {
            Target::Server(_) => Place::Server,
            Target::Skill(_) => Place::Skill,
            Target::Agent(_) => Place::Agent,
            Target::Hook(_) => Place::Hook,
            Target::Mark(_) => Place::Mark,
            Target::Session(_) => Place::Session,
            Target::Fact(..) => Place::Fact,
            Target::File(_) | Target::DeadEnd(..) => Place::Trace,
            Target::Command(_) => Place::Command,
            Target::Found(_) => Place::Found,
            Target::Task(_) => Place::Task,
            Target::Shell(_) => Place::Shell,
            Target::Limit(..) => Place::Limit,
            Target::Rule(Reach::Session, ..) => return None,
            Target::Rule(..) => Place::Rule,
            Target::Toggle(_) => Place::Toggle,
            Target::Entry(..) => Place::Entry,
            Target::AddTo(_) => Place::AddTo,
            Target::Instructions | Target::Key | Target::Folder(_) | Target::Spend(_) => return None,
        })
    }
}

pub enum Cell {
    /// What the row is called: bold on the selected row.
    Name(String),
    Text(String, Style),
}

impl Cell {
    pub fn dim(text: impl Into<String>) -> Self {
        Cell::Text(text.into(), theme::fg(MUTED))
    }

    fn text(&self) -> &str {
        match self {
            Cell::Name(t) | Cell::Text(t, _) => t,
        }
    }

    fn span(&self, text: String, selected: bool) -> Span<'static> {
        match self {
            Cell::Name(_) => item(text, selected),
            Cell::Text(_, style) => Span::styled(text, *style),
        }
    }
}

pub struct Row {
    pub target: Target,
    /// Drawn as it is before the cells: a status glyph, a bar.
    pub lead: Vec<Span<'static>>,
    /// Columns, lined up within the section; the last takes the room left.
    pub cells: Vec<Cell>,
    /// Dim, at the right edge.
    pub tag: String,
    /// More lines of the same row under it, like a meter.
    pub under: Vec<Line<'static>>,
}

impl Row {
    pub fn new(target: Target, cells: Vec<Cell>) -> Self {
        Self { target, lead: Vec::new(), cells, tag: String::new(), under: Vec::new() }
    }

    pub fn under(mut self, lines: Vec<Line<'static>>) -> Self {
        self.under = lines;
        self
    }

    pub fn tag(mut self, tag: impl Into<String>) -> Self {
        self.tag = tag.into();
        self
    }

    pub fn lead(mut self, lead: Vec<Span<'static>>) -> Self {
        self.lead = lead;
        self
    }

    fn matches(&self, terms: &[String]) -> bool {
        let hay = self.cells.iter().map(Cell::text).chain([self.tag.as_str()]).collect::<Vec<_>>().join(" ").to_lowercase();
        terms.iter().all(|t| hay.contains(t.as_str()))
    }
}

pub struct Section {
    /// Empty for a list that needs no heading.
    pub title: String,
    pub rows: Vec<Row>,
    /// What to say when there is nothing in it.
    pub empty: String,
    /// The heading says how many rows it has.
    pub counted: bool,
}

impl Section {
    pub fn new(title: impl Into<String>, rows: Vec<Row>, empty: impl Into<String>) -> Self {
        Self { title: title.into(), rows, empty: empty.into(), counted: true }
    }

    /// Without the count after the heading, for rows that are parts of one thing.
    pub fn uncounted(mut self) -> Self {
        self.counted = false;
        self
    }
}

/// A tab's rows and everything drawn around them.
#[derive(Default)]
pub struct Page {
    /// Drawn above the list, the same whatever is selected.
    pub head: Vec<Line<'static>>,
    pub sections: Vec<Section>,
    /// About the selected row; no more than [`DETAIL_LINES`] are shown.
    pub detail: Vec<Line<'static>>,
    /// What is wrong with the tab as a whole, like a file that did not parse.
    pub errors: Vec<String>,
    /// Why the project's part is held back, when it is: `t` lets it in.
    pub held: Option<&'static str>,
    /// Where the rows come from, in a line.
    pub about: &'static str,
    /// Shown in place of the list: something that waits for an answer,
    /// with the place its keys are looked up in.
    pub cover: Option<(Vec<Line<'static>>, Place)>,
}

impl Page {
    /// Keep the rows that have every word of `query` in them.
    pub fn filter(&mut self, query: &str) {
        let terms: Vec<String> = query.to_lowercase().split_whitespace().map(str::to_owned).collect();
        if terms.is_empty() {
            return;
        }
        for s in &mut self.sections {
            s.rows.retain(|r| r.matches(&terms));
            // An empty section says why only when nothing was asked for.
            s.empty.clear();
        }
        self.sections.retain(|s| !s.rows.is_empty());
    }

    pub fn rows(&self) -> impl Iterator<Item = &Row> {
        self.sections.iter().flat_map(|s| &s.rows)
    }

    pub fn count(&self) -> usize {
        self.rows().count()
    }

    pub fn target(&self, i: usize) -> Option<&Target> {
        self.rows().nth(i).map(|r| &r.target)
    }
}

/// Where one tab's list is.
#[derive(Default)]
pub struct List {
    pub selected: usize,
    pub query: String,
    /// The filter is being typed into.
    pub filtering: bool,
    /// The selected row waits for a second `d` before it is forgotten.
    pub confirm: bool,
    /// The first line of the list in view, kept by the drawing.
    top: Scroll<usize>,
}

impl List {
    /// Move the selection by `by` rows within `count`.
    pub fn step(&mut self, by: isize, count: usize) {
        self.select(self.selected.saturating_add_signed(by), count);
    }

    pub fn select(&mut self, i: usize, count: usize) {
        let i = i.min(count.saturating_sub(1));
        self.confirm &= i == self.selected;
        self.selected = i;
    }

    /// The query changed: what was selected may be gone.
    pub fn refilter(&mut self) {
        (self.selected, self.confirm) = (0, false);
        self.top.set(0);
    }
}

pub struct Screen {
    pub kind: Kind,
    pub tab: usize,
    lists: Vec<List>,
    /// This folder's saved sessions, as they were when the screen opened.
    pub sessions: Vec<Summary>,
    pub discover: Discover,
    /// What was done in every folder; None while it is counted.
    pub activity: Option<Activity>,
    /// The current tab's page as last built, for the frames and keys that
    /// ask for it until something it is made from changes.
    pub page: Memo<PageKey, Rc<Page>>,
    /// The width the popup last drew the page at, so that keys ask for the
    /// page that is on screen.
    pub width: Scroll<usize>,
    /// A line being written in place of the filter: a rule, a folder.
    pub editing: Option<Box<Editing>>,
}

/// All that a page is made from beside what the app holds, which
/// [`App::stamp`](super::app::App) stands for.
#[derive(PartialEq)]
pub struct PageKey {
    pub tab: usize,
    pub query: String,
    pub selected: usize,
    pub width: usize,
    pub stamp: u64,
    /// For a tab that shows what goes on without the app hearing of it
    /// (servers connecting, commands ending) and spinners: the frame.
    pub tick: Option<usize>,
}

/// Something a catalog has.
#[derive(Clone, PartialEq, Debug)]
pub enum Found {
    Skill(market::skills::Listed),
    Server(market::servers::Listed),
}

/// What installing one of them comes to.
pub enum Offer {
    Skills(market::skills::Offer),
    Server(market::servers::Offer),
}

/// One found thing, looked at before it is installed.
pub enum Looking {
    /// Being fetched; what to say meanwhile.
    Fetching(String),
    At(Offer),
    Failed(String),
}

/// The Discover tab: what the catalogs answered, and what is being looked at.
#[derive(Default)]
pub struct Discover {
    pub found: Vec<Found>,
    /// What the catalogs are being asked for right now.
    pub asking: Option<String>,
    /// What they were last asked for and answered.
    pub asked: Option<String>,
    /// What a catalog said instead of answering.
    pub errors: Vec<String>,
    pub looking: Option<Looking>,
}

impl Screen {
    pub fn new(kind: Kind, tab: Tab) -> Self {
        let tabs = kind.tabs();
        Self {
            kind,
            tab: tabs.iter().position(|t| *t == tab).unwrap_or(0),
            lists: tabs.iter().map(|_| List::default()).collect(),
            sessions: Vec::new(),
            discover: Discover::default(),
            activity: None,
            page: Memo::default(),
            width: Scroll::default(),
            editing: None,
        }
        .arrived()
    }

    /// Discover with nothing found yet starts in its search box.
    fn arrived(mut self) -> Self {
        self.arrive();
        self
    }

    fn arrive(&mut self) {
        if self.current() == Tab::Discover && self.discover.found.is_empty() && self.discover.asking.is_none() {
            self.list_mut().filtering = true;
        }
    }

    pub fn current(&self) -> Tab {
        self.kind.tabs()[self.tab]
    }

    pub fn list(&self) -> &List {
        &self.lists[self.tab]
    }

    pub fn list_mut(&mut self) -> &mut List {
        &mut self.lists[self.tab]
    }

    pub fn go(&mut self, tab: usize) {
        if tab < self.lists.len() {
            self.list_mut().confirm = false;
            self.tab = tab;
            self.arrive();
        }
    }

    /// The next tab, or the one before, around the ends.
    pub fn turn(&mut self, by: isize) {
        let n = self.lists.len() as isize;
        self.go((self.tab as isize + by).rem_euclid(n) as usize);
    }

    /// The places the next key is looked up in, the row's own first.
    pub fn places(&self, target: Option<&Target>) -> Vec<Place> {
        match self.editing.as_ref().map(|e| &e.edit) {
            Some(Edit::Rule { .. }) => return vec![Place::EditRule, Place::Edit],
            Some(Edit::Entry(_)) => return vec![Place::Edit],
            None => {}
        }
        if self.current() == Tab::Discover && self.discover.looking.is_some() {
            return vec![Place::Offer];
        }
        if self.list().filtering {
            return if self.current() == Tab::Discover { vec![Place::Search, Place::Filter] } else { vec![Place::Filter] };
        }
        let tab = (self.current() == Tab::Rules).then_some(Place::Rules);
        target.and_then(Target::place).into_iter().chain(tab).chain([Place::List]).collect()
    }
}

/// The screen's lines, `height` of them whatever the tab holds, so the
/// popup keeps its size from tab to tab.
pub fn body(s: &Screen, page: &Page, counts: &[Option<usize>], width: usize, height: usize) -> Body {
    let mut b = Body::default();
    let list = s.list();

    let tabs: Vec<(&str, String)> = s
        .kind
        .tabs()
        .iter()
        .enumerate()
        .map(|(i, tab)| (tab.name(), counts.get(i).copied().flatten().map_or(String::new(), |n| format!(" {n}"))))
        .collect();
    // As far apart as the width lets them be.
    let taken: usize = tabs.iter().map(|(name, count)| name.width() + count.width()).sum();
    let gap = (1..=3).rev().find(|gap| taken + gap * (tabs.len() - 1) <= width).unwrap_or(1);
    let mut bar = Vec::new();
    let mut x = 0;
    for (i, (name, count)) in tabs.into_iter().enumerate() {
        let w = (name.width() + count.width()) as u16;
        b.hits.push((0, x, w, Hit::Tab(i)));
        let style = if i == s.tab { theme::bold(ACCENT) } else { theme::fg(TEXT) };
        bar.extend([Span::styled(name, style), dim(count), Span::raw(" ".repeat(gap))]);
        x += w + gap as u16;
    }
    b.line(Line::from(bar));

    if let Some(e) = &s.editing {
        // What is written takes the filter's line, and why it cannot be
        // kept the line under it.
        let label = format!("{} › ", super::permissions::editing_label(&e.edit));
        let room = width.saturating_sub(label.width() + 1);
        let text = super::popup::cut_start(&e.text, room);
        b.cursor = Some(((label.width() + text.width()) as u16, 1));
        b.line(Line::from(vec![Span::styled(label, theme::fg(ACCENT)), Span::raw(text)]));
        match &e.error {
            Some(why) => b.line(Line::from(Span::styled(cut(why, width), theme::fg(ERR)))),
            None => b.blank(),
        }
    } else if list.filtering {
        b.cursor = Some((2 + list.query.width() as u16, 1));
        b.line(Line::from(vec![Span::styled("/ ", theme::fg(ACCENT)), Span::raw(list.query.clone())]));
    } else if list.query.is_empty() {
        b.blank();
    } else {
        b.line(Line::from(vec![dim("/ "), Span::raw(list.query.clone())]));
    }
    if s.editing.is_none() {
        b.blank();
    }

    if let Some((lines, place)) = &page.cover {
        let room = height.saturating_sub(b.lines.len() + 2);
        for l in lines.iter().take(room) {
            b.line(l.clone());
        }
        for _ in lines.len().min(room)..room {
            b.blank();
        }
        b.blank();
        b.line(Line::from(dim(keymap::hint(&[*place], width))));
        return b;
    }

    for l in &page.head {
        b.line(l.clone());
    }
    if !page.head.is_empty() {
        b.blank();
    }

    // What goes under the list, so the list knows the room it has.
    let mut foot: Vec<(Line<'static>, Option<Hit>)> = Vec::new();
    for l in page.detail.iter().take(DETAIL_LINES) {
        foot.push((l.clone(), None));
    }
    for e in &page.errors {
        foot.push((Line::from(Span::styled(cut(e, width), theme::fg(ERR))), None));
    }
    if let Some(why) = page.held {
        let offer = Line::from(vec![dim(format!("{why} · ")), Span::styled("t", theme::bold(ACCENT)), dim(format!(" {}", t!("trust")))]);
        foot.push((offer, Some(Hit::Submit)));
    }
    if !foot.is_empty() {
        foot.push((Line::default(), None));
    }
    let selected = page.target(list.selected);
    let hint = if list.confirm {
        let again = if s.kind == Kind::Permissions { t!("press d again to delete it") } else { t!("press d again to forget it") };
        Span::styled(again, theme::fg(ERR))
    } else {
        dim(keymap::hint(&s.places(selected), width))
    };
    if !page.about.is_empty() && !list.confirm {
        foot.push((Line::from(dim(cut(page.about, width))), None));
    }
    foot.push((Line::from(hint), None));

    let room = height.saturating_sub(b.lines.len() + foot.len() + 1).max(1);
    let lines = list_lines(page, list.selected, width);
    // Scroll no further than keeps the selected row, and the heading of a
    // section's first row, in view.
    let at = lines.iter().position(|(_, row)| *row == Some(list.selected)).unwrap_or(0);
    // A row of more than one line is in view whole.
    let end = lines.iter().rposition(|(_, row)| *row == Some(list.selected)).unwrap_or(at);
    let from = if at > 0 && lines[at - 1].1.is_none() { at - 1 } else { at };
    let mut top = list.top.get().min(from).min(lines.len().saturating_sub(room));
    if end >= top + room {
        top = (end + 1 - room).min(at);
    }
    // Nor does one start in the middle of a row.
    while top > 0 && top < at && lines[top].1.is_some() && lines[top].1 == lines[top - 1].1 {
        top += 1;
    }
    list.top.set(top);
    let shown = lines.len().min(top + room) - top;
    // Rows out of view are counted on the blank lines around the list.
    let hidden = |part: &[(Line<'static>, Option<usize>)]| {
        let mut rows: Vec<usize> = part.iter().filter_map(|(_, row)| *row).collect();
        rows.dedup();
        rows.len()
    };
    let (above, below) = (hidden(&lines[..top]), hidden(&lines[top + shown..]));
    if above > 0 {
        *b.lines.last_mut().expect("the blank line") = Line::from(dim(format!("  {}", t!("↑ {} more", above))));
    }
    for (line, row) in lines.into_iter().skip(top).take(room) {
        match row {
            Some(i) => b.row(line, Hit::Row(i)),
            None => b.line(line),
        }
    }
    for _ in shown..room {
        b.blank();
    }
    b.line(Line::from(dim(if below > 0 { format!("  {}", t!("↓ {} more", below)) } else { String::new() })));
    for (line, hit) in foot {
        match hit {
            Some(hit) => b.row(line, hit),
            None => b.line(line),
        }
    }
    b
}

/// The list in full: headings, rows with their index, blanks between
/// sections.
fn list_lines(page: &Page, selected: usize, width: usize) -> Vec<(Line<'static>, Option<usize>)> {
    let mut out = Vec::new();
    let mut i = 0;
    if page.sections.is_empty() {
        out.push((Line::from(dim(t!("nothing matches"))), None));
    }
    for (n, s) in page.sections.iter().enumerate() {
        if n > 0 {
            out.push((Line::default(), None));
        }
        if !s.title.is_empty() {
            let count = if s.rows.is_empty() || !s.counted { String::new() } else { format!(" · {}", s.rows.len()) };
            out.push((Line::from(dim(format!("{}{count}", s.title))), None));
        }
        if s.rows.is_empty() && !s.empty.is_empty() {
            let indent = if s.title.is_empty() { 0 } else { 2 };
            for l in super::wrap::wrap(Line::from(dim(s.empty.clone())), width.saturating_sub(indent), 0) {
                let mut spans = vec![Span::raw(" ".repeat(indent))];
                spans.extend(l.spans);
                out.push((Line::from(spans), None));
            }
        }
        // Columns before the last are as wide as their widest cell.
        let columns = s.rows.iter().map(|r| r.cells.len().saturating_sub(1)).max().unwrap_or(0);
        let widths: Vec<usize> = (0..columns)
            .map(|c| s.rows.iter().filter_map(|r| r.cells.get(c).filter(|_| c + 1 < r.cells.len())).map(|c| c.text().width()).max().unwrap_or(0).min(COLUMN_MAX))
            .collect();
        for r in &s.rows {
            let sel = i == selected;
            let mut spans = vec![marker(sel)];
            spans.extend(r.lead.iter().cloned());
            let last = r.cells.len().saturating_sub(1);
            for (c, cell) in r.cells.iter().enumerate().take(last) {
                let w = widths[c];
                spans.push(cell.span(format!("{:<w$}  ", cut(cell.text(), w)), sel));
            }
            let used: usize = spans.iter().map(|s| s.content.width()).sum();
            let tag = if r.tag.is_empty() { 0 } else { r.tag.width() + 2 };
            let room = width.saturating_sub(used + tag);
            if let Some(cell) = r.cells.get(last) {
                spans.push(cell.span(format!("{:<room$}", cut(cell.text(), room)), sel));
            }
            if tag > 0 {
                spans.push(dim(format!("  {}", r.tag)));
            }
            out.push((Line::from(spans), Some(i)));
            out.extend(r.under.iter().map(|l| (l.clone(), Some(i))));
            i += 1;
        }
    }
    out
}
