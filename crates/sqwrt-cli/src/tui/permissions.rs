//! What `/permissions` lists: the saved rules by where they hold, the
//! session's own, and the sandbox's switches and lists, each said in plain
//! words. Their keys are `app::permissions`'.

use ratatui::text::{Line, Span};
use sqwrt_core::{List, Matches, Rule};

use super::app::App;
use super::popup::{cut, dim};
use super::screen::{Cell, DETAIL_LINES, Edit, Page, Paths, Reach, Row, Section, Target, Toggle};
use super::theme::{self, *};
use super::wrap::wrap;
use crate::i18n::{t, tr};
use crate::sandbox::Off;
use crate::settings::Settings;

/// The settings as the file has them now, and what is wrong with it when
/// it cannot be read: then the last version that could be, to show.
fn settings(app: &App) -> (Settings, Option<String>) {
    let home = app.store.dir();
    match crate::settings::read(home) {
        Ok(s) => (s, None),
        Err(e) => (crate::settings::load(home).unwrap_or_default(), Some(tr(&e.to_string()).into_owned())),
    }
}

/// What a list is called, as a word of what it does.
pub fn list_word(list: List) -> &'static str {
    match list {
        List::Allow => t!("allow"),
        List::Ask => t!("ask"),
        List::Deny => t!("deny"),
    }
}

pub fn reach_word(reach: Reach) -> &'static str {
    match reach {
        Reach::Project => t!("this project"),
        Reach::All => t!("all projects"),
        Reach::Session => t!("this session"),
    }
}

fn paths_word(paths: Paths) -> &'static str {
    match paths {
        Paths::Writable => t!("also writable for commands"),
        Paths::Unconfined => t!("MCP servers outside the sandbox"),
        Paths::Hidden => t!("hidden from MCP servers too"),
    }
}

/// What the line being written is for, before it.
pub fn editing_label(edit: &Edit) -> String {
    match edit {
        Edit::Rule { list, reach } => format!("{} · {}", list_word(*list), reach_word(*reach)),
        Edit::Entry(paths) => paths_word(*paths).to_owned(),
    }
}

fn list_cell(list: List) -> Cell {
    let color = match list {
        List::Allow => ACCENT,
        List::Ask => TEXT,
        List::Deny => ERR,
    };
    Cell::Text(list_word(list).to_owned(), theme::fg(color))
}

/// Why nothing can be changed, when the file is broken.
pub fn broken(why: &str) -> String {
    t!("settings.json is broken, so nothing here can be changed: {}", why)
}

pub fn rules(app: &App) -> Page {
    let (settings, error) = settings(app);
    let p = &settings.permissions;
    let own = p.projects.get(&crate::settings::project_key(app.rules.root()));
    let rows = |reach: Reach, lists: [&[String]; 3]| -> Vec<Row> {
        List::ALL
            .into_iter()
            .zip(lists)
            .flat_map(|(list, rules)| rules.iter().map(move |r| Row::new(Target::Rule(reach, list, r.clone()), vec![list_cell(list), Cell::Name(r.clone())])))
            .collect()
    };
    let none: &[String] = &[];
    let project = own.map_or([none, none, none], |r| [&r.allow[..], &r.ask[..], &r.deny[..]]);
    let session = app.session_rules.iter().map(|r| Row::new(Target::Rule(Reach::Session, List::Allow, r.clone()), vec![list_cell(List::Allow), Cell::Name(r.clone())])).collect();
    Page {
        sections: vec![
            Section::new(t!("this project"), rows(Reach::Project, project), t!("none yet — a adds one, and “always” on a question keeps its rules here")),
            Section::new(t!("all projects"), rows(Reach::All, [&p.allow, &p.ask, &p.deny]), t!("none — p moves a rule of this project here")),
            Section::new(t!("this session"), session, t!("none — “this session only” on a question adds them; they end with the session")),
        ],
        errors: error.map(|e| broken(&e)).into_iter().collect(),
        about: t!("deny wins over ask, ask over allow · kept in settings.json, out of a repository's reach"),
        ..Default::default()
    }
}

/// Whether a switch is on in `settings`.
pub fn is_on(settings: &Settings, toggle: Toggle) -> bool {
    match toggle {
        Toggle::Sandbox => settings.sandbox.enabled,
        Toggle::Network => settings.sandbox.network,
        Toggle::Mcp => settings.sandbox.mcp.enabled,
        Toggle::Lsp => settings.lsp.enabled,
    }
}

pub fn listed(settings: &Settings, paths: Paths) -> &[String] {
    match paths {
        Paths::Writable => &settings.sandbox.writable,
        Paths::Unconfined => &settings.sandbox.mcp.unconfined,
        Paths::Hidden => &settings.sandbox.mcp.hidden,
    }
}

/// What this system makes of the sandbox, when it has none to run.
fn missing(app: &App) -> Option<String> {
    match &app.sandbox {
        Err(Off::System) => Some(t!("there is no sandbox on this system — the settings are kept and take effect on Linux").to_owned()),
        Err(Off::Unsupported(why)) => Some(t!("the sandbox cannot start here: {}", tr(why))),
        _ => None,
    }
}

pub fn sandbox(app: &App, width: usize) -> Page {
    let (settings, error) = settings(app);
    let switch = |toggle: Toggle, name: &str| {
        let on = is_on(&settings, toggle);
        let (glyph, state) = if on { (Span::styled("●", theme::fg(ACCENT)), t!("switched on")) } else { (Span::styled("○", theme::fg(MUTED)), t!("off")) };
        Row::new(Target::Toggle(toggle), vec![Cell::Name(name.to_owned()), Cell::dim(state)]).lead(vec![glyph, Span::raw(" ")])
    };
    let switches = vec![
        switch(Toggle::Sandbox, t!("sandbox for commands")),
        switch(Toggle::Network, t!("network for commands")),
        switch(Toggle::Mcp, t!("sandbox for MCP servers")),
        switch(Toggle::Lsp, t!("language servers")),
    ];
    let list = |paths: Paths, add: &str| {
        let mut rows: Vec<Row> = listed(&settings, paths).iter().map(|e| Row::new(Target::Entry(paths, e.clone()), vec![Cell::Name(e.clone())])).collect();
        rows.push(Row::new(Target::AddTo(paths), vec![Cell::dim(format!("+ {add}"))]));
        Section::new(paths_word(paths), rows, "").uncounted()
    };
    let head = missing(app).map_or(Vec::new(), |why| wrap(Line::from(Span::styled(format!("⚠ {why}"), theme::fg(ERR))), width, 2));
    Page {
        head,
        sections: vec![
            Section::new("", switches, "").uncounted(),
            list(Paths::Writable, t!("add a folder")),
            list(Paths::Unconfined, t!("add a server")),
            list(Paths::Hidden, t!("add a path")),
        ],
        errors: error.map(|e| broken(&e)).into_iter().collect(),
        about: t!("kept in settings.json, out of a repository's reach · applied at once"),
        ..Default::default()
    }
}

/// What a rule picks out, in words.
pub fn meaning(rule: &Rule) -> String {
    let tool = rule.tool();
    match rule.matches() {
        Matches::Every if tool.contains('*') => t!("every call of the tools named like {}", tool),
        Matches::Every => t!("every call of {}", tool),
        Matches::Command(p) => match p.strip_suffix(" *") {
            Some(head) if !head.contains('*') => t!("commands that start with {}", head),
            _ if p.contains('*') => t!("commands like {}", p),
            _ => t!("the command {}, exactly", p),
        },
        Matches::Path(glob) => t!("{} of the files that match {}", tool, glob),
        Matches::Domain(host) => t!("fetches from {} and its subdomains", host),
        Matches::Url(url) => t!("fetches of addresses like {}", url),
    }
}

pub fn detail(app: &App, target: &Target, width: usize) -> Vec<Line<'static>> {
    let plain = |text: String| wrap(Line::from(dim(text)), width, 0);
    let mut lines: Vec<Line<'static>> = match target {
        Target::Rule(reach, list, text) => {
            let mut lines = match Rule::parse(text) {
                Ok(rule) => vec![Line::from(Span::styled(cut(&meaning(&rule), width), theme::fg(TEXT)))],
                Err(why) => vec![Line::from(Span::styled(cut(&tr(&why), width), theme::fg(ERR)))],
            };
            let does = match list {
                List::Allow => t!("runs without asking · plan mode still runs only what reads"),
                List::Ask => t!("asks every time, in auto mode too"),
                List::Deny => t!("never runs, not even in bypass mode"),
            };
            lines.extend(plain(does.to_owned()));
            if *reach == Reach::Session {
                lines.extend(plain(t!("it ends with the session").to_owned()));
            }
            lines
        }
        Target::Toggle(toggle) => {
            let what = match toggle {
                Toggle::Sandbox => t!("commands write only to the project, temp folders and the tools' own folders · Linux, with Landlock"),
                Toggle::Network => t!("off cuts outgoing TCP for bash, localhost included · Linux 6.7 and later"),
                Toggle::Mcp => t!("MCP servers started as commands run confined and cannot read keys and logins · they keep the network anyway"),
                Toggle::Lsp => t!("language servers check what the agent writes · they run confined like MCP servers"),
            };
            let mut lines = plain(what.to_owned());
            let (settings, _) = settings(app);
            if matches!(toggle, Toggle::Network | Toggle::Mcp) && !settings.sandbox.enabled {
                lines.extend(plain(t!("nothing changes while the sandbox for commands is off").to_owned()));
            }
            lines
        }
        Target::Entry(paths, _) | Target::AddTo(paths) => plain(
            match paths {
                Paths::Writable => t!("commands may write here too, besides the project · ~/ is your home folder"),
                Paths::Unconfined => t!("a server, by its name in /mcp, that runs as it always did: outside the sandbox"),
                Paths::Hidden => t!("MCP servers cannot read this either, besides keys, logins and sqwrt's own folder"),
            }
            .to_owned(),
        ),
        _ => Vec::new(),
    };
    lines.truncate(DETAIL_LINES);
    lines
}
