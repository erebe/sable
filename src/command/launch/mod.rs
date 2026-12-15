//! Launch a new or existing sandbox.

mod config;
mod detach;
mod extra;
mod launch_plan;
mod mount_sequence;
mod mount_table;
mod picker;
mod profile;
mod run;
mod saved_layout;

use anyhow::{Result, ensure};
use std::path::{Component, Path};

use crate::{
    cli::{Launch, LayoutCommand},
    command::hooks::Hooks,
    store::{Sandbox, Store},
};

pub(super) fn run(store: Store, args: Launch) -> Result<()> {
    if args.detach {
        detach::run(&store, args)
    } else {
        run::run(store, args)
    }
}

/// Hooks saved in the sandbox's config, read before `sbl rm` deletes it.
pub(super) fn saved_hooks(sandbox: &Sandbox) -> Result<Hooks> {
    config::load_hooks(sandbox)
}

/// Inspect or change the explicit mounts saved in a sandbox's config.
pub(super) fn layout(store: &Store, command: LayoutCommand) -> Result<()> {
    saved_layout::run(store, command)
}

fn validate_path(field: &str, path: &Path) -> Result<()> {
    ensure!(
        path.is_absolute() && !path.components().any(|c| c == Component::ParentDir),
        "{field} must be an absolute path without '..': {}",
        path.display()
    );
    Ok(())
}
