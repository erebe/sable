//! Find out whether a sandbox runs, and stop it through whatever runs it.

use crate::{command::systemd_service, store::Store};
use anyhow::{Context, Result, ensure};
use rustix::{
    event::{PollFd, PollFlags, Timespec, poll},
    io::Errno,
};
use std::{
    os::fd::OwnedFd,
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

/// Stop the sandbox through whatever runs it, read now, and wait until it has stopped
/// and its post_stop hook has finished. The hook may have deleted the sandbox.
/// `stop_service` stops a detached sandbox's user service: the table runs 'sbl stop'
/// with captured output so systemctl cannot draw over it.
pub(super) fn stop(
    store: &Store,
    name: &str,
    stop_service: impl FnOnce(&str) -> Result<()>,
) -> Result<()> {
    match State::of(store, name)? {
        State::Stopped => Ok(()),
        // systemctl returns once the service, post_stop hook included, has exited.
        State::Detached => {
            stop_service(name)?;
            wait_until_released(store, name, || Ok(false))
        }
        // A launch in a terminal forwards SIGTERM to its program and exits with it.
        // A merge or removal holding the lock is killed.
        State::Running => {
            let holders = store.terminate_lock_holders(name)?;
            ensure!(
                !holders.is_empty(),
                "cannot find the process running {name}: it may belong to another user"
            );
            // A launch releases the lock before running post_stop, which may lock the
            // sandbox again or delete it: only the launch's exit means it is done.
            let now = Timespec::default();
            wait_until_released(store, name, || all_exited(&holders, Some(&now)))?;
            all_exited(&holders, None)?;
            Ok(())
        }
    }
}

/// Wait up to `STOP_TIMEOUT` for the sandbox to release its lock, or for `exited` to
/// report that whatever held it is gone.
fn wait_until_released(
    store: &Store,
    name: &str,
    mut exited: impl FnMut() -> Result<bool>,
) -> Result<()> {
    let deadline = Instant::now() + STOP_TIMEOUT;
    while holds_lock(store, name)? && !exited()? {
        ensure!(
            Instant::now() < deadline,
            "{name} is still running after {} s: its program may ignore SIGTERM",
            STOP_TIMEOUT.as_secs()
        );
        thread::sleep(Duration::from_millis(100));
    }
    Ok(())
}

/// A sandbox deleted meanwhile, by its own post_stop hook for example, no longer runs.
fn holds_lock(store: &Store, name: &str) -> Result<bool> {
    match store.is_running(name) {
        Err(_) if !store.contains(name)? => Ok(false),
        result => result,
    }
}

/// Whether every process behind `pidfds` has exited, waiting at most `timeout` for it,
/// or with no limit when it is `None`. A pidfd becomes readable when its process exits.
fn all_exited(pidfds: &[OwnedFd], timeout: Option<&Timespec>) -> Result<bool> {
    for pidfd in pidfds {
        let mut fds = [PollFd::new(pidfd, PollFlags::IN)];
        let ready = loop {
            match poll(&mut fds, timeout) {
                Err(Errno::INTR) => continue,
                result => break result.context("waiting for the sandbox to exit")?,
            }
        };
        if ready == 0 {
            return Ok(false);
        }
    }
    Ok(true)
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
