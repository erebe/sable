//! Browse the changes of a sandbox as a tree, and merge them from the browser.
//!
//! `sbl diff` and interactive `sbl merge` read without the sandbox lock and open the
//! sandbox only for each merge.

mod destination;
mod mapping;
mod model;
mod pager;
mod screen;
mod tui;

use crate::{changes, store::Store};
use anyhow::{Context, Result};
use mapping::Mapping;
use model::Entry;
use screen::Screen;
use std::path::Path;

/// Browse the changes under `scope` of a sandbox that may be running, see
/// `Store::inspect_upper`, until the user quits.
pub(super) fn browse(store: &Store, name: &str, scope: &Path) -> Result<()> {
    let upper = store.inspect_upper(name)?;
    let config = store.inspect_config(name)?;
    // Scan first, so a broken overlay reports its error on a normal screen.
    let (entries, mapping) = load(&upper, scope, &config)?;
    let screen = Screen::new(name, scope, entries, mapping);
    super::tui::session(|terminal| tui::run(terminal, screen, store, &upper, &config))
        .context("browsing sandbox changes")
}

/// Scan the changes and attach their sandbox paths. A saved layout that cannot be
/// read only disables the sandbox paths.
fn load(
    upper: &Path,
    scope: &Path,
    config: &Path,
) -> Result<(Vec<Entry>, Result<Mapping, String>)> {
    let changes = changes::scan(upper, scope)?;
    let mapping = Mapping::load(config).map_err(|error| format!("{error:#}"));
    let entries = model::entries(changes, mapping.as_ref().unwrap_or(&Mapping::default()));
    Ok((entries, mapping))
}
