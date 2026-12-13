//! Inspect changes without locking a running sandbox.

use crate::{changes, cli::ChangeSelection, store::Store};
use anyhow::Result;

pub(super) fn run(store: &Store, selection: ChangeSelection) -> Result<()> {
    let upper = store.inspect_upper(&selection.name)?;
    changes::print(&changes::scan(&upper, &selection.filter)?);
    Ok(())
}
