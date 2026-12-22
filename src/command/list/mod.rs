//! List the sandboxes of the store.

use crate::store::Store;
use anyhow::Result;

/// Print one sandbox name per line, for scripts and shell completion.
pub fn run(store: &Store, _plain: bool) -> Result<()> {
    print_names(store)
}

fn print_names(store: &Store) -> Result<()> {
    for name in store.names()? {
        println!("{name}");
    }
    Ok(())
}
