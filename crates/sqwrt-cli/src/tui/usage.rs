//! What the Limits and Activity tabs list: each signed-in plan's limits as
//! meters, and the prompts of the last year as a grid of days, the way a
//! contributions graph shows commits.

use std::time::{SystemTime, UNIX_EPOCH};

use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use super::app::{Answer, App};
use super::mascot::spinner;
use super::popup::{cut, dim};
use super::screen::{Cell, DETAIL_LINES, Page, Row, Screen, Section, Target};
use super::theme::{self, *};
use super::wrap::wrap;
use sqwrt_providers::usage::amount;

use sqwrt_llm::Tokens;

use super::side::tokens;
use crate::i18n::{plural, t, tr, tr_static};
use crate::sessions::Activity;

const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
const WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
/// Room for the weekday names left of the grid.
const LABELS: usize = 4;

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// `<1m`, `45m`, `2h 13m`, `4d 3h`.
fn span(s: u64) -> String {
    let (m, h, d) = (t!("m"), t!("h"), t!("d"));
    match s {
        0..60 => format!("<1{m}"),
        60..3600 => format!("{}{m}", s / 60),
        3600..86_400 if s % 3600 < 60 => format!("{}{h}", s / 3600),
        3600..86_400 => format!("{}{h} {}{m}", s / 3600, s % 3600 / 60),
        _ if s % 86_400 < 3600 => format!("{}{d}", s / 86_400),
        _ => format!("{}{d} {}{h}", s / 86_400, s % 86_400 / 3600),
    }
}

/// A count with its word, the count as `amount` writes it: `1,234 prompts`.
fn counted(n: usize, one: &'static str, many: &'static str) -> String {
    plural(n as u64, one, many).replacen(&n.to_string(), &amount(n as f64), 1)
}

/// Each signed-in account, with a meter for every limit its vendor told.
pub fn limits(app: &App, width: usize) -> Page {
    let now = now();
    let narrow = width < 60;
    let current = app.model.as_deref().and_then(|m| m.split('/').next());
    let mut sections: Vec<Section> = app
        .plans
        .accounts
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let (plan, rows, empty) = match &p.answer {
                Answer::Asking => (p.plan.clone(), Vec::new(), t!("{} asking…", spinner(app.sqwrtik.tick))),
                Answer::Told(u) => {
                    let rows = u
                        .limits
                        .iter()
                        .enumerate()
                        .map(|(n, l)| {
                            let when = l.resets_at.map(|at| {
                                let s = at.saturating_sub(now);
                                match (s, narrow, l.ends) {
                                    (0, _, true) => t!("ends now").to_owned(),
                                    (0, _, false) => t!("resets now").to_owned(),
                                    (s, true, _) => format!("{} {}", t!("in"), span(s)),
                                    (s, false, true) => t!("ends in {}", span(s)),
                                    (s, false, false) => t!("resets in {}", span(s)),
                                }
                            });
                            let note = l.note.as_deref().map(|n| tr(n).into_owned());
                            let info = [note, when].into_iter().flatten().collect::<Vec<_>>().join(" · ");
                            meter(Target::Limit(i, Some(n)), &tr(&l.name), l.used, info, width)
                        })
                        .collect();
                    (p.plan.clone(), rows, t!("it names no limits").to_owned())
                }
                Answer::Silent => {
                    // What the last answer's headers said is all there is to go by.
                    let used = (current == Some(p.provider.as_str()) && app.account().is_none_or(|a| a == p.label))
                        .then_some(app.limits)
                        .flatten()
                        .and_then(|l| l.percent_left());
                    let row = match used {
                        Some(left) => meter(Target::Limit(i, None), t!("Rate limit"), 100.0 - f64::from(left), t!("as the last answer said").into(), width),
                        None => Row::new(Target::Limit(i, None), vec![Cell::dim(t!("the vendor gives apps no figures"))]).tag(t!("enter opens its page")),
                    };
                    (p.plan.clone(), vec![row], String::new())
                }
                Answer::Failed(why) => (p.plan.clone(), vec![Row::new(Target::Limit(i, None), vec![Cell::Text(tr(why).into_owned(), theme::fg(ERR))])], String::new()),
            };
            Section::new(format!("{plan} · {}", p.label), rows, empty).uncounted()
        })
        .collect();
    if sections.is_empty() {
        sections.push(Section::new("", Vec::new(), t!("no signed-in plans — sign in to one in /providers; an API key has no plan limits to show")));
    }
    Page { sections, about: t!("as each vendor's own client shows it"), ..Default::default() }
}

/// A limit's row: its name and what it says beside it, and under them a
/// bar of how much is used, as wide as the list.
fn meter(target: Target, name: &str, used: f64, info: String, width: usize) -> Row {
    let style = theme::fg(match used {
        u if u >= 90.0 => ERR,
        u if u >= 70.0 => ACCENT,
        _ => OK,
    });
    let share = if used > 0.0 && used < 1.0 { "<1%".to_owned() } else { format!("{used:.0}%") };
    // The marker's room, then the bar, then the share.
    let room = width.saturating_sub(2 + 6).max(1);
    let mut line = vec![Span::raw("  ")];
    line.extend(bar(used, room, style));
    line.push(Span::styled(format!(" {share:>5}"), style));
    Row::new(target, vec![Cell::Name(name.to_owned())]).tag(info).under(vec![Line::from(line)])
}

/// `used` percent of `width` cells, to an eighth of a cell, on a dim track.
/// Anything used shows, and only all of it fills the bar.
fn bar(used: f64, width: usize, style: ratatui::style::Style) -> Vec<Span<'static>> {
    let cells = width * 8;
    let eighths = ((used / 100.0 * cells as f64).round() as usize).clamp(usize::from(used > 0.0), if used < 100.0 { cells - 1 } else { cells });
    let (full, part) = (eighths / 8, eighths % 8);
    let mut lit = "█".repeat(full);
    if part > 0 {
        lit.push([' ', '▏', '▎', '▍', '▌', '▋', '▊', '▉'][part]);
    }
    let rest = width - full - usize::from(part > 0);
    vec![Span::styled(lit, style), Span::styled("░".repeat(rest), theme::fg(MUTED))]
}

/// What there is to say of a limit beyond its row.
pub fn limit_detail(app: &App, account: usize, limit: Option<usize>, width: usize) -> Vec<Line<'static>> {
    let Some(p) = app.plans.accounts.get(account) else { return Vec::new() };
    let mut lines = Vec::new();
    // Models that share a quota are named; an error is told whole.
    let said = match (&p.answer, limit) {
        (Answer::Told(u), Some(n)) => u.limits.get(n).filter(|l| !l.shared.is_empty()).map(|l| (t!("shared by {}", l.shared.join(", ")), theme::fg(TEXT))),
        (Answer::Failed(why), _) => Some((tr(why).into_owned(), theme::fg(ERR))),
        _ => None,
    };
    if let Some((text, style)) = said {
        lines.extend(wrap(Line::from(Span::styled(text, style)), width, 0).into_iter().take(DETAIL_LINES - 1));
    }
    let asked = app.plans.asked.map_or(String::new(), |at| format!(" · {}", t!("asked {}", crate::text::age(at.elapsed().as_secs()))));
    let url = crate::signin::usage_url(&p.provider);
    let page = if url.is_empty() { String::new() } else { format!(" · {}", url.trim_start_matches("https://")) };
    lines.push(Line::from(dim(cut(&format!("{}{page}{asked}", p.provider), width))));
    lines
}

/// Days since 1970 as a date: year, month and day of the month, from 1.
fn civil(day: i64) -> (i64, usize, u32) {
    // Howard Hinnant's days-to-civil, with the year starting in March.
    let z = day + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as usize;
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

/// 0 for Sunday.
fn weekday(day: i64) -> usize {
    (day + 4).rem_euclid(7) as usize
}

/// `Tue 3 Nov`.
fn date(day: i64) -> String {
    let (_, m, d) = civil(day);
    format!("{} {d} {}", tr_static(WEEKDAYS[weekday(day)]), tr_static(MONTHS[m - 1]))
}

/// How green a day is, by its prompts against the busiest day shown.
fn level(n: u32, top: u32) -> u8 {
    match n {
        0 => 0,
        n => (u64::from(n) * 4).div_ceil(u64::from(top.max(1))).clamp(1, 4) as u8,
    }
}

/// The weeks that fit in `width`, a column each, Sunday on top; the last
/// column is this week, up to today.
fn grid(a: &Activity, width: usize) -> Vec<Line<'static>> {
    let weeks = width.saturating_sub(LABELS).clamp(1, 53);
    let first = a.today - weekday(a.today) as i64 - 7 * (weeks as i64 - 1);
    let top = a.days.range(first..).map(|(_, n)| *n).max().unwrap_or(0);

    // A month is named over the first week that starts in it, when there is
    // room before the next one.
    let mut months = " ".repeat(LABELS);
    let mut prev = None;
    for c in 0..weeks {
        let (_, m, d) = civil(first + 7 * c as i64);
        let start = prev.is_some() || d <= 7;
        if Some(m) != prev && start && months.width() <= LABELS + c {
            months.push_str(&" ".repeat(LABELS + c - months.width()));
            months.push_str(tr_static(MONTHS[m - 1]));
        }
        prev = Some(m);
    }
    let mut lines = vec![Line::from(dim(cut(&months, width)))];
    for (row, name) in WEEKDAYS.iter().enumerate() {
        let name = if row % 2 == 1 { tr_static(name) } else { "" };
        let mut spans = vec![dim(format!("{name:<LABELS$}"))];
        for c in 0..weeks {
            let day = first + 7 * c as i64 + row as i64;
            if day > a.today {
                break;
            }
            let n = a.days.get(&day).copied().unwrap_or(0);
            spans.push(Span::styled("■", theme::heat(level(n, top))));
        }
        lines.push(Line::from(spans));
    }
    lines
}

/// `left` and `right` on one line `width` wide, the right flush right; the
/// right is left out when both do not fit.
fn spread(left: String, right: Vec<Span<'static>>, width: usize) -> Line<'static> {
    let right_w: usize = right.iter().map(|s| s.content.width()).sum();
    if left.width() + right_w + 2 > width {
        return Line::from(Span::raw(cut(&left, width)));
    }
    let mut spans = vec![Span::raw(left.clone()), Span::raw(" ".repeat(width - left.width() - right_w))];
    spans.extend(right);
    Line::from(spans)
}

/// The grid of the year's prompts, the counts under it, and the folders.
pub fn activity(s: &Screen, width: usize) -> Page {
    let about = t!("the prompts you typed, in every folder's saved sessions");
    let Some(a) = &s.activity else {
        let head = vec![Line::from(dim(t!("counting the prompts of every folder's sessions…")))];
        return Page { head, sections: vec![Section::new("", Vec::new(), "")], about, ..Default::default() };
    };
    let mut head = grid(a, width);
    let total = if a.sessions == 0 {
        t!("no prompts yet").to_owned()
    } else {
        let prompts = counted(a.prompts() as usize, "{} prompt", "{} prompts");
        t!("{} in {} · {} active", prompts, counted(a.sessions, "{} session", "{} sessions"), counted(a.days.len(), "{} day", "{} days"))
    };
    let mut legend = vec![dim(t!("less "))];
    legend.extend((0..=4).map(|l| Span::styled("■", theme::heat(l))));
    legend.push(dim(t!(" more")));
    head.push(Line::default());
    head.push(spread(total, legend, width));
    if a.sessions > 0 {
        let (current, longest) = a.streaks();
        let days = |n: usize| counted(n, "{} day", "{} days");
        let mut parts = vec![t!("streak {}", days(current as usize))];
        if longest > current {
            parts.push(t!("longest {}", days(longest as usize)));
        }
        if let Some((day, n)) = a.busiest() {
            parts.push(t!("busiest {}: {}", date(day), n));
        }
        if a.longest >= 60 {
            parts.push(t!("longest session {}", span(a.longest)));
        }
        // As many as fit, the first first.
        let mut line = String::new();
        for p in parts {
            let next = if line.is_empty() { p } else { format!("{line} · {p}") };
            if next.width() > width {
                break;
            }
            line = next;
        }
        head.push(Line::from(dim(line)));
    }
    let spent = a.spent();
    if spent != Tokens::default() {
        let mut parts = vec![t!("{} tokens", tokens(spent.input + spent.output))];
        // Plans have no price per token; what is told is what was priced.
        if let Some(usd) = a.usd() {
            let some = if a.models.iter().any(|s| s.usd.is_none()) { "≥ " } else { "" };
            parts.push(format!("{some}{}", dollars(usd)));
        }
        if spent.cache_read > 0 {
            parts.push(t!("{}% from cache", spent.cache_read * 100 / spent.input.max(1)));
        }
        if let Some(top) = a.models.first() {
            parts.push(t!("mostly {}", top.model));
        }
        head.push(Line::from(dim(cut(&parts.join(" · "), width))));
    }
    let now = now();
    let used = |spent: &Tokens| if *spent == Tokens::default() { String::new() } else { format!(" · {}", t!("{} tokens", tokens(spent.input + spent.output))) };
    let folders = a
        .folders
        .iter()
        .enumerate()
        .map(|(i, f)| {
            Row::new(Target::Folder(i), vec![Cell::Name(f.path.clone())])
                .tag(format!("{}{} · {}", counted(f.prompts, "{} prompt", "{} prompts"), used(&f.spent), crate::text::age(now.saturating_sub(f.last))))
        })
        .collect();
    let models = a
        .models
        .iter()
        .enumerate()
        .map(|(i, s)| {
            let cost = s.usd.map_or(String::new(), dollars);
            Row::new(Target::Spend(i), vec![Cell::Name(s.model.clone()), Cell::dim(t!("{} tokens", tokens(s.tokens.input + s.tokens.output)))]).tag(cost)
        })
        .collect();
    Page {
        head,
        sections: vec![Section::new(t!("folders"), folders, ""), Section::new(t!("models"), models, "")],
        about,
        ..Default::default()
    }
}

/// `$3.40`, `<$0.01`.
fn dollars(usd: f64) -> String {
    if usd > 0.0 && usd < 0.01 { "<$0.01".into() } else { format!("${usd:.2}") }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn days_are_dates() {
        assert_eq!(civil(0), (1970, 1, 1));
        assert_eq!(civil(20_790), (2026, 12, 3));
        assert_eq!(civil(-1), (1969, 12, 31));
        assert_eq!(date(20_790), "Thu 3 Dec");
        assert_eq!(weekday(0), 4, "1970 began on a Thursday");
    }

    #[test]
    fn spans_and_levels_read_short() {
        assert_eq!([30, 300, 7200, 7980, 86_400, 360_000].map(span), ["<1m", "5m", "2h", "2h 13m", "1d", "4d 4h"]);
        assert_eq!([0, 1, 2, 5, 8].map(|n| level(n, 8)), [0, 1, 1, 3, 4]);
        assert_eq!(level(1, 1), 4, "the busiest day is the greenest");
    }
}
