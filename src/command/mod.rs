//! Dispatch CLI commands against the selected sandbox store.

mod argv;
mod changes_view;
mod completion;
mod diff;
mod hooks;
mod hyprland;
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
    store::Store,
};
use anyhow::Result;

pub(crate) fn run(cli: Cli) -> Result<()> {
    let store = Store::new(&cli.sandbox_root)?;
    match cli.command()? {
        Command::Launch(args) => launch::start(&store, args),
        Command::Worker {
            runtime_owner,
            mut launch,
        } => {
            launch.runtime_owner = runtime_owner;
            launch::worker(store, launch)
        }
        Command::List { plain } => list::run(&store, plain),
        Command::Remove { name, force } => remove::run(&store, name, force),
        Command::Layout(command) => layout::run(&store, command),
        Command::Profile(command) => profile::run(command),
        Command::Diff { selection, plain } => diff::run(&store, selection, plain),
        Command::Merge {
            name,
            filter,
            force,
        } => match filter {
            Some(path) => merge::run(&store, &name, &path, force),
            None => changes_view::browse(&store, &name, std::path::Path::new("/")),
        },
        Command::Stop { name } => stop::stop(&store, &name),
        Command::Logs {
            name,
            follow,
            lines,
        } => systemd_service::logs(&name, follow, lines),
        Command::Completion { shell, print } => completion::run(shell, print),
        Command::Hyprland => hyprland::run(),
    }
}
