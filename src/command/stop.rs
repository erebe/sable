//! Find out whether a sandbox runs, and stop it through whatever runs it.

use crate::{command::systemd_service, store::Store};
use anyhow::{Result, ensure};
use std::{
    thread,
    time::{Duration, Instant},
};

/// How long a stopped sandbox may take to release its lock. A launch in a terminal
/// forwards SIGTERM to its program, which may need time to clean up.
const STOP_TIMEOUT: Duration = Duration::from_secs(15);

/// Whether a sandbox runs, and whether the service manager owns it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum State {
    Stopped,
    /// Held by a launch in a terminal, or by a merge or removal.
    Running,
    /// Started with 'launch -d' and running as a user service.
    Detached,
}

impl State {
    pub(super) fn of(store: &Store, name: &str) -> Result<Self> {
        Ok(if !store.is_running(name)? {
            Self::Stopped
        } else if systemd_service::is_active(name) {
            Self::Detached
        } else {
            Self::Running
        })
    }

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Stopped => "stopped",
            Self::Running => "running",
            Self::Detached => "detached",
        }
    }
}

/// Stop the sandbox through whatever runs it, read now, and wait until it releases its
/// lock. `stop_service` stops a detached sandbox's user service: the table runs
/// 'sbl stop' with captured output so systemctl cannot draw over it.
pub(super) fn stop(
    store: &Store,
    name: &str,
    stop_service: impl FnOnce(&str) -> Result<()>,
) -> Result<()> {
    match State::of(store, name)? {
        State::Stopped => return Ok(()),
        State::Detached => stop_service(name)?,
        // A launch in a terminal forwards SIGTERM to its program and exits with it.
        // A merge or removal holding the lock is killed.
        State::Running => {
            let signalled = store.terminate_lock_holders(name)?;
            ensure!(
                signalled > 0,
                "cannot find the process running {name}: it may belong to another user"
            );
        }
    }
    wait_until_stopped(store, name)
}

fn wait_until_stopped(store: &Store, name: &str) -> Result<()> {
    let deadline = Instant::now() + STOP_TIMEOUT;
    while store.is_running(name)? {
        ensure!(
            Instant::now() < deadline,
            "{name} is still running after {} s: its program may ignore SIGTERM",
            STOP_TIMEOUT.as_secs()
        );
        thread::sleep(Duration::from_millis(100));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::bail;

    #[test]
    fn stopping_a_stopped_sandbox_succeeds_without_calling_the_service() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let store = Store::new(&temp.path().join("store"))?;
        drop(store.open("demo", crate::store::Mode::Create)?);
        assert_eq!(State::of(&store, "demo")?, State::Stopped);
        stop(&store, "demo", |_| bail!("the service must not be stopped"))
    }
}
