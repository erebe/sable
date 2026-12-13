//! Launch a new or existing sandbox.

mod config;
mod detach;
mod extra;
mod launch_plan;
mod picker;
mod profile;
mod run;

use anyhow::{Result, ensure};
use std::path::{Component, Path};

use crate::{cli::Launch, store::Store};

pub(super) fn run(store: Store, args: Launch) -> Result<()> {
    if args.detach {
        detach::run(&store, args)
    } else {
        run::run(store, args)
    }
}

fn validate_path(field: &str, path: &Path) -> Result<()> {
    ensure!(
        path.is_absolute() && !path.components().any(|c| c == Component::ParentDir),
        "{field} must be an absolute path without '..': {}",
        path.display()
    );
    Ok(())
}
