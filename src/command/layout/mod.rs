//! Inspect all saved mounts and change the explicit mounts of a sandbox.
//!
//! Changes only rewrite `config.yaml`, so they apply from the next launch. The
//! automatic mounts discovered at creation stay as saved.

mod add;
mod mount_table;
mod remove;
mod view;

use crate::{cli::LayoutCommand, store::Store};
use anyhow::Result;

/// Dispatch a saved layout command.
pub(super) fn run(store: &Store, command: LayoutCommand) -> Result<()> {
    match command {
        LayoutCommand::View { name, plain } => view::run(store, &name, plain),
        LayoutCommand::Add {
            name,
            r#type,
            path,
            dst,
        } => add::run(store, &name, r#type, path, dst),
        LayoutCommand::Remove { name, dst } => {
            remove::run(store, &name, remove::Target::Destination(&dst))
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::utils::mounts::{Entry, EntryKind};

    pub(super) fn entry(path: &str, kind: EntryKind) -> Entry {
        Entry {
            path: path.into(),
            kind,
        }
    }
}
