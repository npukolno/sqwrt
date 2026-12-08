//! The Discover tab: asking the catalogs, looking at what they have, and
//! installing it once it was shown.

use super::*;
use crate::market;
use crate::tui::screen::{Discover, Found, Looking, Offer};

impl App {
    fn discover(&mut self) -> Option<&mut Discover> {
        match &mut self.overlay {
            Some(Overlay::Screen(s)) if s.current() == Tab::Discover => Some(&mut s.discover),
            _ => None,
        }
    }

    /// Ask skills.sh and the MCP registry for what is in the search box.
    pub(super) fn ask_catalogs(&mut self) {
        let Some(Overlay::Screen(s)) = &mut self.overlay else { return };
        let query = s.list().query.trim().to_owned();
        if query.is_empty() {
            return;
        }
        s.discover.asking = Some(query.clone());
        s.discover.errors.clear();
        // Tests answer for the catalogs themselves.
        if cfg!(test) {
            return;
        }
        let bg = self.bg_tx.clone();
        tokio::spawn(async move {
            let (skills, servers) = tokio::join!(market::skills::search(&query), market::servers::search(&query));
            let said = |e: anyhow::Error| tr(&format!("{e:#}")).into_owned();
            let _ = bg.send(Bg::Found { query, skills: skills.map_err(said), servers: servers.map_err(said) });
        });
    }

    /// The catalogs answered; an answer to an earlier question is dropped.
    pub(super) fn found(
        &mut self,
        query: String,
        skills: Result<Vec<market::skills::Listed>, String>,
        servers: Result<Vec<market::servers::Listed>, String>,
    ) {
        let Some(Overlay::Screen(s)) = &mut self.overlay else { return };
        if s.discover.asking.as_deref() != Some(query.as_str()) {
            return;
        }
        let d = &mut s.discover;
        d.asking = None;
        d.asked = Some(query);
        d.found.clear();
        d.errors.clear();
        match skills {
            Ok(list) => d.found.extend(list.into_iter().map(Found::Skill)),
            Err(e) => d.errors.push(e),
        }
        match servers {
            Ok(list) => d.found.extend(list.into_iter().map(Found::Server)),
            Err(e) => d.errors.push(e),
        }
        if s.current() == Tab::Discover {
            s.list_mut().refilter();
        }
    }

    /// Fetch what installing a found thing comes to, to show it first.
    pub(super) fn look_at(&mut self, i: usize) {
        let store = self.store.clone();
        let bg = self.bg_tx.clone();
        let Some(d) = self.discover() else { return };
        let Some(found) = d.found.get(i).cloned() else { return };
        let said = |e: anyhow::Error| tr(&format!("{e:#}")).into_owned();
        match found {
            Found::Skill(skill) => {
                d.looking = Some(Looking::Fetching(t!("fetching {}…", skill.source)));
                if cfg!(test) {
                    return;
                }
                // It clones a repository.
                tokio::task::spawn_blocking(move || {
                    let result = market::skills::offer(&store, &skill.source, &[skill.name], false, false, None);
                    let _ = bg.send(Bg::Offered { result: result.map(Offer::Skills).map_err(said) });
                });
            }
            Found::Server(server) => {
                d.looking = Some(Looking::Fetching(t!("asking the registry about {}…", server.name)));
                if cfg!(test) {
                    return;
                }
                tokio::spawn(async move {
                    let result = market::servers::offer(&store, &server.name, None, false, false, &[]).await;
                    let _ = bg.send(Bg::Offered { result: result.map(Offer::Server).map_err(said) });
                });
            }
        }
    }

    /// What it comes to is here; dropped when nobody waits for it any more.
    pub(super) fn offered(&mut self, result: Result<Offer, String>) {
        if let Some(d) = self.discover()
            && matches!(d.looking, Some(Looking::Fetching(_)))
        {
            d.looking = Some(match result {
                Ok(offer) => Looking::At(offer),
                Err(e) => Looking::Failed(e),
            });
        }
    }

    /// Install what is being looked at.
    pub(super) fn install(&mut self) {
        let Some(d) = self.discover() else { return };
        let Some(Looking::At(offer)) = &d.looking else { return };
        let done = match offer {
            Offer::Skills(o) => o.accept().map(|()| {
                let names = o.names();
                t!("installed {} · /{} runs it", names.join(", "), names.first().copied().unwrap_or_default())
            }),
            // Sessions are given their servers when sqwrt starts.
            Offer::Server(o) => o.accept().map(|()| t!("added `{}` to {} · it starts with the next sqwrt", o.key, o.path.display())),
        };
        match done {
            Ok(said) => {
                d.looking = None;
                self.rediscover();
                self.toast(said, Level::Info);
            }
            Err(e) => d.looking = Some(Looking::Failed(tr(&format!("{e:#}")).into_owned())),
        }
    }
}
