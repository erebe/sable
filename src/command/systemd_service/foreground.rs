//! Keep foreground service lifetime tied to the caller, even during startup.

use super::{Scope, lookup, stop_service};
use crate::store::Store;
use anyhow::{Context, Result};
use rustix::{
    event::{PollFd, PollFlags, poll},
    io::Errno,
    process::{Pid, PidfdFlags, pidfd_open},
};
use signal_hook::{
    consts::{SIGHUP, SIGINT, SIGQUIT, SIGTERM},
    low_level::pipe,
};
use std::{
    io::{self, IsTerminal},
    os::unix::process::ExitStatusExt,
    process::{self, Child, Command},
    thread,
    time::Duration,
};

pub(super) fn run(
    mut command: Command,
    scope: Scope,
    store: &Store,
    name: &str,
    description: &str,
) -> Result<()> {
    // Register before spawning: a hangup can arrive before the unit exists. The
    // PTY proxy handles keyboard input, including Ctrl-C, in the usual case.
    let (signals, writer) = io::pipe().context("opening foreground signal pipe")?;
    for signal in [SIGHUP, SIGTERM, SIGINT, SIGQUIT] {
        pipe::register(signal, writer.try_clone()?).context("catching foreground signals")?;
    }
    let mut child = command
        .spawn()
        .with_context(|| format!("starting systemd-run ({})", scope.requirement()))?;
    let cancelled = wait_for_event(&child, &signals)?;
    if cancelled {
        cancel(store, name, description, &mut child)?;
    }
    let status = child.wait().context("waiting for systemd-run")?;
    if !cancelled && status.signal().is_some() {
        cancel(store, name, description, &mut child)?;
    }
    // --wait returns the program status. A nonzero exit is not a launch error.
    if !status.success() {
        process::exit(
            status
                .code()
                .unwrap_or_else(|| 128 + status.signal().unwrap_or(1)),
        );
    }
    Ok(())
}

/// Do not read from the terminal: systemd-run owns input and terminal modes.
fn wait_for_event(child: &Child, signals: &io::PipeReader) -> Result<bool> {
    let pid = Pid::from_raw(i32::try_from(child.id())?).context("invalid systemd-run PID")?;
    let proxy = pidfd_open(pid, PidfdFlags::empty()).context("watching systemd-run")?;
    let input = io::stdin();
    let mut fds = vec![
        PollFd::new(&proxy, PollFlags::IN),
        PollFd::new(signals, PollFlags::IN),
    ];
    if input.is_terminal() {
        fds.push(PollFd::new(&input, PollFlags::empty()));
    }
    loop {
        match poll(&mut fds, None) {
            Err(Errno::INTR) => continue,
            result => result.context("waiting for foreground service")?,
        };
        return Ok(fds[1..].iter().any(|fd| !fd.revents().is_empty()));
    }
}

fn cancel(store: &Store, name: &str, description: &str, child: &mut Child) -> Result<()> {
    loop {
        if let Some(service) = lookup(store, name)? {
            // A duplicate-name launch may have failed. Never stop its winner.
            if service.description == description {
                stop_service(store, name, service)?;
            }
            return Ok(());
        }
        if child.try_wait().context("checking systemd-run")?.is_some() {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(50));
    }
}
