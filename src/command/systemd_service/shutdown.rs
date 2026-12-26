//! Stop one sandbox service invocation and wait until its unit is gone.

use super::{Scope, Service, lookup, unit};
use crate::store::Store;
use anyhow::{Context, Result, ensure};
use std::{
    process::Command,
    thread,
    time::{Duration, Instant},
};

const STOP_TIMEOUT: Duration = Duration::from_secs(15);

/// The caller may have obtained the identity during foreground cancellation. Check
/// it again before stopping by name, and never follow a replacement invocation.
pub(in crate::command) fn stop_service(store: &Store, name: &str, expected: Service) -> Result<()> {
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
            request_stop(name)?;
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

/// Capture manager output so it cannot draw over the list table.
fn request_stop(name: &str) -> Result<()> {
    let output = stop_command(Scope::current(), &unit(name))
        .output()
        .context("running systemctl stop")?;
    ensure!(
        output.status.success(),
        "systemctl failed stopping {name}: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(())
}

fn stop_command(scope: Scope, unit: &str) -> Command {
    let mut command = Command::new("systemctl");
    command.args([scope.flag(), "--no-block", "stop", unit]);
    command
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;

    #[test]
    fn shutdown_deadline_never_applies_to_hooks() {
        assert!(check_deadline("demo", false, Duration::ZERO).is_ok());
        assert!(check_deadline("demo", false, STOP_TIMEOUT).is_err());
        assert!(check_deadline("demo", true, Duration::MAX).is_ok());
    }

    #[test]
    fn stop_targets_the_sandbox_unit_in_the_callers_manager() {
        for (scope, flag) in [(Scope::User, "--user"), (Scope::System, "--system")] {
            let stop = stop_command(scope, "sbl-demo.service");
            assert_eq!(stop.get_program(), "systemctl");
            assert_eq!(
                stop.get_args().collect::<Vec<&OsStr>>(),
                [flag, "--no-block", "stop", "sbl-demo.service"]
            );
        }
    }
}
