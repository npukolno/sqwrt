//! `/lang`: the language sqwrt speaks to the user, picked from the list of
//! them or named, and kept in the user's settings for the next runs.

use super::*;
use crate::i18n::{self, Lang};

impl App {
    /// The languages, each by its own name, in a small chooser of the
    /// palette's kind, called in both: the one spoken now marked and
    /// selected. Picking one runs `/lang <code>`.
    pub(super) fn open_lang(&mut self) {
        let now = i18n::get();
        let items = Lang::ALL
            .iter()
            .map(|&lang| PaletteItem {
                kind: "",
                label: lang.name().to_owned(),
                note: if lang == now { "●".to_owned() } else { String::new() },
                pick: Pick::Command(format!("/lang {}", lang.code())),
            })
            .collect();
        // Both names, so it is found whichever is spoken now.
        let mut palette = Palette::new(items).titled("Язык / Language", t!("a language…"));
        palette.selected = Lang::ALL.iter().position(|l| *l == now).unwrap_or(0);
        self.overlay = Some(Overlay::Palette(palette));
    }

    /// `/lang ru`, `/lang en`, or a language by its name.
    pub(super) fn lang_command(&mut self, arg: &str) {
        let named = Lang::ALL.into_iter().find(|l| l.name().to_lowercase() == arg.to_lowercase());
        match named.or_else(|| Lang::parse(arg)) {
            Some(lang) => self.set_lang(lang),
            None => {
                let known: Vec<String> = Lang::ALL.iter().map(|l| format!("{} ({})", l.code(), l.name())).collect();
                self.toast(t!("no language `{}` · {}", arg, known.join(", ")), Level::Error)
            }
        }
    }

    /// Speak `lang` from now on, and keep it in settings.json. A file that
    /// cannot be changed (broken, or not writable) leaves the language
    /// changed for this run, and says why it was not kept.
    pub(super) fn set_lang(&mut self, lang: Lang) {
        i18n::set(lang);
        let saved = crate::settings::update(self.store.dir(), |root| {
            root.insert("lang".into(), lang.code().into());
        });
        // What was laid out in the old language is laid out again.
        self.cache.clear();
        self.stamp += 1;
        // Said in the new language.
        match saved {
            Ok(()) => self.toast(t!("Language: {}", lang.name()), Level::Info),
            Err(e) => self.toast(t!("Language: {} for this run · not saved: {}", lang.name(), tr(&format!("{e:#}"))), Level::Error),
        }
    }
}
