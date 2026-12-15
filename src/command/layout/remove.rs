//! Remove a saved explicit mount by sandbox destination.

use crate::{command::launch, store::Store};
use anyhow::{Context, Result, bail};
use std::path::Path;

/// Drop the last mount applied at this exact destination.
pub fn run(store: &Store, name: &str, dst: &Path) -> Result<()> {
    let sandbox = store.open_for_layout(name)?;
    let mut plan = launch::load_config(&sandbox)?;
    // Later mounts cover earlier ones at the same destination.
    let Some(index) = plan
        .extra
        .entries
        .iter()
        .rposition(|entry| entry.path == dst)
    else {
        bail!(
            "sandbox {name} has no explicit mount at {} (see 'sbl layout list {name}')",
            dst.display()
        );
    };
    plan.extra.entries.remove(index);
    // Leave the remaining sources to the next launch, which rechecks them all: the
    // mount being removed may be the one whose source no longer exists.
    launch::replace_config(&sandbox, &plan).context("saving sandbox config")
}
