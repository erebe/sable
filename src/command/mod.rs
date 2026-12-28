//! Dispatch CLI commands against the selected sandbox store.

mod argv;
mod changes_view;
mod completion;
mod diff;
mod hooks;
mod launch;
mod layout;
mod list;
mod merge;
mod profile;
mod remove;
mod stop;
mod systemd_service;
mod tui;

use crate::{
    cli::{Cli, Command},
    store::{Lock, Store},
};
use anyhow::Result;

pub(crate) fn run(cli: Cli) -> Result<()> {
    let store = Store::new(&cli.sandbox_root)?;
    match cli.command()? {
        Command::Launch(args) => launch::start(&store, args),
        Command::Worker(args) => launch::worker(store, args),
        Command::List { plain } => list::run(&store, plain),
        Command::Remove { name, force } => remove::run(&store, name, force),
        Command::Layout(command) => layout::run(&store, command),
        Command::Profile(command) => profile::run(command),
        Command::Diff { selection, plain } => diff::run(&store, selection, plain),
        Command::Merge {
            selection,
            force,
            yes,
            unsafe_ignore_lock,
        } => {
            let lock = if unsafe_ignore_lock {
                Lock::IgnoreBusy
            } else {
                Lock::Required
            };
            merge::run(&store, selection, force, yes, lock)
        }
        Command::Stop { name } => stop::stop(&store, &name),
        Command::Logs {
            name,
            follow,
            lines,
        } => systemd_service::logs(&name, follow, lines),
        Command::Completion { shell, print } => completion::run(shell, print),
    }
}
