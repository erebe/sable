//! Forward stop signals from sbl to the sandboxed program so it can shut down cleanly.
//!
//! A signal sent to sbl alone, such as the SIGTERM from `sbl stop`, used to kill sbl, and
//! Bubblewrap's `--die-with-parent` then sent SIGKILL to the whole sandbox. Bubblewrap
//! does not forward signals, and the PID namespace init it creates ignores them. So sbl
//! catches the signal, sends it to the program and keeps waiting for Bubblewrap to exit.

use anyhow::{Context, Result, anyhow, ensure};
use rustix::{
    event::{PollFd, PollFlags, Timespec, poll},
    fd::OwnedFd,
    io::Errno,
    process::{Pid, PidfdFlags, Signal, pidfd_open, pidfd_send_signal},
};
use serde::Deserialize;
use signal_hook::{
    consts::{SIGHUP, SIGINT, SIGQUIT, SIGTERM},
    iterator::{Handle, Signals},
    low_level::signal_name,
};
use std::{
    fs,
    io::{BufRead, BufReader, PipeReader},
    os::unix::fs::MetadataExt,
    thread::{self, JoinHandle},
};

const FORWARDED: [i32; 4] = [SIGTERM, SIGINT, SIGHUP, SIGQUIT];

/// Stop signals caught for sbl. Catch them before starting Bubblewrap so none is missed.
pub(super) struct StopSignals(Signals);

impl StopSignals {
    pub(super) fn catch() -> Result<Self> {
        Ok(Self(
            Signals::new(FORWARDED).context("catching stop signals")?,
        ))
    }

    /// Forward signals to the program that Bubblewrap reports on its `--json-status-fd`.
    /// `started` runs with the program's host PID once it has started.
    pub(super) fn forward<T, F>(self, status: PipeReader, started: F) -> Forwarder<T>
    where
        T: Send + 'static,
        F: FnOnce(i32) -> T + Send + 'static,
    {
        let handle = self.0.handle();
        let thread = thread::spawn(move || forward(self.0, status, started));
        Forwarder { handle, thread }
    }
}

pub(super) struct Forwarder<T> {
    handle: Handle,
    thread: JoinHandle<(Option<Sandbox>, Option<T>)>,
}

impl<T> Forwarder<T> {
    /// Call once Bubblewrap has exited. Return when every sandboxed process is gone,
    /// so the caller never releases the sandbox lock while one is still running.
    /// Returns what `started` returned, if the program started.
    pub(super) fn finish(self) -> Option<T> {
        self.handle.close();
        // The thread returns once Bubblewrap closes the status pipe, which it has by now.
        let (sandbox, started) = self.thread.join().ok()?;
        if let Some(sandbox) = sandbox {
            // When Bubblewrap is killed, for example by Ctrl-C at the terminal, the
            // namespace dies on its own a moment later. The init exits last.
            while let Err(Errno::INTR) = poll(&mut [sandbox.init_exit()], None) {}
        }
        started
    }
}

fn forward<T>(
    mut signals: Signals,
    status: PipeReader,
    started: impl FnOnce(i32) -> T,
) -> (Option<Sandbox>, Option<T>) {
    // Keep the read end open until Bubblewrap exits: it reports the program's exit code
    // last, and would die of SIGPIPE writing to a closed pipe.
    let mut status = BufReader::new(status);
    let sandbox = Sandbox::find(&mut status);
    let started = sandbox
        .as_ref()
        .ok()
        .map(|sandbox| started(sandbox.program_pid));
    for raw in signals.forever() {
        let sent = match (&sandbox, Signal::from_named_raw(raw)) {
            (Ok(sandbox), Some(signal)) => sandbox.signal(signal),
            (Err(error), _) => Err(anyhow!("{error:#}")),
            (_, None) => Err(anyhow!("unknown signal")),
        };
        if let Err(error) = sent {
            let name = signal_name(raw).unwrap_or("signal");
            eprintln!("Not forwarding {name} to the sandbox: {error:#}");
        }
    }
    (sandbox.ok(), started)
}

/// The first document Bubblewrap writes to `--json-status-fd`, once it has created
/// the sandbox's namespaces. Later documents report the exit code.
#[derive(Debug, Deserialize, PartialEq)]
struct Status {
    /// The PID namespace init, as seen from the host.
    #[serde(rename = "child-pid")]
    child_pid: i32,
    /// Inode of the sandbox's PID namespace.
    #[serde(rename = "pid-namespace")]
    pid_namespace: u64,
}

/// Process descriptors that stay bound to the sandbox's processes after their PIDs are freed.
struct Sandbox {
    init: OwnedFd,
    program: OwnedFd,
    /// The program's PID as seen from the host, for the post_launch hook.
    program_pid: i32,
}

impl Sandbox {
    fn find(status: &mut impl BufRead) -> Result<Self> {
        let mut line = String::new();
        status
            .read_line(&mut line)
            .context("reading the bwrap status")?;
        ensure!(!line.is_empty(), "bwrap exited before starting it");
        // JSON is YAML, so the config parser reads it.
        let status: Status = serde_saphyr::from_str(&line)
            .with_context(|| format!("parsing the bwrap status {}", line.trim_end()))?;
        let init = open_in_namespace(status.child_pid, status.pid_namespace)?;
        // With --unshare-pid, the init forks the program once the mounts are ready.
        let children = format!("/proc/{pid}/task/{pid}/children", pid = status.child_pid);
        let (program, program_pid) = loop {
            let children =
                fs::read_to_string(&children).with_context(|| format!("reading {children}"))?;
            if let Some(pid) = children.split_whitespace().next() {
                let pid = pid.parse().with_context(|| format!("parsing {children}"))?;
                break (open_in_namespace(pid, status.pid_namespace)?, pid);
            }
            // Wait for the program to start, but give up once the sandbox has exited.
            let wait = Timespec {
                tv_sec: 0,
                tv_nsec: 5_000_000,
            };
            let exited = poll(&mut [PollFd::new(&init, PollFlags::IN)], Some(&wait));
            ensure!(
                !matches!(exited, Ok(1..)),
                "the sandbox exited before starting the program"
            );
        };
        Ok(Self {
            init,
            program,
            program_pid,
        })
    }

    fn signal(&self, signal: Signal) -> Result<()> {
        match pidfd_send_signal(&self.program, signal) {
            // The program has already exited and Bubblewrap is shutting down.
            Ok(()) | Err(Errno::SRCH) => Ok(()),
            Err(error) => Err(error).context("signalling the sandboxed program"),
        }
    }

    /// Readable once the init, and so every process in the sandbox, has exited.
    fn init_exit(&self) -> PollFd<'_> {
        PollFd::new(&self.init, PollFlags::IN)
    }
}

/// Open a pidfd, then check that it names a sandboxed process and not a recycled PID.
fn open_in_namespace(pid: i32, namespace: u64) -> Result<OwnedFd> {
    let fd = Pid::from_raw(pid)
        .context("invalid pid")
        .and_then(|raw| pidfd_open(raw, PidfdFlags::empty()).context("opening a pidfd"))
        .with_context(|| format!("tracking sandbox process {pid}"))?;
    let path = format!("/proc/{pid}/ns/pid");
    let actual = fs::metadata(&path)
        .with_context(|| format!("reading {path}"))?
        .ino();
    ensure!(actual == namespace, "process {pid} left the sandbox");
    Ok(fd)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn reads_the_first_bwrap_status_document() -> Result<()> {
        let line =
            r#"{ "child-pid": 1243, "mnt-namespace": 4026534413, "pid-namespace": 4026534414 }"#;
        assert_eq!(
            serde_saphyr::from_str::<Status>(line)?,
            Status {
                child_pid: 1243,
                pid_namespace: 4026534414,
            }
        );
        Ok(())
    }

    #[test]
    fn a_closed_status_pipe_means_the_sandbox_never_started() {
        let error = Sandbox::find(&mut Cursor::new(""))
            .err()
            .expect("no sandbox without a status");
        assert!(error.to_string().contains("before starting"), "{error:#}");
    }

    #[test]
    fn refuses_a_process_outside_the_sandbox_namespace() {
        let error = open_in_namespace(std::process::id() as i32, 0)
            .expect_err("own process is not in namespace 0");
        assert!(error.to_string().contains("left the sandbox"), "{error:#}");
    }
}
