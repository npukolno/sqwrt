//! The Russian for what sqwrt says, a file per part of the harness so that
//! each part keeps its own. English text is the key; see `i18n`'s comment
//! for templates and plurals.

mod app;
mod cli;
mod core;
mod permissions;
mod tui;

pub(super) const TABLES: &[&[(&str, &str)]] = &[tui::T, app::T, cli::T, core::T, permissions::T];
