//! List the sandboxes of the store, interactively in a terminal.

mod action;
mod screen;
mod tui;

use crate::{command::systemd_service, store::Store};
use anyhow::Result;
use std::io::{self, IsTerminal};

/// Open the interactive table in a terminal. Pipes, scripts and shell completion get
/// one sandbox name per line.
pub fn run(store: &Store, plain: bool) -> Result<()> {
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

/// Whether a sandbox runs, and whether the service manager owns it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Stopped,
    /// Held by a launch in a terminal, or by a merge or removal.
    Running,
    /// Started with 'launch -d' and running as a user service.
    Detached,
}

impl State {
    fn of(store: &Store, name: &str) -> Result<Self> {
        Ok(if !store.is_running(name)? {
            Self::Stopped
        } else if systemd_service::is_active(name) {
            Self::Detached
        } else {
            Self::Running
        })
    }

    fn label(self) -> &'static str {
        match self {
            Self::Stopped => "stopped",
            Self::Running => "running",
            Self::Detached => "detached",
        }
    }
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
