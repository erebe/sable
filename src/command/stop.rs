//! Stop only a systemd invocation that belongs to this store, never a lock holder.

use super::systemd_service::{lookup, stop_service};
use crate::store::Store;
use anyhow::{Result, ensure};

/// An explicit stop requires a running sandbox; forced removal also accepts a stopped one.
pub(super) fn stop(store: &Store, name: &str) -> Result<()> {
    ensure!(stop_if_running(store, name)?, "{name} is not running");
    Ok(())
}

pub(super) fn stop_if_running(store: &Store, name: &str) -> Result<bool> {
    // Validate the sandbox even if the manager knows no such unit. A missing
    // sandbox is only success after a hook had the opportunity to remove it.
    let busy = store.is_running(name)?;
    let Some(service) = lookup(store, name)? else {
        ensure!(!busy, "sandbox {name} is busy without a managed service");
        return Ok(false);
    };
    stop_service(store, name, service)?;
    Ok(true)
}
