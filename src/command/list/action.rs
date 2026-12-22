//! Run the table's actions on a sandbox.
//!
//! Starting, deleting and stopping a detached sandbox run `sbl` itself with captured
//! output, so they behave exactly like the matching subcommand (detach checks, locks,
//! post_delete hooks) while hook and systemctl output cannot draw over the table.

use super::State;
use crate::{command::launch, store::Store};
use anyhow::{Context, Result, bail, ensure};
use std::{
    env,
    ffi::OsString,
    path::Path,
    process::{Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};

/// How long a stopped sandbox may take to release its lock. A launch in a terminal
/// forwards SIGTERM to its program, which may need time to clean up.
const STOP_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Action {
    /// Start the saved program as a user service, like 'sbl launch -d NAME'.
    Start,
    /// Stop a detached sandbox like 'sbl stop NAME', or a launch in a terminal with SIGTERM.
    Stop,
    /// Stop the sandbox, then start its saved program as a user service.
    Restart,
    /// Stop the sandbox if it runs, then delete it and its saved changes like 'sbl rm NAME'.
    Delete,
}

/// A message for the status line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Status {
    Info(String),
    Error(String),
}

impl Action {
    /// Why the action does not apply to a sandbox in this state, if it does not.
    /// Deletion always applies: it stops a running sandbox first.
    pub(super) fn refusal(self, name: &str, state: State) -> Option<String> {
        match (self, state) {
            (Self::Start, State::Running | State::Detached) => {
                Some(format!("{name} is already running"))
            }
            (Self::Stop, State::Stopped) => Some(format!("{name} is not running")),
            (Self::Restart, State::Stopped) => Some(format!("{name} is not running · s starts it")),
            _ => None,
        }
    }

    /// The question to confirm before an action that stops programs or loses data.
    pub(super) fn confirmation(self, name: &str, state: State) -> Option<String> {
        match (self, state) {
            (Self::Start, _) => None,
            (Self::Stop, _) => Some(format!("Stop {name} and the programs running in it?")),
            (Self::Restart, _) => Some(format!(
                "Restart {name}? Its programs stop, then its saved program starts in the background."
            )),
            (Self::Delete, State::Stopped) => {
                Some(format!("Delete {name} and all its saved changes?"))
            }
            (Self::Delete, State::Running | State::Detached) => Some(format!(
                "Stop {name}, then delete it and all its saved changes?"
            )),
        }
    }

    pub(super) fn progress(self, name: &str) -> String {
        let verb = match self {
            Self::Start => "Starting",
            Self::Stop => "Stopping",
            Self::Restart => "Restarting",
            Self::Delete => "Deleting",
        };
        format!("{verb} {name}…")
    }

    /// Run the action and describe its outcome.
    pub(super) fn run(self, store: &Store, name: &str) -> Status {
        let result = match self {
            Self::Start => sbl(store, &["launch", "--detach"], name),
            Self::Stop => stop(store, name),
            Self::Restart => restart(store, name),
            Self::Delete => stop(store, name).and_then(|()| sbl(store, &["remove"], name)),
        };
        match result {
            Ok(()) => {
                let verb = match self {
                    Self::Start => "Started",
                    Self::Stop => "Stopped",
                    Self::Restart => "Restarted",
                    Self::Delete => "Deleted",
                };
                Status::Info(format!("{verb} {name}"))
            }
            Err(error) => Status::Error(format!("{error:#}")),
        }
    }
}

/// Stop the sandbox through whatever runs it, read now rather than from the table,
/// and wait until it releases its lock.
fn stop(store: &Store, name: &str) -> Result<()> {
    match State::of(store, name)? {
        State::Stopped => return Ok(()),
        State::Detached => sbl(store, &["stop"], name)?,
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

/// A detached start needs a program. Check before stopping, so a sandbox without one
/// keeps running instead of ending up stopped.
fn restart(store: &Store, name: &str) -> Result<()> {
    let plan = launch::load_config_file(&store.inspect_config(name)?)?;
    ensure!(
        plan.exec.is_some(),
        "{name} has no saved program to start in the background"
    );
    stop(store, name)?;
    sbl(store, &["launch", "--detach"], name)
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

/// Open the sandbox's layout view on the current terminal, and report a failure. Only
/// standard error is captured: the view draws on standard output and reads standard
/// input, and its error would otherwise land on the screen the table hides.
pub(super) fn layout(store: &Store, name: &str) -> Option<Status> {
    let result = sbl_command(store, &["layout", "view"], name).and_then(|mut command| {
        let output = command
            .stdin(Stdio::inherit())
            .stdout(Stdio::inherit())
            .stderr(Stdio::piped())
            .output()
            .with_context(|| format!("running sbl for {name}"))?;
        outcome(&output)
    });
    result
        .err()
        .map(|error| Status::Error(format!("{error:#}")))
}

/// Run an `sbl` subcommand on the sandbox, in the same store.
fn sbl(store: &Store, command: &[&str], name: &str) -> Result<()> {
    let output = sbl_command(store, command, name)?
        .stdin(Stdio::null())
        .output()
        .with_context(|| format!("running sbl for {name}"))?;
    outcome(&output)
}

fn sbl_command(store: &Store, command: &[&str], name: &str) -> Result<Command> {
    let program = env::current_exe().context("locating the sbl executable")?;
    let mut sbl = Command::new(program);
    sbl.args(args(&store.root, command, name));
    Ok(sbl)
}

fn args(store_root: &Path, command: &[&str], name: &str) -> Vec<OsString> {
    let mut argv = vec!["--sandbox-root".into(), store_root.into()];
    argv.extend(command.iter().map(OsString::from));
    argv.push(name.into());
    argv
}

/// A failure reports the last line `sbl` printed, which holds its error.
fn outcome(output: &Output) -> Result<()> {
    if output.status.success() {
        return Ok(());
    }
    let last_line = [&output.stderr, &output.stdout]
        .into_iter()
        .find_map(|text| {
            String::from_utf8_lossy(text)
                .lines()
                .rfind(|line| !line.trim().is_empty())
                .map(str::to_owned)
        });
    match last_line {
        Some(line) => bail!("{line}"),
        None => bail!("sbl failed ({})", output.status),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::process::ExitStatusExt;

    fn output(code: i32, stderr: &str) -> Output {
        Output {
            status: std::process::ExitStatus::from_raw(code << 8),
            stdout: Vec::new(),
            stderr: stderr.into(),
        }
    }

    #[test]
    fn subcommands_run_on_the_same_store() {
        assert_eq!(
            args(Path::new("/store"), &["launch", "--detach"], "demo"),
            ["--sandbox-root", "/store", "launch", "--detach", "demo"]
        );
        assert_eq!(
            args(Path::new("/store"), &["layout", "view"], "demo"),
            ["--sandbox-root", "/store", "layout", "view", "demo"]
        );
    }

    #[test]
    fn actions_that_cannot_apply_are_refused_before_running() {
        use {Action::*, State::*};
        for (action, state, refused) in [
            (Start, Stopped, false),
            (Start, Running, true),
            (Start, Detached, true),
            (Stop, Stopped, true),
            (Stop, Running, false),
            (Stop, Detached, false),
            (Restart, Stopped, true),
            (Restart, Running, false),
            (Restart, Detached, false),
            (Delete, Stopped, false),
            (Delete, Running, false),
        ] {
            assert_eq!(
                action.refusal("demo", state).is_some(),
                refused,
                "{action:?} {state:?}"
            );
        }
    }

    #[test]
    fn deleting_a_running_sandbox_says_it_stops_it_first() {
        assert_eq!(
            Action::Delete
                .confirmation("demo", State::Detached)
                .as_deref(),
            Some("Stop demo, then delete it and all its saved changes?")
        );
        assert_eq!(
            Action::Delete
                .confirmation("demo", State::Stopped)
                .as_deref(),
            Some("Delete demo and all its saved changes?")
        );
        assert_eq!(Action::Start.confirmation("demo", State::Stopped), None);
    }

    #[test]
    fn failures_report_the_last_line_sbl_printed() {
        assert!(outcome(&output(0, "hook output\n")).is_ok());
        let error = outcome(&output(1, "Warning\nError: needs a program\n\n")).unwrap_err();
        assert_eq!(error.to_string(), "Error: needs a program");
        let error = outcome(&output(5, "")).unwrap_err();
        assert!(error.to_string().starts_with("sbl failed"), "{error}");
    }

    #[test]
    fn stopping_a_stopped_sandbox_succeeds_at_once() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let store = Store::new(&temp.path().join("store"))?;
        drop(store.open("demo", crate::store::Mode::Create)?);
        assert_eq!(
            Action::Stop.run(&store, "demo"),
            Status::Info("Stopped demo".into())
        );
        Ok(())
    }
}
