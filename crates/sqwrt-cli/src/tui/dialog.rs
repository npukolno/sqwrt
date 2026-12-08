//! State of the popup dialogs: the model picker, the effort slider and the
//! provider manager.
//! Rendering lives in `popup`, the actions that touch the store in `app`.

use std::collections::BTreeMap;
use std::rc::Rc;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use sqwrt_llm::Effort;
use sqwrt_protocol::SessionId;
use sqwrt_providers::{CATALOG, Preset, ProviderConfig, Secret, Store, Strategy};

use super::memo::Memo;
use crate::providers::mask_key;

// ── forms ───────────────────────────────────────────────────────────────

pub struct Field {
    pub label: &'static str,
    pub value: String,
    pub placeholder: String,
    pub secret: bool,
}

impl Field {
    fn new(label: &'static str, placeholder: impl Into<String>, secret: bool) -> Self {
        Self { label, value: String::new(), placeholder: placeholder.into(), secret }
    }

    fn filled(mut self, value: &str) -> Self {
        self.value = value.to_owned();
        self
    }

    /// What the field shows: dots for secrets.
    pub fn shown(&self) -> String {
        if self.secret { "•".repeat(self.value.chars().count()) } else { self.value.clone() }
    }
}

pub struct Form {
    pub fields: Vec<Field>,
    pub focus: usize,
}

impl Form {
    pub fn value(&self, i: usize) -> String {
        self.fields[i].value.trim().to_owned()
    }

    pub fn paste(&mut self, text: &str) {
        self.fields[self.focus].value.push_str(text.trim());
    }

    /// Editing and focus keys; false for anything else.
    pub fn handle(&mut self, key: KeyEvent) -> bool {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let n = self.fields.len();
        match key.code {
            KeyCode::Tab | KeyCode::Down => self.focus = (self.focus + 1) % n,
            KeyCode::BackTab | KeyCode::Up => self.focus = (self.focus + n - 1) % n,
            KeyCode::Char('u') if ctrl => self.fields[self.focus].value.clear(),
            KeyCode::Backspace => {
                self.fields[self.focus].value.pop();
            }
            KeyCode::Char(c) if !ctrl => self.fields[self.focus].value.push(c),
            _ => return false,
        }
        true
    }
}

// ── providers ───────────────────────────────────────────────────────────

pub enum View {
    List,
    Detail(String),
    /// Pick a known provider (or a custom URL); the search text.
    Catalog(String),
    /// The form for a known provider, or for any URL when None.
    AddProvider(Form, Option<Preset>),
    AddKey(String, Form),
    /// Continue with ChatGPT in the browser.
    SignIn(SignIn),
    /// What signing in can cost, shown before the first sign-in.
    Risk(Risk),
}

/// A notice that has to be accepted before a sign-in starts.
pub struct Risk {
    pub provider: String,
    /// The account being signed in again; None adds one.
    pub again: Option<String>,
    /// 0 continues, 1 cancels.
    pub selected: usize,
}

pub use crate::signin::risk_notice;

/// A sign-in waiting for the browser.
pub struct SignIn {
    /// The provider whose accounts are signed in.
    pub provider: String,
    /// The account being signed in again; None adds one.
    pub again: Option<String>,
    /// The browser link, once the flow has started.
    pub url: Option<String>,
    pub opened: bool,
    /// The code the page asks for, for a device sign-in.
    pub code: Option<String>,
    /// It finishes by itself once the user is through on the page.
    pub polls: bool,
    /// For a browser on another machine: the address it ended up on.
    pub paste: Form,
}

impl SignIn {
    pub fn new(provider: &str, again: Option<String>) -> Self {
        Self {
            provider: provider.to_owned(),
            again,
            url: None,
            opened: false,
            code: None,
            polls: false,
            paste: Form { fields: vec![Field::new("paste", "the address the browser ends up on, if it is elsewhere", false)], focus: 0 },
        }
    }
}

/// Known providers matching a search, in catalog order.
pub fn catalog(query: &str) -> Vec<&'static Preset> {
    let q = query.to_lowercase();
    CATALOG
        .iter()
        .filter(|p| q.split_whitespace().all(|t| p.name.to_lowercase().contains(t) || p.id.contains(t)))
        .collect()
}

/// Selectable rows of a provider's page, top to bottom.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Row {
    Strategy,
    Key(String),
    AddKey,
    Refresh,
    Remove,
}

pub struct Providers {
    pub view: View,
    pub selected: usize,
    /// Snapshot of the store, reloaded after every change.
    pub list: Vec<ProviderConfig>,
    /// (provider, account) → masked key.
    pub keys: BTreeMap<(String, String), String>,
    /// Background work in flight, shown with a spinner; blocks input.
    pub busy: Option<String>,
    pub error: Option<String>,
    /// The selected row asked "press again to confirm".
    pub confirm: Option<usize>,
    /// Good news worth reading, shown until the next key.
    pub info: Option<String>,
}

impl Providers {
    pub fn open(store: &Store) -> anyhow::Result<Self> {
        let mut d = Self {
            view: View::List,
            selected: 0,
            list: Vec::new(),
            keys: BTreeMap::new(),
            busy: None,
            error: None,
            confirm: None,
            info: None,
        };
        d.reload(store)?;
        Ok(d)
    }

    pub fn reload(&mut self, store: &Store) -> anyhow::Result<()> {
        self.list = store.load_config()?.providers;
        let creds = store.load_credentials()?;
        self.keys = self
            .list
            .iter()
            .flat_map(|p| p.accounts.iter().map(move |a| (p.id.clone(), a.clone())))
            .map(|(p, a)| {
                let masked = match creds.get(&p, &a) {
                    Some(Secret::ApiKey { key }) => mask_key(key),
                    Some(Secret::ChatGpt(t)) if t.plan_enabled() => format!("{} · ChatGPT plan", t.email),
                    Some(Secret::ChatGpt(t)) => format!("{} · plan use not allowed", t.email),
                    Some(Secret::Google(t)) => format!("{} · {}", t.email, t.plan()),
                    Some(Secret::Kiro(t)) => format!("{} · {}", t.email, t.plan()),
                    Some(Secret::OAuth(t)) => format!("{} · {}", t.email, t.plan()),
                    None => "no key".into(),
                };
                ((p, a), masked)
            })
            .collect();
        self.selected = self.selected.min(self.row_count().saturating_sub(1));
        Ok(())
    }

    pub fn provider(&self, id: &str) -> Option<&ProviderConfig> {
        self.list.iter().find(|p| p.id == id)
    }

    /// Accounts of this provider are signed in, not keys.
    pub fn signs_in(id: &str) -> bool {
        crate::signin::signs_in(id)
    }

    pub fn rows(&self, id: &str) -> Vec<Row> {
        // Signed-in accounts are used one at a time: no strategy.
        let mut rows = if Self::signs_in(id) { Vec::new() } else { vec![Row::Strategy] };
        if let Some(p) = self.provider(id) {
            rows.extend(p.accounts.iter().cloned().map(Row::Key));
        }
        rows.extend([Row::AddKey, Row::Refresh, Row::Remove]);
        rows
    }

    /// Selectable rows in the current view (the list has "+ add provider" last).
    pub fn row_count(&self) -> usize {
        match &self.view {
            View::List => self.list.len() + 1,
            View::Detail(id) => self.rows(id).len(),
            // "+ custom URL" comes last.
            View::Catalog(q) => catalog(q).len() + 1,
            View::AddProvider(..) | View::AddKey(..) | View::SignIn(_) | View::Risk(_) => 0,
        }
    }

    pub fn select(&mut self, i: usize) {
        self.selected = i.min(self.row_count().saturating_sub(1));
        self.confirm = None;
    }

    pub fn go(&mut self, view: View) {
        self.view = view;
        self.selected = 0;
        self.error = None;
        self.confirm = None;
        self.info = None;
    }

    pub fn add_provider(&mut self) {
        self.go(View::Catalog(String::new()));
    }

    /// The form for a picked provider: a key for cloud ones, the address for
    /// local ones, everything for a custom URL.
    pub fn choose(&mut self, preset: Option<Preset>) {
        let fields = match preset {
            None => vec![
                Field::new("url", "https://openrouter.ai/api, http://localhost:11434, …", false),
                Field::new("key", "empty for local servers", true),
                Field::new("name", "from the url", false),
            ],
            Some(p) if p.local() => vec![Field::new("url", p.url, false).filled(p.url), Field::new("name", p.id, false)],
            Some(p) => vec![Field::new("key", "paste your API key", true), Field::new("name", p.id, false)],
        };
        self.go(View::AddProvider(Form { fields, focus: 0 }, preset));
    }

    pub fn add_key(&mut self, provider: String) {
        let n = self.provider(&provider).map_or(0, |p| p.accounts.len());
        self.go(View::AddKey(
            provider,
            Form {
                fields: vec![Field::new("key", "", true), Field::new("label", format!("account-{}", n + 1), false)],
                focus: 0,
            },
        ));
    }

    /// Where esc leads: a sub-page goes back, the list closes.
    pub fn back(&mut self) -> bool {
        let to = match &self.view {
            View::List => return false,
            View::Detail(id) => self.list.iter().position(|p| &p.id == id).map(|i| (View::List, i)),
            View::Catalog(_) => Some((View::List, self.list.len())),
            View::AddProvider(_, preset) => {
                let i = preset.and_then(|p| CATALOG.iter().position(|c| *c == p)).unwrap_or(CATALOG.len());
                Some((View::Catalog(String::new()), i))
            }
            View::AddKey(id, _) => {
                let i = self.rows(id).iter().position(|r| *r == Row::AddKey);
                Some((View::Detail(id.clone()), i.unwrap_or(0)))
            }
            View::SignIn(s) if self.provider(&s.provider).is_some() => {
                Some((View::Detail(s.provider.clone()), 0))
            }
            View::SignIn(_) => Some((View::Catalog(String::new()), 0)),
            View::Risk(r) if self.provider(&r.provider).is_some() => {
                let i = self.rows(&r.provider).iter().position(|row| *row == Row::AddKey).unwrap_or(0);
                Some((View::Detail(r.provider.clone()), i))
            }
            View::Risk(_) => Some((View::List, 0)),
        };
        let (view, selected) = to.unwrap_or((View::List, 0));
        self.go(view);
        self.select(selected);
        true
    }
}

pub fn strategy_name(s: Strategy) -> &'static str {
    match s {
        Strategy::FillFirst => "fill-first",
        Strategy::RoundRobin => "round-robin",
    }
}

pub fn other_strategy(s: Strategy) -> Strategy {
    match s {
        Strategy::FillFirst => Strategy::RoundRobin,
        Strategy::RoundRobin => Strategy::FillFirst,
    }
}

// ── effort ──────────────────────────────────────────────────────────────

/// The effort slider of one model: `auto` first (send nothing, the model
/// decides), then the levels the model offers, lowest first.
pub struct EffortPicker {
    /// `provider/model`
    pub model: String,
    pub levels: Vec<Effort>,
    /// What auto means for this model, when its list said.
    pub default: Option<Effort>,
    /// 0 is auto; `i` is `levels[i - 1]`.
    pub choice: usize,
}

impl EffortPicker {
    pub fn new(model: String, levels: Vec<Effort>, default: Option<Effort>, current: Option<Effort>) -> Self {
        let choice = current
            .and_then(|e| e.within(&levels))
            .and_then(|e| levels.iter().position(|l| *l == e))
            .map_or(0, |i| i + 1);
        Self { model, levels, default, choice }
    }

    /// What the choice means: None is auto.
    pub fn effort(&self) -> Option<Effort> {
        self.choice.checked_sub(1).and_then(|i| self.levels.get(i).copied())
    }

    /// Stops on the slider, auto included.
    pub fn stops(&self) -> usize {
        self.levels.len() + 1
    }

    pub fn step(&mut self, by: isize) {
        self.choice = self.choice.saturating_add_signed(by).min(self.stops() - 1);
    }
}

// ── lists ───────────────────────────────────────────────────────────────

/// Typing into a list's search box; true when the query changed.
pub fn edit_query(query: &mut String, key: KeyEvent) -> bool {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    match key.code {
        KeyCode::Char('u') if ctrl => query.clear(),
        KeyCode::Backspace => {
            query.pop();
        }
        KeyCode::Char(c) if !ctrl => query.push(c),
        _ => return false,
    }
    true
}

// ── models ──────────────────────────────────────────────────────────────

pub struct Picker {
    pub query: String,
    /// `provider/model` and its display name, grouped by provider.
    items: Vec<(String, Option<String>)>,
    /// Each item's id and name in lower case, what the query is looked for in.
    hay: Vec<String>,
    pub selected: usize,
    /// The items the query found last, by index.
    found: Memo<String, Rc<[usize]>>,
}

impl Picker {
    pub fn new(items: Vec<(String, Option<String>)>, selected: usize) -> Self {
        let hay = items.iter().map(|(id, name)| format!("{id} {}", name.as_deref().unwrap_or_default()).to_lowercase()).collect();
        Self { query: String::new(), items, hay, selected, found: Memo::default() }
    }

    /// The items that have every word of the query in them, in their order.
    pub fn filtered(&self) -> Vec<&(String, Option<String>)> {
        let found = self.found.get(self.query.clone(), || {
            let terms: Vec<String> = self.query.to_lowercase().split_whitespace().map(str::to_owned).collect();
            (0..self.items.len()).filter(|i| terms.iter().all(|t| self.hay[*i].contains(t.as_str()))).collect()
        });
        found.iter().map(|i| &self.items[*i]).collect()
    }
}

// ── palette ─────────────────────────────────────────────────────────────

/// What a row of the palette does when it is picked.
#[derive(Clone, PartialEq, Debug)]
pub enum Pick {
    Command(String),
    Skill(String),
    Model(String),
    Session(SessionId),
}

pub struct PaletteItem {
    /// What it is, in a word: `command`, `skill`, `model`, `session`.
    pub kind: &'static str,
    pub label: String,
    pub note: String,
    pub pick: Pick,
}

/// One box to find anything in: commands, skills, models, sessions.
pub struct Palette {
    /// What the popup is called, and what its empty box says; None for
    /// the box that finds anything.
    pub title: Option<&'static str>,
    pub placeholder: Option<&'static str>,
    pub query: String,
    items: Vec<PaletteItem>,
    /// What is said about each item, in lower case.
    notes: Vec<String>,
    pub selected: usize,
    /// The items the query found last, by index, the closest first.
    found: Memo<String, Rc<[usize]>>,
}

impl Palette {
    pub fn new(items: Vec<PaletteItem>) -> Self {
        let notes = items.iter().map(|item| item.note.to_lowercase()).collect();
        Self { title: None, placeholder: None, query: String::new(), items, notes, selected: 0, found: Memo::default() }
    }

    /// The same box over a few things of one kind, with a name of its own.
    pub fn titled(mut self, title: &'static str, placeholder: &'static str) -> Self {
        (self.title, self.placeholder) = (Some(title), Some(placeholder));
        self
    }

    /// The items the query finds, the closest first; all of them, in the
    /// order they came, when nothing is typed.
    pub fn matches(&self) -> Vec<&PaletteItem> {
        let found = self.found.get(self.query.clone(), || {
            if self.query.trim().is_empty() {
                return (0..self.items.len()).collect();
            }
            let words: Vec<String> = self.query.to_lowercase().split_whitespace().map(str::to_owned).collect();
            let mut found: Vec<(i32, usize)> = (0..self.items.len())
                .filter_map(|i| {
                    // A name is found by its letters; what is said about it
                    // only by whole words of it, and counts for less.
                    let said = || words.iter().all(|w| self.notes[i].contains(w.as_str())).then_some(0);
                    Some((fuzzy(&self.query, &self.items[i].label).map(|s| s + 20).or_else(said)?, i))
                })
                .collect();
            found.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
            found.into_iter().map(|(_, i)| i).collect()
        });
        found.iter().map(|i| &self.items[*i]).collect()
    }
}

/// How well `query` is found in `text`: its letters in order, not
/// necessarily next to each other. More when they are next to each other,
/// start a word, or start the text; None when they are not all there.
pub fn fuzzy(query: &str, text: &str) -> Option<i32> {
    let text: Vec<char> = text.to_lowercase().chars().collect();
    let mut score = 0;
    let mut at = 0;
    let mut last: Option<usize> = None;
    for q in query.to_lowercase().chars().filter(|c| !c.is_whitespace()) {
        let found = (at..text.len()).find(|i| text[*i] == q)?;
        score += match last {
            Some(l) if found == l + 1 => 8,
            _ if found == 0 || !text[found - 1].is_alphanumeric() => 6,
            _ => 1,
        };
        // Letters far apart are a weaker find.
        score -= last.map_or(0, |l| (found - l - 1).min(4) as i32);
        last = Some(found);
        at = found + 1;
    }
    Some(score)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dialog() -> Providers {
        let p = |id: &str, accounts: &[&str]| ProviderConfig {
            id: id.into(),
            protocol: sqwrt_providers::Protocol::OpenAi,
            base_url: format!("https://{id}"),
            strategy: Strategy::default(),
            accounts: accounts.iter().map(|a| a.to_string()).collect(),
            models: Vec::new(),
        };
        Providers {
            view: View::List,
            selected: 0,
            list: vec![p("a", &["default"]), p("b", &["one", "two"])],
            keys: BTreeMap::new(),
            busy: None,
            error: None,
            confirm: None,
            info: None,
        }
    }

    #[test]
    fn the_palette_finds_letters_in_order_and_ranks_names_first() {
        let item = |kind, label: &str, note: &str| PaletteItem { kind, label: label.into(), note: note.into(), pick: Pick::Command(label.into()) };
        let mut p = Palette::new(vec![
            item("command", "/model", "switch model"),
            item("command", "/memory", "instructions and remembered facts"),
            item("command", "/compact", "summarize the conversation to free context"),
            item("model", "or/claude", "Claude"),
        ]);
        let labels = |p: &Palette| p.matches().iter().map(|i| i.label.clone()).collect::<Vec<_>>();
        assert_eq!(labels(&p).len(), 4, "everything, in order, while nothing is typed");
        p.query = "mo".into();
        assert_eq!(labels(&p), ["/model", "/memory"], "letters that touch come before ones that do not");
        p.query = "cld".into();
        assert_eq!(labels(&p), ["or/claude"], "letters need not touch");
        p.query = "summ".into();
        assert_eq!(labels(&p), ["/compact"], "what is said about it is searched too");
        assert_eq!(fuzzy("xyz", "/model"), None);
    }

    #[test]
    fn rows_and_back_navigation() {
        let mut d = dialog();
        assert_eq!(d.row_count(), 3);
        d.go(View::Detail("b".into()));
        assert_eq!(
            d.rows("b"),
            [Row::Strategy, Row::Key("one".into()), Row::Key("two".into()), Row::AddKey, Row::Refresh, Row::Remove]
        );
        d.add_key("b".into());
        assert!(d.back());
        assert!(matches!(&d.view, View::Detail(id) if id == "b"));
        assert_eq!(d.selected, 3);
        assert!(d.back());
        assert!(matches!(d.view, View::List));
        assert_eq!(d.selected, 1);
        assert!(!d.back());
    }
}
