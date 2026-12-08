//! Every key sqwrt answers to, in one table. The handlers look keys up
//! here, and the hints under the popups and `/help` are written from it,
//! so what is shown is what works.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use unicode_width::UnicodeWidthStr;

/// Where a key is pressed. A key is looked up in the place that has the
/// focus; places do not fall through to each other.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Place {
    /// The prompt, with nothing open over it.
    Prompt,
    /// A tool call waits for permission.
    Approval,
    /// One no rule lifts: a yes for this call, or a no.
    Forced,
    /// The suggestions under a command being typed.
    Commands,
    /// Any list in a popup.
    List,
    /// A list's filter while it is typed into.
    Filter,
    /// The same box where what is typed is asked of the catalogs.
    Search,
    /// The quick lists: models, the command palette.
    Picker,
    /// The search box over the transcript.
    Find,
    /// Text to read through.
    Pager,
    Effort,
    /// A row of a list, by what it stands for.
    Server,
    Skill,
    Agent,
    Hook,
    Session,
    Mark,
    Fact,
    Trace,
    Command,
    /// A subagent's task, and a command in the background.
    Task,
    Shell,
    /// A skill or a server a catalog has.
    Found,
    /// What is about to be installed, shown and waiting for a yes.
    Offer,
    /// A limit of a signed-in plan.
    Limit,
    /// A line being written: a rule, a folder.
    Edit,
    /// A rule being written, which goes to a list and a place.
    EditRule,
    /// The rules' tab, whatever row is selected.
    Rules,
    /// A saved permission rule.
    Rule,
    /// A switch of the sandbox's.
    Toggle,
    /// An entry of one of the sandbox's lists, and the row that adds one.
    Entry,
    AddTo,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Action {
    Send,
    Newline,
    Stop,
    /// ctrl+c: close, stop, clear, quit, whichever comes first.
    Cancel,
    Quit,
    Complete,
    CycleMode,
    Models,
    Effort,
    ExpandTools,
    SidePanel,
    PasteImage,
    Palette,
    Editor,
    Find,
    ScrollUp,
    ScrollDown,
    PrevPrompt,
    NextPrompt,

    Up,
    Down,
    PageUp,
    PageDown,
    First,
    Last,
    Left,
    Right,
    NextTab,
    PrevTab,
    /// Jump to a tab by its number, from 0.
    Tab(usize),
    Filter,
    ClearFilter,
    /// Enter: what a row is mostly there for.
    Open,
    Back,

    Allow,
    AlwaysAllow,
    /// Allow it and calls like it for the rest of the session.
    ThisSession,
    /// Write what is about to be kept before it is.
    Edit,
    Deny,
    Reconnect,
    Trust,
    Forget,
    ConversationOnly,
    FilesOnly,
    Diff,
    Kill,
    /// Turn what the row stands for off, or on again.
    Switch,
    /// Ask again for what is shown.
    Refresh,
    /// Write a new one: a rule, a folder.
    Add,
    /// A rule to the next list: allow, ask, deny.
    MoveList,
    /// A rule from this project to all, or back.
    MoveScope,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Chord {
    code: KeyCode,
    mods: KeyModifiers,
}

const fn key(code: KeyCode) -> Chord {
    Chord { code, mods: KeyModifiers::NONE }
}

const fn ch(c: char) -> Chord {
    key(KeyCode::Char(c))
}

const fn ctrl(c: char) -> Chord {
    Chord { code: KeyCode::Char(c), mods: KeyModifiers::CONTROL }
}

const fn alt(code: KeyCode) -> Chord {
    Chord { code, mods: KeyModifiers::ALT }
}

const fn shift(code: KeyCode) -> Chord {
    Chord { code, mods: KeyModifiers::SHIFT }
}

impl Chord {
    /// The chord a key event is: shift is part of a character already,
    /// terminals disagree on how shift+tab arrives, and a letter key is the
    /// same key whichever layout is on. A letter held with ctrl or alt is
    /// that key whatever its case: without the kitty protocol ctrl+shift+p
    /// arrives as ctrl+P.
    fn of(key: KeyEvent) -> Self {
        let mods = key.modifiers & (KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SHIFT);
        match key.code {
            KeyCode::BackTab => Chord { code: KeyCode::BackTab, mods: mods - KeyModifiers::SHIFT },
            KeyCode::Tab if mods.contains(KeyModifiers::SHIFT) => Chord { code: KeyCode::BackTab, mods: mods - KeyModifiers::SHIFT },
            KeyCode::Char(c) if mods.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) => {
                let c = latin(c);
                Chord { code: KeyCode::Char(c.to_lowercase().next().unwrap_or(c)), mods: mods - KeyModifiers::SHIFT }
            }
            KeyCode::Char(c) => Chord { code: KeyCode::Char(latin(c)), mods: mods - KeyModifiers::SHIFT },
            code => Chord { code, mods },
        }
    }
}

/// The letter the key of `c` types in the Latin layout, for a letter of
/// the Russian one: keys are bound by where they are, so `ctrl+л` is
/// `ctrl+k` and `а` in a list is `f`. Anything else is itself.
pub fn latin(c: char) -> char {
    const RUSSIAN: &str = "йцукенгшщзфывапролдячсмить";
    const LATIN: &str = "qwertyuiopasdfghjklzxcvbnm";
    let lower = c.to_lowercase().next().unwrap_or(c);
    match RUSSIAN.chars().position(|r| r == lower).and_then(|i| LATIN.chars().nth(i)) {
        Some(l) if c.is_uppercase() => l.to_ascii_uppercase(),
        Some(l) => l,
        None => c,
    }
}

/// `key` as the Latin layout would send it, when it is a letter held with
/// ctrl or alt: such a key is a command, not something typed.
pub fn held(mut key: KeyEvent) -> KeyEvent {
    if let KeyCode::Char(c) = key.code
        && key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
    {
        key.code = KeyCode::Char(latin(c));
    }
    key
}

pub struct Binding {
    pub place: Place,
    /// Empty for a row that only documents something, like the mouse.
    chords: &'static [Chord],
    pub action: Option<Action>,
    /// The key as hints and `/help` write it.
    pub key: &'static str,
    /// What it does, in a word or two; empty keeps it out of hints and help.
    pub does: &'static str,
}

const fn bind(place: Place, chords: &'static [Chord], action: Action, key: &'static str, does: &'static str) -> Binding {
    Binding { place, chords, action: Some(action), key, does }
}

/// A key that works without a hint: an alias, or one too plain to tell.
const fn also(place: Place, chords: &'static [Chord], action: Action) -> Binding {
    Binding { place, chords, action: Some(action), key: "", does: "" }
}

/// A line of `/help` for something that is not looked up here.
const fn told(place: Place, key: &'static str, does: &'static str) -> Binding {
    Binding { place, chords: &[], action: None, key, does }
}

use Action as A;
use KeyCode as K;
use Place as P;

pub const BINDINGS: &[Binding] = &[
    bind(P::Prompt, &[key(K::Enter)], A::Send, "enter", "send"),
    bind(P::Prompt, &[shift(K::Enter), alt(K::Enter), ctrl('j')], A::Newline, "shift+enter", "newline"),
    bind(P::Prompt, &[key(K::Esc)], A::Stop, "esc", "stop the agent"),
    bind(P::Prompt, &[ctrl('c')], A::Cancel, "ctrl+c", "clear · quit"),
    bind(P::Prompt, &[key(K::BackTab)], A::CycleMode, "shift+tab", "permission mode"),
    bind(P::Prompt, &[ctrl('k')], A::Palette, "ctrl+k", "find anything"),
    bind(P::Prompt, &[ctrl('p')], A::Models, "ctrl+p", "switch model"),
    bind(P::Prompt, &[ctrl('t')], A::Effort, "ctrl+t", "effort"),
    bind(P::Prompt, &[ctrl('o')], A::ExpandTools, "ctrl+o", "all tool output"),
    bind(P::Prompt, &[ctrl('b')], A::SidePanel, "ctrl+b", "side panel"),
    bind(P::Prompt, &[ctrl('v')], A::PasteImage, "ctrl+v", "paste an image"),
    told(P::Prompt, "↑ ↓", "history"),
    bind(P::Prompt, &[key(K::PageUp)], A::ScrollUp, "pgup pgdn", "scroll"),
    also(P::Prompt, &[key(K::PageDown)], A::ScrollDown),
    bind(P::Prompt, &[alt(K::Up)], A::PrevPrompt, "alt+↑ ↓", "from prompt to prompt"),
    also(P::Prompt, &[alt(K::Down)], A::NextPrompt),
    bind(P::Prompt, &[ctrl('f')], A::Find, "ctrl+f", "search the transcript"),
    bind(P::Prompt, &[ctrl('g')], A::Editor, "ctrl+g", "write the prompt in $EDITOR"),
    also(P::Prompt, &[ctrl('d')], A::Quit),
    // A tab is not typed into the prompt: it completes a suggestion, when
    // there is one, and does nothing otherwise.
    also(P::Prompt, &[key(K::Tab)], A::Complete),
    told(P::Prompt, "click", "open one tool"),
    told(P::Prompt, "drag", "select and copy"),

    bind(P::Approval, &[key(K::Left)], A::Left, "← →", "choose"),
    also(P::Approval, &[key(K::Right), key(K::Tab)], A::Right),
    bind(P::Approval, &[key(K::Enter)], A::Open, "enter", "answer"),
    bind(P::Approval, &[ch('y')], A::Allow, "y", "allow"),
    bind(P::Approval, &[ch('a')], A::AlwaysAllow, "a", "always"),
    bind(P::Approval, &[ch('s')], A::ThisSession, "s", "this session only"),
    bind(P::Approval, &[ch('e')], A::Edit, "e", "edit the rules"),
    bind(P::Approval, &[ch('n'), key(K::Esc)], A::Deny, "n", "deny"),
    bind(P::Forced, &[key(K::Left)], A::Left, "← →", "choose"),
    also(P::Forced, &[key(K::Right), key(K::Tab)], A::Right),
    bind(P::Forced, &[key(K::Enter)], A::Open, "enter", "answer"),
    bind(P::Forced, &[ch('y')], A::Allow, "y", "allow"),
    bind(P::Forced, &[ch('n'), key(K::Esc)], A::Deny, "n", "deny"),

    bind(P::Commands, &[key(K::Up)], A::Up, "↑↓", "choose"),
    also(P::Commands, &[key(K::Down)], A::Down),
    bind(P::Commands, &[key(K::Enter)], A::Open, "enter", "run"),
    bind(P::Commands, &[key(K::Tab)], A::Complete, "tab", "complete"),

    also(P::List, &[key(K::Up), ctrl('p')], A::Up),
    also(P::List, &[key(K::Down), ctrl('n')], A::Down),
    also(P::List, &[key(K::PageUp)], A::PageUp),
    also(P::List, &[key(K::PageDown)], A::PageDown),
    also(P::List, &[key(K::Home)], A::First),
    also(P::List, &[key(K::End)], A::Last),
    bind(P::List, &[ch('f'), ch('/'), ctrl('f')], A::Filter, "f", "filter"),
    bind(P::List, &[key(K::Right), key(K::Tab)], A::NextTab, "← →", "tabs"),
    also(P::List, &[key(K::Left), key(K::BackTab)], A::PrevTab),
    also(P::List, &[ch('1')], A::Tab(0)),
    also(P::List, &[ch('2')], A::Tab(1)),
    also(P::List, &[ch('3')], A::Tab(2)),
    also(P::List, &[ch('4')], A::Tab(3)),
    also(P::List, &[ch('5')], A::Tab(4)),
    also(P::List, &[ch('6')], A::Tab(5)),
    also(P::List, &[ch('7')], A::Tab(6)),
    also(P::List, &[ch('8')], A::Tab(7)),
    also(P::List, &[ch('9')], A::Tab(8)),
    also(P::List, &[key(K::Enter)], A::Open),
    bind(P::List, &[key(K::Esc)], A::Back, "esc", "close"),

    also(P::Filter, &[key(K::Up), ctrl('p')], A::Up),
    also(P::Filter, &[key(K::Down), ctrl('n')], A::Down),
    also(P::Filter, &[key(K::PageUp)], A::PageUp),
    also(P::Filter, &[key(K::PageDown)], A::PageDown),
    // The box has no cursor to move, so the arrows still change the tab.
    also(P::Filter, &[key(K::Right), key(K::Tab)], A::NextTab),
    also(P::Filter, &[key(K::Left), key(K::BackTab)], A::PrevTab),
    also(P::Filter, &[ctrl('u')], A::ClearFilter),
    bind(P::Search, &[key(K::Enter)], A::Open, "enter", "search"),
    bind(P::Filter, &[key(K::Enter)], A::Open, "enter", "keep"),
    bind(P::Filter, &[key(K::Esc)], A::Back, "esc", "clear"),

    bind(P::Picker, &[key(K::Up), ctrl('p')], A::Up, "↑↓", "choose"),
    also(P::Picker, &[key(K::Down), ctrl('n')], A::Down),
    also(P::Picker, &[key(K::PageUp)], A::PageUp),
    also(P::Picker, &[key(K::PageDown)], A::PageDown),
    also(P::Picker, &[ctrl('u')], A::ClearFilter),
    bind(P::Picker, &[key(K::Enter)], A::Open, "enter", "pick"),
    bind(P::Picker, &[key(K::Esc)], A::Back, "esc", "close"),

    bind(P::Find, &[key(K::Enter), key(K::Down), ctrl('n'), ctrl('f')], A::Down, "enter", "next"),
    bind(P::Find, &[shift(K::Enter), key(K::Up), ctrl('p')], A::Up, "shift+enter", "previous"),
    also(P::Find, &[ctrl('u')], A::ClearFilter),
    bind(P::Find, &[key(K::Esc)], A::Back, "esc", "close"),

    bind(P::Pager, &[key(K::Up), ch('k')], A::Up, "↑↓", "scroll"),
    also(P::Pager, &[key(K::Down), ch('j'), key(K::Enter)], A::Down),
    bind(P::Pager, &[key(K::PageUp), ch('b')], A::PageUp, "pgup pgdn", "by the page"),
    also(P::Pager, &[key(K::PageDown), ch(' ')], A::PageDown),
    also(P::Pager, &[key(K::Home), ch('g')], A::First),
    also(P::Pager, &[key(K::End), ch('G')], A::Last),
    bind(P::Pager, &[key(K::Esc), ch('q')], A::Back, "esc", "close"),

    bind(P::Effort, &[key(K::Left), ch('h'), key(K::BackTab)], A::Left, "← →", "choose"),
    also(P::Effort, &[key(K::Right), ch('l'), key(K::Tab)], A::Right),
    bind(P::Effort, &[key(K::Enter)], A::Open, "enter", "set"),
    also(P::Effort, &[key(K::Home)], A::First),
    also(P::Effort, &[key(K::End)], A::Last),
    also(P::Effort, &[key(K::Esc)], A::Back),

    bind(P::Server, &[key(K::Enter), ch('r')], A::Reconnect, "enter", "reconnect"),
    bind(P::Server, &[ch(' '), ch('x')], A::Switch, "space", "off · on"),
    // Told by the line that says the project's are held back.
    also(P::Server, &[ch('t')], A::Trust),
    bind(P::Skill, &[key(K::Enter)], A::Open, "enter", "put /name in the prompt"),
    also(P::Agent, &[ch('t')], A::Trust),
    also(P::Hook, &[ch('t')], A::Trust),
    bind(P::Session, &[key(K::Enter)], A::Open, "enter", "resume"),
    bind(P::Mark, &[key(K::Enter)], A::Open, "enter", "go back"),
    bind(P::Mark, &[ch('c')], A::ConversationOnly, "c", "conversation"),
    bind(P::Mark, &[ch('r')], A::FilesOnly, "r", "files"),
    bind(P::Mark, &[ch('d')], A::Diff, "d", "diff"),
    bind(P::Fact, &[ch('d'), key(K::Delete)], A::Forget, "d", "forget"),
    bind(P::Trace, &[ch('d'), key(K::Delete)], A::Forget, "d", "forget"),
    bind(P::Command, &[key(K::Enter)], A::Open, "enter", "run"),
    bind(P::Task, &[key(K::Enter)], A::Open, "enter", "go to it"),
    bind(P::Shell, &[ch('k'), key(K::Delete)], A::Kill, "k", "kill"),
    bind(P::Found, &[key(K::Enter)], A::Open, "enter", "look at it"),
    told(P::Found, "f", "search again"),
    bind(P::Limit, &[key(K::Enter)], A::Open, "enter", "the vendor's usage page"),
    bind(P::Limit, &[ch('r')], A::Refresh, "r", "ask again"),
    bind(P::Offer, &[key(K::Enter), ch('y')], A::Open, "enter", "install"),
    bind(P::Offer, &[key(K::Esc), ch('n')], A::Back, "esc", "back"),

    bind(P::EditRule, &[key(K::Tab)], A::MoveList, "tab", "allow · ask · deny"),
    bind(P::EditRule, &[key(K::BackTab)], A::MoveScope, "shift+tab", "this project · all projects"),
    bind(P::Edit, &[key(K::Enter)], A::Open, "enter", "save"),
    also(P::Edit, &[ctrl('u')], A::ClearFilter),
    // Arrows, tabs and the filter are the list's; letters the row's.
    bind(P::Rule, &[ch('d'), key(K::Delete)], A::Forget, "d", "delete"),
    bind(P::Rule, &[ch('m')], A::MoveList, "m", "allow · ask · deny"),
    bind(P::Rule, &[ch('p')], A::MoveScope, "p", "this project · all projects"),
    bind(P::Rules, &[ch('a')], A::Add, "a", "add a rule"),
    bind(P::Toggle, &[key(K::Enter), ch(' ')], A::Switch, "space", "off · on"),
    bind(P::Entry, &[ch('d'), key(K::Delete)], A::Forget, "d", "delete"),
    bind(P::Entry, &[ch('a')], A::Add, "a", "add"),
    bind(P::AddTo, &[key(K::Enter), ch('a')], A::Add, "enter", "add"),
    bind(P::Edit, &[key(K::Esc)], A::Back, "esc", "cancel"),
];

/// What `key` does in the first of `places` that knows it.
pub fn action(places: &[Place], key: KeyEvent) -> Option<Action> {
    let chord = Chord::of(key);
    places.iter().find_map(|p| BINDINGS.iter().find(|b| b.place == *p && b.chords.contains(&chord))?.action)
}

/// The keys of `place` that are worth telling, with what they do in the
/// user's language; the keys keep their names.
pub fn told_in(place: Place) -> impl Iterator<Item = (&'static str, &'static str)> {
    BINDINGS
        .iter()
        .filter(move |b| b.place == place && !b.key.is_empty() && !b.does.is_empty())
        .map(|b| (b.key, crate::i18n::tr_static(b.does)))
}

/// One line of hints for `places`, the first ones first, as many as fit
/// in `width`: `enter resume · / filter · esc close`.
pub fn hint(places: &[Place], width: usize) -> String {
    let mut out = String::new();
    let mut told = Vec::new();
    for (key, does) in places.iter().flat_map(|p| told_in(*p)) {
        // The first place that knows a key is the one that answers it.
        if told.contains(&key) {
            continue;
        }
        told.push(key);
        let next = if out.is_empty() { format!("{key} {does}") } else { format!(" · {key} {does}") };
        if out.width() + next.width() > width {
            break;
        }
        out.push_str(&next);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn press(code: KeyCode, mods: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, mods)
    }

    #[test]
    fn keys_are_told_apart_by_their_modifiers_and_their_place() {
        let none = KeyModifiers::NONE;
        assert_eq!(action(&[P::Prompt], press(K::Enter, none)), Some(A::Send));
        assert_eq!(action(&[P::Prompt], press(K::Enter, KeyModifiers::SHIFT)), Some(A::Newline));
        assert_eq!(action(&[P::Prompt], press(K::Char('p'), KeyModifiers::CONTROL)), Some(A::Models));
        assert_eq!(action(&[P::Prompt], press(K::Char('p'), none)), None, "a letter is typed");
        // ctrl+shift+p as a terminal without the kitty protocol sends it, and as one with it.
        assert_eq!(action(&[P::Prompt], press(K::Char('P'), KeyModifiers::CONTROL | KeyModifiers::SHIFT)), Some(A::Models));
        assert_eq!(action(&[P::Prompt], press(K::Char('p'), KeyModifiers::CONTROL | KeyModifiers::SHIFT)), Some(A::Models));
        assert_eq!(action(&[P::Prompt], press(K::Char('K'), KeyModifiers::CONTROL)), Some(A::Palette), "caps lock on");
        assert_eq!(action(&[P::Prompt], press(K::Char('Л'), KeyModifiers::CONTROL | KeyModifiers::SHIFT)), Some(A::Palette));
        // Both of the ways terminals send shift+tab.
        assert_eq!(action(&[P::Prompt], press(K::BackTab, KeyModifiers::SHIFT)), Some(A::CycleMode));
        assert_eq!(action(&[P::Prompt], press(K::Tab, KeyModifiers::SHIFT)), Some(A::CycleMode));
        assert_eq!(action(&[P::Prompt], press(K::Tab, none)), Some(A::Complete), "a tab is not typed");
        // A capital or a shifted sign is the character it is.
        assert_eq!(action(&[P::List], press(K::Char('/'), KeyModifiers::SHIFT)), Some(A::Filter));
        assert_eq!(action(&[P::List], press(K::Char('f'), none)), Some(A::Filter));
        assert_eq!(action(&[P::List], press(K::Right, none)), Some(A::NextTab));
        // The row's own keys come before the list's.
        assert_eq!(action(&[P::Server, P::List], press(K::Enter, none)), Some(A::Reconnect));
        assert_eq!(action(&[P::Fact, P::List], press(K::Enter, none)), Some(A::Open));
        assert_eq!(action(&[P::Fact, P::List], press(K::Char('d'), none)), Some(A::Forget));
    }

    #[test]
    fn no_place_binds_a_key_twice() {
        for (i, a) in BINDINGS.iter().enumerate() {
            for b in &BINDINGS[i + 1..] {
                let twice = a.place == b.place && a.chords.iter().any(|c| b.chords.contains(c));
                assert!(!twice, "{:?}: {:?} and {:?} share a key", a.place, a.action, b.action);
            }
        }
    }

    #[test]
    fn hints_keep_to_the_width_and_start_with_the_row() {
        assert_eq!(hint(&[P::Session, P::List], 80), "enter resume · f filter · ← → tabs · esc close");
        assert_eq!(hint(&[P::Session, P::List], 30), "enter resume · f filter");
    }

    #[test]
    fn hints_speak_russian_and_keep_the_key_names() {
        let _ru = crate::i18n::scoped(crate::i18n::Lang::Ru);
        assert_eq!(hint(&[P::Session, P::List], 80), "enter продолжить · f фильтр · ← → вкладки · esc закрыть");
        let untold: Vec<&str> = BINDINGS.iter().filter(|b| !b.does.is_empty() && crate::i18n::tr_static(b.does) == b.does).map(|b| b.does).collect();
        assert!(untold.is_empty(), "no Russian for {untold:?}");
    }

    #[test]
    fn keys_are_the_same_keys_in_the_russian_layout() {
        let none = KeyModifiers::NONE;
        assert_eq!(action(&[P::Prompt], press(K::Char('л'), KeyModifiers::CONTROL)), Some(A::Palette), "ctrl+л is ctrl+k");
        assert_eq!(action(&[P::List], press(K::Char('а'), none)), Some(A::Filter), "а is on the f key");
        assert_eq!(action(&[P::Approval], press(K::Char('н'), none)), Some(A::Allow));
        assert_eq!(action(&[P::Pager], press(K::Char('П'), KeyModifiers::SHIFT)), Some(A::Last), "capitals too: П is G");
        assert_eq!(action(&[P::Prompt], press(K::Char('л'), none)), None, "a letter typed at the prompt is the letter");
        assert_eq!(held(press(K::Char('ф'), KeyModifiers::CONTROL)).code, K::Char('a'));
        assert_eq!(held(press(K::Char('ф'), none)).code, K::Char('ф'), "what is typed stays as typed");
        assert_eq!((latin('ю'), latin('q'), latin('7')), ('ю', 'q', '7'), "what has no letter key in the other layout is itself");
    }
}
