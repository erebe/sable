//! Delete a sandbox, stopping it first when forced, then run its post_delete hook.

use super::{
    hooks::{self, Event, Target},
    launch, stop, systemd_service,
};
use crate::store::{Mode, Store};
use anyhow::Result;

pub(super) fn run(store: &Store, name: String, force: bool) -> Result<()> {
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
