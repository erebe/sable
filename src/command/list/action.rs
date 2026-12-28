//! Run the table's actions on a sandbox.
//!
//! Starting and deleting run `sbl` itself with captured
//! output, so they behave exactly like the matching subcommand (detach checks, locks,
//! post_delete hooks) while hook and systemctl output cannot draw over the table.

use super::State;
use crate::{
    command::{launch, stop, tui::Status},
    store::Store,
};
use anyhow::{Context, Result, bail, ensure};
use std::{
    env,
    ffi::OsString,
    path::Path,
    process::{Command, Output, Stdio},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Action {
    /// Start the saved program as a user service, like 'sbl launch -d NAME'.
    Start,
    /// Stop the sandbox's service like 'sbl stop NAME'.
    Stop,
    /// Stop the sandbox, then start its saved program as a user service.
    Restart,
    /// Delete the sandbox and its saved changes like 'sbl rm -f NAME', stopping it first.
    Delete,
}

impl Action {
    /// Why the action does not apply to a sandbox in this state, if it does not.
    pub(super) fn refusal(self, name: &str, state: State) -> Option<String> {
        match (self, state) {
            (_, State::Busy) => Some(format!("{name} is busy without a managed service")),
            (Self::Start, State::Stopping) => Some(format!("{name} is stopping")),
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
            (Self::Delete, State::Busy) => None,
            (Self::Delete, State::Running | State::Detached | State::Stopping) => Some(format!(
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
            Self::Stop => stop::stop(store, name),
            Self::Restart => restart(store, name),
            Self::Delete => sbl(store, &["remove", "--force"], name),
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
            Err(error) => Status::error(&error),
        }
    }
}

/// A detached start needs a program. Check before stopping, so a sandbox without one
/// keeps running instead of ending up stopped.
fn restart(store: &Store, name: &str) -> Result<()> {
    let plan = launch::load_config_file(&store.inspect_config(name)?)?;
    ensure!(
        plan.exec.is_some(),
        "{name} has no saved program to start in the background"
    );
    stop::stop(store, name)?;
    ensure!(store.contains(name)?, "{name} was deleted while stopping");
    sbl(store, &["launch", "--detach"], name)
}

/// A browser of another `sbl` subcommand, opened from the table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum View {
    /// 'sbl layout view NAME'.
    Layout,
    /// 'sbl diff NAME', which takes no lock.
    Diff,
}

impl View {
    fn command(self) -> &'static [&'static str] {
        match self {
            Self::Layout => &["layout", "view"],
            Self::Diff => &["diff"],
        }
    }
}

/// Open a sandbox's view on the current terminal, and report a failure. Only
/// standard error is captured: the view draws on standard output and reads standard
/// input, and its error would otherwise land on the screen the table hides.
pub(super) fn open(store: &Store, view: View, name: &str) -> Option<Status> {
    let result = sbl_command(store, view.command(), name).and_then(|mut command| {
        let output = command
            .stdin(Stdio::inherit())
            .stdout(Stdio::inherit())
            .stderr(Stdio::piped())
            .output()
            .with_context(|| format!("running sbl for {name}"))?;
        outcome(&output)
    });
    result.err().map(|error| Status::error(&error))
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
    sbl.args(args(store.root(), command, name));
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
            args(Path::new("/store"), View::Layout.command(), "demo"),
            ["--sandbox-root", "/store", "layout", "view", "demo"]
        );
        assert_eq!(
            args(Path::new("/store"), View::Diff.command(), "demo"),
            ["--sandbox-root", "/store", "diff", "demo"]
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
    fn no_action_signals_a_busy_non_service() {
        for action in [Action::Start, Action::Stop, Action::Restart, Action::Delete] {
            assert!(action.refusal("demo", State::Busy).is_some());
        }
    }
}
