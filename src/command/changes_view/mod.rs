//! Browse the changes of a sandbox as a tree, and merge them from the browser.
//!
//! `sbl diff` opens it read-only, without the sandbox lock. `sbl merge` opens it
//! with a `Merger` that holds the lock for the whole session.

mod mapping;
mod model;
mod pager;
mod screen;
mod tui;

use super::merge::Merger;
use crate::{changes, store::Store};
use anyhow::{Context, Result};
use mapping::Mapping;
use model::Entry;
use screen::{Mode, Screen};
use std::path::Path;

/// What the browser reads the changes from, and whether it may merge them.
pub(super) enum Source<'a> {
    /// Read a sandbox that may be running, see `Store::inspect_upper`, and open
    /// it only for each merge.
    Inspect,
    /// Merge through a locked sandbox. Forcing skips the conflict check.
    Merge { merger: &'a mut Merger, force: bool },
}

/// Browse the changes under `scope` until the user quits, and return how many
/// host paths were merged.
pub(super) fn browse(store: &Store, name: &str, scope: &Path, source: Source) -> Result<usize> {
    let (upper, mode) = match &source {
        Source::Inspect => (store.inspect_upper(name)?, Mode::Diff),
        Source::Merge { merger, .. } => (merger.upper(), Mode::Merge),
    };
    let config = store.inspect_config(name)?;
    // Scan first, so a broken overlay reports its error on a normal screen.
    let (entries, mapping) = load(&upper, scope, &config)?;
    let mut screen = Screen::new(mode, name, scope, entries, mapping);
    if let Source::Merge { force, .. } = &source {
        screen.force = *force;
    }
    super::tui::session(|terminal| tui::run(terminal, screen, store, &upper, &config, source))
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
