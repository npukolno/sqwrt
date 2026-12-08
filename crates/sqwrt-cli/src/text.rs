//! Small helpers for what the commands write out: one-line text cut to
//! fit, and the clock as they tell it.

use std::time::{SystemTime, UNIX_EPOCH};

use crate::i18n::{plural, t};

/// One line, single spaces.
pub fn squash(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// `s` in at most `max` characters, the last of them `…` when some were cut.
pub fn cut(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_owned();
    }
    let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// Unix seconds.
pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// `42s ago`, `5m ago`, `3h ago`, `2d ago`.
pub fn ago(t: SystemTime) -> String {
    age(SystemTime::now().duration_since(t).map_or(0, |d| d.as_secs()))
}

/// [`ago`] for an age in seconds, in the user's language.
pub fn age(s: u64) -> String {
    match s {
        0..60 => t!("just now").into(),
        60..3600 => t!("{}m ago", s / 60),
        3600..86400 => t!("{}h ago", s / 3600),
        // Russian spells the days out: 1 день, 2 дня, 5 дней.
        _ => plural(s / 86400, "{}d ago", "{}d ago"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cut_keeps_what_fits_and_marks_what_does_not() {
        assert_eq!(cut("short", 5), "short");
        assert_eq!(cut("longer", 5), "long…");
        assert_eq!(cut("ééééé", 3), "éé…", "characters, not bytes");
        assert_eq!(squash(" a\n\tb  c "), "a b c");
        assert_eq!((age(59), age(60), age(7200), age(200_000)), ("just now".into(), "1m ago".into(), "2h ago".into(), "2d ago".into()));
    }

    #[test]
    fn ages_in_russian() {
        let _ru = crate::i18n::scoped(crate::i18n::Lang::Ru);
        assert_eq!([age(5), age(300), age(7200)], ["только что", "5 мин назад", "2 ч назад"]);
        assert_eq!([age(86_400), age(3 * 86_400), age(5 * 86_400), age(21 * 86_400)], ["1 день назад", "3 дня назад", "5 дней назад", "21 день назад"]);
    }
}
