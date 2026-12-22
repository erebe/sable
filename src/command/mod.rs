//! Dispatch CLI commands against the selected sandbox store.

mod argv;
mod completion;
mod diff;
mod hooks;
mod launch;
mod layout;
mod list;
mod merge;
mod stop;
mod systemd_service;

use crate::{
    cli::{Cli, Command},
    store::{Lock, Mode, Store},
};
use anyhow::Result;
use hooks::{Event, Target};

pub fn run(cli: Cli) -> Result<()> {
    let store = Store::new(&cli.sandbox_root)?;
    match cli.command()? {
        Command::Launch(args) => launch::start(&store, args),
        Command::Worker(args) => launch::worker(store, args),
        Command::List { plain } => list::run(&store, plain),
        Command::Remove { name, force } => remove(&store, name, force),
        Command::Layout(command) => layout::run(&store, command),
        Command::Diff(selection) => diff::run(&store, selection),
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

fn remove(store: &Store, name: String, force: bool) -> Result<()> {
    if force {
        stop::stop_if_running(store, &name)?;
        // Its post_stop hook may have deleted it already, running post_delete too.
        if !store.contains(&name)? {
            return Ok(());
        }
    }
    let sandbox = store.open(&name, Mode::Modify)?;
    if force {
        // A replacement may be starting or running hooks without the runtime lock.
        systemd_service::check_available(store, &name)?;
    }
    // Removing the sandbox deletes its config, so read the hook first. A damaged
    // config must not prevent removing the sandbox.
    let commands = launch::saved_hooks(&sandbox)
        .inspect_err(|error| eprintln!("Not running the post_delete hook: {error:#}"))
        .map(|hooks| hooks.post_delete)
        .unwrap_or_default();
    // Container layers belong to subordinate IDs, which a plain removal cannot delete.
    launch::remove_containers(&sandbox)?;
    sandbox.remove()?;
    drop(sandbox);
    hooks::run(&commands, &Target::new(store, name), Event::Deleted);
    Ok(())
}
