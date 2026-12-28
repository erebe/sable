//! Inspect changes without locking a running sandbox.

use super::changes_view::{self, Source};
use crate::{changes, cli::ChangeSelection, store::Store};
use anyhow::Result;
use std::io::{self, IsTerminal};

/// Browse the changes in a terminal. Pipes, scripts and hooks get one change per line.
pub(super) fn run(store: &Store, selection: ChangeSelection, plain: bool) -> Result<()> {
    if !plain && io::stdin().is_terminal() && io::stdout().is_terminal() {
        changes_view::browse(store, &selection.name, &selection.filter, Source::Inspect)?;
        return Ok(());
    }
    let upper = store.inspect_upper(&selection.name)?;
    changes::print(&changes::scan(&upper, &selection.filter)?);
    Ok(())
}
