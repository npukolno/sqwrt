//! What each tab of a [`Screen`] lists, and what it says about the
//! selected row.

use std::rc::Rc;

use ratatui::text::{Line, Span};
use sqwrt_mcp::Status;
use unicode_width::UnicodeWidthStr;

use super::app::{App, COMMANDS, EntryKind, ToolState};
use super::keymap::{self, Place};
use super::mascot::spinner;
use super::popup::{cut, dim, home_relative};
use super::screen::{Cell, DETAIL_LINES, Found, Looking, Offer, Page, PageKey, Row, Screen, Section, Tab, Target};
use super::theme::{self, *};
use super::permissions;
use super::usage;
use super::wrap::wrap;
use crate::hooks::Scope as HookScope;
use crate::i18n::{plural, t, tr, tr_static};
use crate::trail::{age, uses};

/// The current tab's page: its rows, filtered, and the selected one's
/// details. It is built again only when something it is made from changed:
/// the tab, the filter, the selection, the width, or the app (its stamp);
/// some tabs every frame.
pub fn page(app: &App, s: &Screen, width: usize) -> Rc<Page> {
    let list = s.list();
    let key = PageKey {
        tab: s.tab,
        query: list.query.clone(),
        selected: list.selected,
        width,
        stamp: app.stamp,
        tick: live(s.current()).then_some(app.sqwrtik.tick),
    };
    s.page.get(key, || Rc::new(build(app, s, width)))
}

/// Whether a tab shows what changes without the app hearing of it, or a
/// spinner: its page is built anew every frame. Its rows are in memory.
fn live(tab: Tab) -> bool {
    matches!(tab, Tab::Servers | Tab::Subagents | Tab::Shells | Tab::Limits)
}

fn build(app: &App, s: &Screen, width: usize) -> Page {
    let mut page = match s.current() {
        Tab::Servers => servers(app),
        Tab::Skills => skills(app),
        Tab::Agents => agents(app),
        Tab::Hooks => hooks(app),
        Tab::Discover => discover(s, width),
        Tab::History => history(app, s),
        Tab::Memory => memory(app),
        Tab::Subagents => subagents(app),
        Tab::Shells => shells(app),
        Tab::Limits => usage::limits(app, width),
        Tab::Activity => usage::activity(s, width),
        Tab::Rules => permissions::rules(app),
        Tab::Sandbox => permissions::sandbox(app, width),
        Tab::Commands => commands(),
        Tab::Keys => keys(),
    };
    // Discover's query is what the catalogs are asked, not a filter.
    if s.current() != Tab::Discover {
        page.filter(&s.list().query);
    }
    if let Some(target) = page.target(s.list().selected).cloned() {
        page.detail = detail(app, s, &target, width);
    }
    page
}

/// How many rows each tab has, for those that can tell without reading files.
pub fn counts(app: &App, s: &Screen) -> Vec<Option<usize>> {
    s.kind
        .tabs()
        .iter()
        .map(|tab| match tab {
            Tab::Servers => Some(app.mcp.servers().len()),
            Tab::Skills => Some(app.skills.len()),
            Tab::Agents => Some(app.agents.listed().count()),
            Tab::Hooks => Some(app.hooks.hooks().len()),
            Tab::Subagents => Some(tasks(app).count()),
            Tab::Shells => Some(app.shells().len()),
            Tab::Limits => Some(app.plans.accounts.len()),
            Tab::Discover | Tab::History | Tab::Memory | Tab::Activity | Tab::Rules | Tab::Sandbox | Tab::Commands | Tab::Keys => None,
        })
        .collect()
}

fn one(rows: Vec<Row>, empty: &'static str) -> Vec<Section> {
    vec![Section::new("", rows, empty)]
}

fn servers(app: &App) -> Page {
    let rows = app
        .mcp
        .servers()
        .iter()
        .enumerate()
        .map(|(i, s)| {
            let (glyph, state) = match &s.status {
                Status::Connecting => (Span::styled(spinner(app.sqwrtik.tick), theme::fg(ACCENT)), Cell::dim(t!("connecting…"))),
                Status::Ready => (Span::styled("●", theme::fg(ACCENT)), Cell::dim(plural(s.tools.len() as u64, "{} tool", "{} tools"))),
                Status::Failed(_) => (Span::styled("✕", theme::fg(ERR)), Cell::Text(t!("failed").into(), theme::fg(ERR))),
                Status::Untrusted => (Span::styled("○", theme::fg(MUTED)), Cell::dim(t!("off"))),
                Status::Off => (Span::styled("○", theme::fg(MUTED)), Cell::dim(t!("turned off"))),
            };
            // Whose list it is from: the project's, sqwrt's own, another tool's.
            Row::new(Target::Server(i), vec![Cell::Name(s.name.clone()), state]).lead(vec![glyph, Span::raw(" ")]).tag(tr_static(sqwrt_mcp::config::owner(&s.origin)))
        })
        .collect();
    Page {
        sections: one(rows, t!("no MCP servers — add them to .mcp.json or ~/.config/sqwrt/mcp.json")),
        errors: app.mcp.config_errors().iter().map(|e| tr(e).into_owned()).collect(),
        held: app.mcp.untrusted().then_some(t!("project servers run repo code, so they are off")),
        about: t!("from .mcp.json, sqwrt's mcp.json and your other tools' lists"),
        ..Default::default()
    }
}

fn skills(app: &App) -> Page {
    let rows = app
        .skills
        .iter()
        .enumerate()
        .map(|(i, s)| Row::new(Target::Skill(i), vec![Cell::Name(s.name.clone()), Cell::dim(s.description.clone())]).tag(tr_static(s.source)))
        .collect();
    Page {
        sections: one(rows, t!("no skills — add folders with a SKILL.md to .sqwrt/skills or ~/.config/sqwrt/skills")),
        about: t!("the agent also loads them by itself"),
        ..Default::default()
    }
}

fn agents(app: &App) -> Page {
    let rows = app
        .agents
        .listed()
        .enumerate()
        .map(|(i, (d, on))| {
            let name = if on { Cell::Name(d.name.clone()) } else { Cell::dim(d.name.clone()) };
            let tag = if on { tr_static(d.source).to_owned() } else { format!("{} · {}", tr_static(d.source), t!("off")) };
            Row::new(Target::Agent(i), vec![name, Cell::dim(d.description.clone())]).tag(tag)
        })
        .collect();
    Page {
        sections: one(rows, t!("no subagents — add them as .sqwrt/agents/*.md")),
        held: app.agents.untrusted().then_some(t!("project agents come with the repo, so they are off")),
        about: t!("the model starts them with its task tool · .sqwrt/agents/*.md"),
        ..Default::default()
    }
}

fn hooks(app: &App) -> Page {
    let rows = app
        .hooks
        .hooks()
        .iter()
        .enumerate()
        .map(|(i, h)| {
            let scope = match (h.scope, h.active) {
                (HookScope::User, _) => t!("user"),
                (HookScope::Project, true) => t!("project"),
                (HookScope::Project, false) => t!("project · off"),
            };
            let event = if h.active { Cell::Name(h.event.clone()) } else { Cell::dim(h.event.clone()) };
            let matcher = if h.matcher.is_empty() { "*" } else { h.matcher.as_str() };
            let command = Cell::Text(h.command.clone(), theme::fg(if h.active { TEXT } else { MUTED }));
            Row::new(Target::Hook(i), vec![event, Cell::Text(matcher.to_owned(), theme::fg(CODE)), command]).tag(scope)
        })
        .collect();
    Page {
        sections: one(rows, t!("no hooks — add them to .sqwrt/settings.json or ~/.config/sqwrt/settings.json")),
        errors: app.hooks.errors().iter().map(|e| tr(e).into_owned()).collect(),
        held: app.hooks.untrusted().then_some(t!("project hooks run repo code, so they are off")),
        about: t!("from .sqwrt/settings.json and ~/.config/sqwrt/settings.json"),
        ..Default::default()
    }
}

/// What the catalogs answered, or what is being looked at before it is
/// installed.
fn discover(s: &Screen, width: usize) -> Page {
    let d = &s.discover;
    let about = t!("nothing is installed before you have seen it");
    if let Some(looking) = &d.looking {
        // A line that wraps goes on under its own beginning.
        let plain = |text: &str, style| wrap(Line::from(Span::styled(text.to_owned(), style)), width, text.len() - text.trim_start().len());
        let lines = match looking {
            Looking::Fetching(what) => plain(what, theme::fg(MUTED)),
            Looking::Failed(why) => plain(&tr(why), theme::fg(ERR)),
            // What the market says of it, in the user's language where it has one.
            Looking::At(Offer::Server(o)) => {
                let warnings = o.warnings.iter().flat_map(|w| plain(&tr(w), theme::fg(ERR)));
                o.about.iter().flat_map(|l| plain(&tr(l), theme::fg(TEXT))).chain([Line::default()]).chain(warnings).collect()
            }
            Looking::At(Offer::Skills(o)) => {
                let caution = plain(&tr(crate::market::skills::CAUTION), theme::fg(ERR));
                o.about.iter().flat_map(|l| plain(&tr(l), theme::fg(TEXT))).chain([Line::default()]).chain(caution).collect()
            }
        };
        return Page { cover: Some((lines, Place::Offer)), about, ..Default::default() };
    }
    let (mut skills, mut servers) = (Vec::new(), Vec::new());
    for (i, found) in d.found.iter().enumerate() {
        match found {
            Found::Skill(s) => {
                let installs = s.installs.map_or(String::new(), |n| format!("{} {}", super::side::tokens(n), t!("installs")));
                skills.push(Row::new(Target::Found(i), vec![Cell::Name(s.name.clone()), Cell::dim(s.source.clone())]).tag(installs));
            }
            Found::Server(s) => {
                let how = s.how.as_deref().map_or(t!("cannot be added").into(), tr);
                servers.push(Row::new(Target::Found(i), vec![Cell::Name(s.name.clone())]).tag(format!("{how} · {}", s.version)));
            }
        }
    }
    let sections = match (&d.asking, &d.asked) {
        (Some(q), _) => vec![Section::new("", Vec::new(), t!("asking skills.sh and the MCP registry for `{}`…", q))],
        (None, None) => vec![Section::new("", Vec::new(), t!("type what you are after and press enter: skills.sh and the MCP registry are asked"))],
        (None, Some(q)) => {
            let nothing = t!("nothing for `{}`", q);
            vec![Section::new(t!("skills · skills.sh"), skills, nothing.clone()), Section::new(t!("MCP servers · the registry"), servers, nothing)]
        }
    };
    Page { sections, errors: d.errors.iter().map(|e| tr(e).into_owned()).collect(), about, ..Default::default() }
}

/// The session's own prompts, newest first, then the folder's other sessions.
fn history(app: &App, s: &Screen) -> Page {
    let marks = app
        .marks
        .iter()
        .rev()
        .map(|m| {
            let what = match m.entry {
                Some(_) => m.text.lines().next().unwrap_or_default().trim().to_owned(),
                None => t!("the files as the last rewind found them").to_owned(),
            };
            Row::new(Target::Mark(m.id), vec![Cell::Name(what)]).tag(if m.files { t!("files") } else { "" })
        })
        .collect();
    let sessions = s
        .sessions
        .iter()
        .map(|s| {
            let n = plural(s.prompts as u64, "{} prompt", "{} prompts");
            let spent = match s.spent.input + s.spent.output {
                0 => String::new(),
                n => format!(" · {}", t!("{} tokens", super::side::tokens(n))),
            };
            Row::new(Target::Session(s.id), vec![Cell::Name(s.title.clone())]).tag(format!("{n}{spent} · {}", crate::text::ago(s.modified)))
        })
        .collect();
    Page {
        sections: vec![
            Section::new(t!("this session"), marks, t!("nothing to go back to yet")),
            Section::new(t!("sessions in this folder"), sessions, t!("no saved sessions in this folder yet")),
        ],
        ..Default::default()
    }
}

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

/// Instructions and remembered facts, then the trail: files and dead ends,
/// each with a bar for how strong it still is.
fn memory(app: &App) -> Page {
    let instructions = app
        .context()
        .instruction_files()
        .iter()
        .map(|f| Row::new(Target::Instructions, vec![Cell::Text(home_relative(f), theme::fg(TEXT))]))
        .collect();
    let facts = app
        .memories()
        .into_iter()
        .map(|(scope, fact)| Row::new(Target::Fact(scope, fact.clone()), vec![Cell::dim(tr_static(scope.name())), Cell::Name(fact)]))
        .collect();

    let data = app.trail();
    let now = crate::text::now();
    let top = |ws: &mut dyn Iterator<Item = f64>| ws.fold(0.0, f64::max);
    let top_file = top(&mut data.files.iter().map(|f| f.weight_at(now)));
    let top_end = top(&mut data.dead_ends.iter().map(|d| d.weight_at(now)));
    let files = data
        .files
        .iter()
        .map(|f| Row::new(Target::File(f.path.clone()), vec![Cell::Name(f.path.clone())]).lead(weight_bar(f.weight_at(now), top_file)).tag(tr(&uses(f)).into_owned()))
        .collect();
    let dead_ends = data
        .dead_ends
        .iter()
        .map(|d| {
            let times = if d.count > 1 { format!("{}× · ", d.count) } else { String::new() };
            Row::new(Target::DeadEnd(d.kind, d.what.clone()), vec![Cell::dim(tr_static(d.kind.name())), Cell::Name(d.what.clone())])
                .lead(weight_bar(d.weight_at(now), top_end))
                .tag(format!("{times}{}", age(now, d.at)))
        })
        .collect();
    Page {
        sections: vec![
            Section::new(t!("instructions"), instructions, t!("none — add AGENTS.md, SQWRT.md or CLAUDE.md to the project")),
            Section::new(t!("remembered"), facts, t!("nothing yet — the agent saves facts as it learns them")),
            Section::new(t!("files"), files, t!("nothing yet — sqwrt lays the trail down as the agent reads, edits and fails here")),
            Section::new(t!("dead ends"), dead_ends, ""),
        ],
        about: t!("# fact remembers here · ## everywhere · the trail fades by itself"),
        ..Default::default()
    }
}

/// The cards of the tasks handed to subagents, newest first.
fn tasks(app: &App) -> impl Iterator<Item = (usize, &serde_json::Value, ToolState, &str)> {
    app.entries.iter().enumerate().rev().filter_map(|(i, e)| match &e.kind {
        EntryKind::Tool { tool, input, state, output, owner: None, .. } if tool == "task" => Some((i, input, *state, output.as_str())),
        _ => None,
    })
}

fn subagents(app: &App) -> Page {
    let rows = tasks(app)
        .map(|(i, input, state, _)| {
            let calls = match app.entries.get(i).map(|e| &e.kind) {
                Some(EntryKind::Tool { call_id, .. }) => app.subagent_calls(call_id),
                _ => 0,
            };
            let (glyph, said) = match state {
                ToolState::Done { ok: true } => (Span::styled("✓", theme::fg(MUTED)), t!("done")),
                ToolState::Done { ok: false } => (Span::styled("✗", theme::fg(ERR)), t!("failed")),
                ToolState::AwaitingApproval => (Span::styled("?", theme::fg(ACCENT)), t!("waits for you")),
                ToolState::Running => (Span::styled(spinner(app.sqwrtik.tick), theme::fg(ACCENT)), t!("at work")),
            };
            let uses = plural(calls as u64, "{} tool use", "{} tool uses");
            Row::new(Target::Task(i), vec![Cell::Name(crate::front::brief(input))]).lead(vec![glyph, Span::raw(" ")]).tag(format!("{said} · {uses}"))
        })
        .collect();
    Page {
        sections: one(rows, t!("no subagents yet — the model starts them with its task tool when work can be handed off")),
        about: t!("what a subagent does shows under its task in the conversation"),
        ..Default::default()
    }
}

fn shells(app: &App) -> Page {
    let rows = app
        .shells()
        .into_iter()
        .map(|s| {
            let state = match (s.running, s.exit) {
                (true, _) => t!("running").to_owned(),
                (false, Some(sqwrt_tools::Exit::Code(code))) => t!("exit {}", code),
                (false, _) => t!("killed").to_owned(),
            };
            Row::new(Target::Shell(s.id.clone()), vec![Cell::dim(s.id), Cell::Name(s.command)]).tag(state)
        })
        .collect();
    Page {
        sections: one(rows, t!("no commands in the background — the model starts them when a command is to keep running")),
        about: t!("they end with the session"),
        ..Default::default()
    }
}

fn commands() -> Page {
    let rows = COMMANDS.iter().enumerate().map(|(i, (cmd, does))| Row::new(Target::Command(i), vec![Cell::Name((*cmd).to_owned()), Cell::dim(tr_static(does))])).collect();
    Page { sections: one(rows, ""), about: t!("a unique beginning is enough: /mo is /model"), ..Default::default() }
}

/// Every key worth telling, by where it works, straight from the table
/// the keys are looked up in.
fn keys() -> Page {
    let section = |title, places: &[Place]| {
        let rows = places
            .iter()
            .flat_map(|p| keymap::told_in(*p))
            .map(|(key, does)| Row::new(Target::Key, vec![Cell::Text(key.to_owned(), theme::fg(TEXT)), Cell::dim(does)]))
            .collect();
        Section::new(title, rows, "")
    };
    Page {
        sections: vec![
            section(t!("at the prompt"), &[Place::Prompt]),
            section(t!("typing a command"), &[Place::Commands]),
            section(t!("when a tool asks"), &[Place::Approval]),
            section(t!("in lists"), &[Place::List, Place::Filter]),
            section(t!("in /permissions"), &[Place::Rules, Place::Rule, Place::Toggle, Place::EditRule]),
        ],
        ..Default::default()
    }
}

fn detail(app: &App, s: &Screen, target: &Target, width: usize) -> Vec<Line<'static>> {
    let plain = |text: String| Line::from(dim(cut(&text, width)));
    // Wrapped text that ends in an ellipsis when it is longer than fits.
    let wrapped = |text: String, style, room: usize| {
        let mut lines = wrap(Line::from(Span::styled(text, style)), width, 0);
        if lines.len() > room {
            lines.truncate(room.saturating_sub(1));
            lines.push(Line::from(dim("…")));
        }
        lines
    };
    match target {
        Target::Server(i) => {
            let servers = app.mcp.servers();
            let Some(s) = servers.get(*i) else { return Vec::new() };
            let target = if s.confined { format!("{} · {}", t!("sandboxed"), s.target) } else { s.target.clone() };
            let (text, style) = match &s.status {
                Status::Failed(why) => (tr(why).into_owned(), theme::fg(ERR)),
                Status::Ready if s.tools.is_empty() => (t!("no tools").to_owned(), theme::fg(MUTED)),
                Status::Ready => (s.tools.join(", "), theme::fg(TEXT)),
                Status::Connecting => (String::new(), theme::fg(MUTED)),
                Status::Untrusted => (t!("not started: it comes with the repository").to_owned(), theme::fg(MUTED)),
                Status::Off => (t!("turned off: space turns it on again").to_owned(), theme::fg(MUTED)),
            };
            let mut lines = vec![plain(target)];
            lines.extend(wrapped(text, style, DETAIL_LINES - 1));
            lines
        }
        Target::Skill(i) => app.skills.get(*i).map_or(Vec::new(), |s| wrapped(s.description.clone(), theme::fg(MUTED), DETAIL_LINES)),
        Target::Agent(i) => app.agents.listed().nth(*i).map_or(Vec::new(), |(d, on)| {
            let tools = d.tools.as_ref().map_or(t!("all tools").to_owned(), |t| t.join(", "));
            let model = d.model.clone().unwrap_or_else(|| t!("the current model").into());
            let mut lines = vec![plain(format!("{tools} · {model}"))];
            if !on {
                lines.push(plain(t!("not offered to the model: it comes with the repository").to_owned()));
            }
            lines
        }),
        Target::Hook(i) => app.hooks.hooks().get(*i).map_or(Vec::new(), |h| {
            let mut lines = wrapped(h.command.clone(), theme::fg(TEXT), DETAIL_LINES - 1);
            lines.push(plain(t!("timeout {}s", h.timeout.as_secs_f64())));
            lines
        }),
        Target::Mark(id) => {
            let hint = match app.marks.iter().find(|m| m.id == *id) {
                Some(m) if m.entry.is_none() => t!("enter puts the files back as they were before the rewind"),
                Some(m) if m.files => t!("enter goes back to before it · c the conversation only · r the files only · d what changed in them since"),
                _ => t!("enter forgets the conversation from it on · files are saved inside a git repository only"),
            };
            wrapped(hint.to_owned(), theme::fg(MUTED), DETAIL_LINES)
        }
        Target::Session(_) | Target::Instructions | Target::Command(_) | Target::Key | Target::Folder(_) | Target::Spend(_) => Vec::new(),
        Target::Limit(account, limit) => usage::limit_detail(app, *account, *limit, width),
        Target::Rule(..) | Target::Toggle(_) | Target::Entry(..) | Target::AddTo(_) => permissions::detail(app, target, width),
        // What it reported, or what it is doing now.
        Target::Task(i) => match app.entries.get(*i).map(|e| &e.kind) {
            Some(EntryKind::Tool { output, state: ToolState::Done { .. }, .. }) => wrapped(output.clone(), theme::fg(MUTED), DETAIL_LINES),
            Some(EntryKind::Tool { call_id, .. }) => {
                let last = app.entries.iter().rev().find_map(|e| match &e.kind {
                    EntryKind::Tool { tool, input, owner: Some(o), .. } if o == call_id => Some(format!("{tool}  {}", crate::front::brief(input))),
                    _ => None,
                });
                last.map_or(Vec::new(), |l| vec![plain(l)])
            }
            _ => Vec::new(),
        },
        Target::Shell(_) => vec![plain(t!("what it prints is the model's to read, with bash_output").to_owned())],
        Target::Found(i) => match s.discover.found.get(*i) {
            Some(Found::Skill(s)) => vec![plain(t!("in {} · enter shows what it brings", s.source))],
            Some(Found::Server(s)) => wrapped(s.description.clone(), theme::fg(MUTED), DETAIL_LINES),
            None => Vec::new(),
        },
        // In full when its row had to cut it.
        Target::Fact(scope, fact) if fact.width() + scope.name().width() + 6 > width => wrapped(fact.clone(), theme::fg(MUTED), DETAIL_LINES),
        Target::Fact(..) => Vec::new(),
        Target::File(path) => {
            let now = crate::text::now();
            app.trail().files.iter().find(|f| f.path == *path).map_or(Vec::new(), |f| vec![plain(t!("{} · last {}", f.path, age(now, f.at)))])
        }
        Target::DeadEnd(kind, what) => app.trail().dead_ends.iter().find(|d| d.kind == *kind && d.what == *what).map_or(Vec::new(), |d| {
            vec![plain(match d.why.as_str() {
                "" => d.what.clone(),
                why => format!("→ {}", tr(why)),
            })]
        }),
    }
}
