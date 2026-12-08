//! The language sqwrt speaks to the user: English, or Russian.
//!
//! English text is its own key, as with gettext: code says what it says in
//! English and wraps it where it reaches the user, and `ru/` holds the
//! Russian for it. What reaches the model (prompts, tool descriptions and
//! results) stays English.
//!
//! - `t!("wrote {}", path)`: a literal, filled in. The Russian may put the
//!   pieces in another order with `{0}`, `{1}`.
//! - `tr(text)`: text made elsewhere (an error from a provider, a reason
//!   from the auto-mode rules), looked up whole, else against the
//!   templates (`"writes outside the project: {}"`).
//! - `plural(n, "{} file", "{} files")`: the Russian entry for the second
//!   holds three forms, `"{} файл|{} файла|{} файлов"`.
//! - `tr_static`: for a `&'static str`, whole text only.
//!
//! The language is `SQWRT_LANG`, else `"lang"` in settings.json, else the
//! system's (`LC_ALL`, `LC_MESSAGES`, `LANG`), else English; `/lang`
//! changes it and saves it.

mod ru;

use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::fmt::Display;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU8, Ordering};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Lang {
    #[default]
    En,
    Ru,
}

impl Lang {
    pub const ALL: [Lang; 2] = [Lang::En, Lang::Ru];

    pub fn code(self) -> &'static str {
        match self {
            Lang::En => "en",
            Lang::Ru => "ru",
        }
    }

    /// The language's name in itself.
    pub fn name(self) -> &'static str {
        match self {
            Lang::En => "English",
            Lang::Ru => "Русский",
        }
    }

    /// `ru`, `RU`, `ru_RU.UTF-8`, `ru-RU`, `en_US`…; `C` and `POSIX` are English.
    pub fn parse(s: &str) -> Option<Lang> {
        let code = s.split(['_', '-', '.', '@']).next()?.to_ascii_lowercase();
        match code.as_str() {
            "ru" | "russian" => Some(Lang::Ru),
            "en" | "english" | "c" | "posix" => Some(Lang::En),
            _ => None,
        }
    }
}

static LANG: AtomicU8 = AtomicU8::new(0);

thread_local! {
    /// A test's language, so tests on other threads keep English.
    static SCOPED: Cell<Option<Lang>> = const { Cell::new(None) };
    static FOUND: RefCell<HashMap<String, Option<String>>> = RefCell::new(HashMap::new());
}

pub fn get() -> Lang {
    SCOPED.with(Cell::get).unwrap_or(match LANG.load(Ordering::Relaxed) {
        1 => Lang::Ru,
        _ => Lang::En,
    })
}

/// The language from now on. In tests, for this thread only: `/lang` in
/// one test must not change what the others read.
pub fn set(lang: Lang) {
    if cfg!(test) {
        return SCOPED.with(|s| s.set(Some(lang)));
    }
    LANG.store(lang as u8, Ordering::Relaxed);
}

/// The language at the start: see the module's comment.
pub fn init(saved: Option<Lang>) {
    set(chosen(saved).0);
}

/// Where the language came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// `SQWRT_LANG`.
    Env,
    /// `"lang"` in settings.json.
    Settings,
    /// The system's: the variable and its value.
    System(&'static str, String),
    /// Nothing said: English.
    Default,
}

/// The language `init` picks given the saved one, and why.
pub fn chosen(saved: Option<Lang>) -> (Lang, Source) {
    let env = |var: &str| std::env::var(var).ok().filter(|v| !v.is_empty());
    if let Some(lang) = env("SQWRT_LANG").and_then(|v| Lang::parse(&v)) {
        return (lang, Source::Env);
    }
    if let Some(lang) = saved {
        return (lang, Source::Settings);
    }
    // The first of them that is set says, as the C library reads them.
    let system = ["LC_ALL", "LC_MESSAGES", "LANG"].into_iter().find_map(|var| env(var).map(|v| (var, v)));
    match system.and_then(|(var, v)| Some((Lang::parse(&v)?, var, v))) {
        Some((lang, var, v)) => (lang, Source::System(var, v)),
        None => (Lang::default(), Source::Default),
    }
}

/// Speaks `lang` on this thread until dropped. For tests.
#[cfg(test)]
pub fn scoped(lang: Lang) -> Scoped {
    Scoped(SCOPED.with(|s| s.replace(Some(lang))))
}

#[cfg(test)]
pub struct Scoped(Option<Lang>);

#[cfg(test)]
impl Drop for Scoped {
    fn drop(&mut self) {
        SCOPED.with(|s| s.set(self.0));
    }
}

struct Table {
    whole: HashMap<&'static str, &'static str>,
    /// English templates split at their `{}`, longest text first.
    templates: Vec<(Vec<&'static str>, &'static str)>,
}

fn table() -> &'static Table {
    static TABLE: OnceLock<Table> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut whole = HashMap::new();
        let mut templates = Vec::new();
        for &(en, ru) in ru::TABLES.iter().flat_map(|t| t.iter()) {
            whole.insert(en, ru);
            // A plural's three forms are for `plural`, not for matching.
            if en.contains("{}") && !ru.contains('|') {
                templates.push((en.split("{}").collect::<Vec<_>>(), ru));
            }
        }
        templates.sort_by_key(|(parts, _): &(Vec<&str>, _)| std::cmp::Reverse(parts.iter().map(|p| p.len()).sum::<usize>()));
        Table { whole, templates }
    })
}

/// The Russian for a literal, whole: the literal itself in English or
/// when there is none.
pub fn tr_static(en: &'static str) -> &'static str {
    match get() {
        Lang::En => en,
        Lang::Ru => table().whole.get(en).copied().unwrap_or(en),
    }
}

/// Text made elsewhere, in the user's language: see the module's comment.
pub fn tr(en: &str) -> Cow<'_, str> {
    if get() == Lang::En || en.is_empty() {
        return Cow::Borrowed(en);
    }
    let table = table();
    if let Some(ru) = table.whole.get(en) {
        return Cow::Borrowed(ru);
    }
    if let Some(hit) = FOUND.with(|found| found.borrow().get(en).cloned()) {
        return hit.map_or(Cow::Borrowed(en), Cow::Owned);
    }
    // Outside the cache's borrow: the pieces are looked up the same way.
    let hit = table.templates.iter().find_map(|(parts, ru)| {
        let args = matches(parts, en)?;
        let args: Vec<Cow<str>> = args.into_iter().map(tr).collect();
        Some(fill(ru, &args.iter().map(|a| a as &dyn Display).collect::<Vec<_>>()))
    });
    FOUND.with(|found| {
        let mut found = found.borrow_mut();
        if found.len() > 4096 {
            found.clear();
        }
        found.insert(en.to_owned(), hit.clone());
    });
    hit.map_or(Cow::Borrowed(en), Cow::Owned)
}

/// What stands in each `{}` of a template split at them, if `text` is one
/// of its kind.
fn matches<'a>(parts: &[&str], text: &'a str) -> Option<Vec<&'a str>> {
    let (first, rest) = parts.split_first()?;
    let (last, middle) = rest.split_last()?;
    let mut at = text.strip_prefix(first)?;
    at = at.strip_suffix(last)?;
    let mut args = Vec::new();
    for part in middle {
        // A part that is empty would match anywhere: two `{}` side by side
        // cannot be told apart.
        if part.is_empty() {
            return None;
        }
        let i = at.find(part)?;
        args.push(&at[..i]);
        at = &at[i + part.len()..];
    }
    args.push(at);
    // An argument that is empty is no argument: "wrote " is not "wrote {}".
    args.iter().all(|a| !a.is_empty()).then_some(args)
}

/// `template` with `{}` filled in order and `{0}`, `{1}` by place.
pub fn fill(template: &str, args: &[&dyn Display]) -> String {
    let mut out = String::with_capacity(template.len() + 16);
    let (mut next, mut rest) = (0, template);
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        let close = after.find('}').filter(|&c| after[..c].chars().all(|ch| ch.is_ascii_digit()));
        match close {
            Some(c) => {
                let index = if c == 0 {
                    next += 1;
                    next - 1
                } else {
                    after[..c].parse().unwrap_or(usize::MAX)
                };
                match args.get(index) {
                    Some(arg) => out.push_str(&arg.to_string()),
                    None => out.push_str(&rest[open..open + c + 2]),
                }
                rest = &after[c + 1..];
            }
            None => {
                out.push('{');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// A count with its word: `one` and `many` say it in English, and the
/// Russian entry for `many` holds the three Russian forms.
pub fn plural(n: u64, one: &'static str, many: &'static str) -> String {
    let template = match get() {
        Lang::En => (if n == 1 { one } else { many }).to_owned(),
        Lang::Ru => match table().whole.get(many) {
            Some(ru) => {
                let forms: Vec<&str> = ru.split('|').collect();
                forms.get(ru_form(n)).or(forms.last()).copied().unwrap_or(many).to_owned()
            }
            None => (if n == 1 { one } else { many }).to_owned(),
        },
    };
    fill(&template, &[&n])
}

/// Which of the three Russian forms a count takes: 1 файл, 2 файла, 5 файлов.
fn ru_form(n: u64) -> usize {
    match (n % 10, n % 100) {
        (1, h) if h != 11 => 0,
        (2..=4, h) if !(12..=14).contains(&h) => 1,
        _ => 2,
    }
}

/// `t!("literal")` is [`tr_static`]; `t!("wrote {}", path)` fills the
/// literal in the user's language.
macro_rules! t {
    ($en:literal) => {
        $crate::i18n::tr_static($en)
    };
    ($en:literal, $($arg:expr),+ $(,)?) => {
        $crate::i18n::fill($crate::i18n::tr_static($en), &[$(&$arg as &dyn std::fmt::Display),+])
    };
}
pub(crate) use t;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn english_is_left_alone() {
        let _en = scoped(Lang::En);
        assert_eq!(tr("anything at all"), "anything at all");
        assert_eq!(fill("wrote {} in {}", &[&"a.md", &3]), "wrote a.md in 3");
        assert_eq!(plural(1, "{} file", "{} files"), "1 file");
        assert_eq!(plural(2, "{} file", "{} files"), "2 files");
    }

    #[test]
    fn templates_and_places() {
        assert_eq!(fill("{1} then {0}, {}", &[&"a", &"b"]), "b then a, a");
        assert_eq!(fill("{ \"json\": {} }", &[&1]), "{ \"json\": 1 }");
        assert_eq!(fill("{9}", &[&1]), "{9}");
        assert_eq!(matches(&["writes outside the project: ", ""], "writes outside the project: /etc/x"), Some(vec!["/etc/x"]));
        assert_eq!(matches(&["", " of ", ""], "3 of 5"), Some(vec!["3", "5"]));
        assert_eq!(matches(&["wrote ", ""], "wrote "), None);
        assert_eq!(matches(&["a", "", "b"], "axyb"), None);
    }

    #[test]
    fn russian_plurals() {
        let _ru = scoped(Lang::Ru);
        // An entry the tables need not have: falls back to the English forms.
        assert_eq!(plural(3, "{} zork", "{} zorks"), "3 zorks");
        let forms = |n| {
            let forms = ["{} файл", "{} файла", "{} файлов"];
            fill(forms[ru_form(n)], &[&n])
        };
        assert_eq!([forms(1), forms(2), forms(5), forms(11), forms(21), forms(22), forms(112)], [
            "1 файл", "2 файла", "5 файлов", "11 файлов", "21 файл", "22 файла", "112 файлов"
        ]);
    }

    #[test]
    fn the_tables_agree_with_themselves() {
        let mut seen: HashMap<&str, &str> = HashMap::new();
        for &(en, ru) in ru::TABLES.iter().flat_map(|t| t.iter()) {
            if let Some(before) = seen.insert(en, ru) {
                assert_eq!(before, ru, "two Russian texts for {en:?}");
            }
            let holes = |s: &str| s.matches("{}").count() + (0..10).filter(|i| s.contains(&format!("{{{i}}}"))).count();
            let forms: Vec<&str> = ru.split('|').collect();
            assert!(forms.len() == 1 || forms.len() == 3, "{en:?}: one form or three, not {}", forms.len());
            for form in forms {
                // `{0}` and `{}` may both stand for the first argument; what
                // matters is that no form asks for more than English gives.
                assert!(holes(form) <= holes(en).max(1) || holes(en) == 0 && holes(form) == 0, "{en:?} -> {form:?}");
            }
            assert!(!en.contains("{}{}"), "{en:?}: two holes side by side cannot be matched");
        }
    }

    #[test]
    fn languages_by_name() {
        assert_eq!(Lang::parse("ru_RU.UTF-8"), Some(Lang::Ru));
        assert_eq!(Lang::parse("en-US"), Some(Lang::En));
        assert_eq!(Lang::parse("C"), Some(Lang::En));
        assert_eq!(Lang::parse("de_DE"), None);
    }
}
