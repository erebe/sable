//! Dispatch CLI commands against the selected sandbox store.

mod diff;
mod launch;
mod merge;
mod systemd_service;

use crate::{
    cli::{Cli, Command},
    store::{Mode, Store},
};
use anyhow::Result;

pub fn run(cli: Cli) -> Result<()> {
    let store = Store::new(&cli.sandbox_root)?;
    match cli.command()? {
        Command::Launch(args) => launch::run(store, args),
        Command::List => store.list(),
        Command::Remove { name } => store.open(&name, Mode::Modify)?.remove(),
        Command::Diff(selection) => diff::run(&store, selection),
        Command::Merge {
            selection,
            force,
            yes,
        } => merge::run(&store, selection, force, yes),
        Command::Stop { name } => systemd_service::stop(&name),
        Command::Logs {
            name,
            follow,
            lines,
        } => systemd_service::logs(&name, follow, lines),
    }
}
