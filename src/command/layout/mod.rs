//! Inspect and change the explicit mounts saved in a sandbox's config.
//!
//! Changes only rewrite `config.yaml`, so they apply from the next launch. The
//! automatic mounts discovered at creation stay as saved.

mod add;
mod list;
mod mount_table;
mod remove;

use crate::{cli::LayoutCommand, store::Store};
use anyhow::Result;

/// Dispatch a saved layout command.
pub fn run(store: &Store, command: LayoutCommand) -> Result<()> {
    match command {
        LayoutCommand::List { name } => list::run(store, &name),
        LayoutCommand::Add {
            name,
            r#type,
            path,
            dst,
        } => add::run(store, &name, r#type, path, dst),
        LayoutCommand::Remove { name, dst } => remove::run(store, &name, &dst),
    }
}

#[cfg(test)]
mod tests {
    use crate::utils::mounts::{Entry, EntryKind};

    pub fn entry(path: &str, kind: EntryKind) -> Entry {
        Entry {
            path: path.into(),
            kind,
        }
    }
}
