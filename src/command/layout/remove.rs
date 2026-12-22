//! Remove a saved explicit mount by sandbox destination or confirmed tree selection.

use crate::{command::launch, store::Store, utils::mounts::Entry};
use anyhow::{Context, Result, ensure};
use std::path::Path;

/// The CLI addresses a destination, whereas the tree can select a specific layer.
pub(super) enum Target<'a> {
    Destination(&'a Path),
    Selected { index: usize, snapshot: &'a [Entry] },
}

impl Target<'_> {
    fn index(self, name: &str, entries: &[Entry]) -> Result<usize> {
        match self {
            Self::Destination(dst) => entries
                .iter()
                .rposition(|entry| entry.path == dst)
                .with_context(|| {
                    format!(
                        "sandbox {name} has no explicit mount at {} (see 'sbl layout view {name}')",
                        dst.display()
                    )
                }),
            Self::Selected { index, snapshot } => {
                // The user may have spent minutes browsing without holding a lock.
                ensure!(
                    entries == snapshot && index < entries.len(),
                    "layout changed; reopen the view before deleting"
                );
                Ok(index)
            }
        }
    }
}

/// Resolve the target under the config lock, then drop exactly one entry.
pub(super) fn run(store: &Store, name: &str, target: Target<'_>) -> Result<()> {
    let sandbox = store.open_for_layout(name)?;
    let mut plan = launch::load_config(&sandbox)?;
    let index = target.index(name, &plan.extra.entries)?;
    plan.extra.entries.remove(index);
    // Leave the remaining sources to the next launch, which rechecks them all: the
    // mount being removed may be the one whose source no longer exists.
    launch::replace_config(&sandbox, &plan).context("saving sandbox config")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{command::layout::tests::entry, utils::mounts::EntryKind};

    #[test]
    fn selection_identifies_the_exact_layer_and_rejects_stale_snapshots() -> Result<()> {
        let entries = [
            entry(
                "/app",
                EntryKind::Bind {
                    src: "/host".into(),
                },
            ),
            entry("/app", EntryKind::Tmpfs { mode: None }),
        ];
        let selected = || Target::Selected {
            index: 0,
            snapshot: &entries,
        };
        assert_eq!(selected().index("demo", &entries)?, 0);
        assert_eq!(
            Target::Destination(Path::new("/app")).index("demo", &entries)?,
            1
        );
        assert!(selected().index("demo", &entries[1..]).is_err());
        Ok(())
    }
}
