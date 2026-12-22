//! Stop only a systemd invocation that belongs to this store, never a lock holder.

use super::systemd_service::{self, Service, lookup};
use crate::store::Store;
use anyhow::{Result, ensure};
use std::{
    thread,
    time::{Duration, Instant},
};

const STOP_TIMEOUT: Duration = Duration::from_secs(15);

/// The runtime lock alone does not distinguish a launch from a merge or removal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum State {
    Stopped,
    Running,
    Detached,
    Stopping,
    Busy,
}

impl State {
    pub(super) fn of(store: &Store, name: &str) -> Result<Self> {
        Ok(match lookup(store, name)? {
            Some(service) if service.stopping || service.hooks => Self::Stopping,
            Some(service) if service.detached => Self::Detached,
            Some(_) => Self::Running,
            None if store.is_running(name)? => Self::Busy,
            None => Self::Stopped,
        })
    }

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Stopped => "stopped",
            Self::Running => "running",
            Self::Detached => "detached",
            Self::Stopping => "stopping",
            Self::Busy => "busy",
        }
    }
}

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

/// The caller may have obtained the identity during foreground cancellation. Check
/// it again before stopping by name, and never follow a replacement invocation.
pub(super) fn stop_service(store: &Store, name: &str, expected: Service) -> Result<()> {
    let start = Instant::now();
    let mut requested = expected.stopping || expected.hooks;
    let mut hooks = expected.hooks;
    while let Some(current) = lookup(store, name)? {
        ensure!(
            current.invocation == expected.invocation
                && current.description == expected.description,
            "service for {name} was replaced while stopping"
        );
        hooks |= current.hooks;
        if !requested && !current.stopping && !hooks {
            systemd_service::request_stop(name)?;
        }
        requested = true;
        // A hook can run a long merge, taking the lock again, or delete its own
        // sandbox. Only completion of the unit ends the wait, not lock release.
        check_deadline(name, hooks, start.elapsed())?;
        thread::sleep(Duration::from_millis(100));
    }
    Ok(())
}

fn check_deadline(name: &str, hooks: bool, elapsed: Duration) -> Result<()> {
    ensure!(
        hooks || elapsed < STOP_TIMEOUT,
        "{name} is still running after {} s: its program may ignore SIGTERM",
        STOP_TIMEOUT.as_secs()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shutdown_deadline_never_applies_to_hooks() {
        assert!(check_deadline("demo", false, Duration::ZERO).is_ok());
        assert!(check_deadline("demo", false, STOP_TIMEOUT).is_err());
        assert!(check_deadline("demo", true, Duration::MAX).is_ok());
    }
}
