//! View the saved layout and edit explicit mounts interactively.

mod editor;
mod filter;
mod tree;
mod tui;

use super::mount_table;
use crate::{command::launch, store::Store};
use anyhow::Result;
use std::io::{self, IsTerminal};

/// Show automatic and explicit entries from one snapshot in either output format.
pub(super) fn run(store: &Store, name: &str, plain: bool) -> Result<()> {
    if !plain && io::stdin().is_terminal() && io::stdout().is_terminal() {
        return tui::browse(store, name);
    }
    let plan = launch::load_config_file(&store.inspect_config(name)?)?;
    let rows = mount_table::from_plan(&plan)?;
    print!("{}", mount_table::render(&rows)?);
    Ok(())
}
