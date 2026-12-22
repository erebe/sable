//! List the sandboxes of the store, interactively in a terminal.

mod action;
mod screen;
mod state;
mod tui;

use crate::store::Store;
use anyhow::Result;
use state::State;
use std::io::{self, IsTerminal};

/// Open the interactive table in a terminal. Pipes, scripts and shell completion get
/// one sandbox name per line.
pub(super) fn run(store: &Store, plain: bool) -> Result<()> {
    if !plain && io::stdin().is_terminal() && io::stdout().is_terminal() {
        return tui::browse(store);
    }
    print_names(store)
}

fn print_names(store: &Store) -> Result<()> {
    for name in store.names()? {
        println!("{name}");
    }
    Ok(())
}

/// One row of the table.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Entry {
    name: String,
    state: State,
}

fn load(store: &Store) -> Result<Vec<Entry>> {
    store
        .names()?
        .into_iter()
        .map(|name| {
            let state = State::of(store, &name)?;
            Ok(Entry { name, state })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn entries(rows: &[(&str, State)]) -> Vec<Entry> {
        rows.iter()
            .map(|&(name, state)| Entry {
                name: name.into(),
                state,
            })
            .collect()
    }
}
