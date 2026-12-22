//! Run the table's actions through the `sbl` command line.
//!
//! Each action runs `sbl` itself with captured output, so it behaves exactly like the
//! matching subcommand (detach checks, locks, post_delete hooks) while hook and
//! systemctl output cannot draw over the table.

use super::State;
use crate::store::Store;
use anyhow::{Context, Result};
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
    /// Stop a detached sandbox, like 'sbl stop NAME'.
    Stop,
    /// Delete the sandbox and its saved changes, like 'sbl rm NAME'.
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
    /// Deletion always runs: the removal itself reports a busy sandbox.
    pub(super) fn refusal(self, name: &str, state: State) -> Option<String> {
        match (self, state) {
            (Self::Start, State::Running | State::Detached) => {
                Some(format!("{name} is already running"))
            }
            (Self::Stop, State::Stopped) => Some(format!("{name} is not running")),
            // Only service units can be stopped from here.
            (Self::Stop, State::Running) => {
                Some(format!("{name} runs in a terminal, stop it there"))
            }
            _ => None,
        }
    }

    /// The question to confirm before an action that stops programs or loses data.
    pub(super) fn confirmation(self, name: &str) -> Option<String> {
        match self {
            Self::Start => None,
            Self::Stop => Some(format!("Stop {name} and the programs running in it?")),
            Self::Delete => Some(format!("Delete {name} and all its saved changes?")),
        }
    }

    pub(super) fn progress(self, name: &str) -> String {
        let verb = match self {
            Self::Start => "Starting",
            Self::Stop => "Stopping",
            Self::Delete => "Deleting",
        };
        format!("{verb} {name}…")
    }

    /// Run the action and describe its outcome. Only failing to start `sbl` is an error.
    pub(super) fn run(self, store: &Store, name: &str) -> Result<Status> {
        let program = env::current_exe().context("locating the sbl executable")?;
        let output = Command::new(program)
            .args(self.args(&store.root, name))
            .stdin(Stdio::null())
            .output()
            .with_context(|| format!("running sbl for {name}"))?;
        Ok(self.report(name, &output))
    }

    fn args(self, store_root: &Path, name: &str) -> Vec<OsString> {
        let command: &[&str] = match self {
            Self::Start => &["launch", "--detach"],
            Self::Stop => &["stop"],
            Self::Delete => &["remove"],
        };
        let mut argv = vec!["--sandbox-root".into(), store_root.into()];
        argv.extend(command.iter().map(OsString::from));
        argv.push(name.into());
        argv
    }

    /// A failure shows the last line `sbl` printed, which holds its error.
    fn report(self, name: &str, output: &Output) -> Status {
        if output.status.success() {
            let verb = match self {
                Self::Start => "Started",
                Self::Stop => "Stopped",
                Self::Delete => "Deleted",
            };
            return Status::Info(format!("{verb} {name}"));
        }
        let last_line = [&output.stderr, &output.stdout]
            .into_iter()
            .find_map(|text| {
                String::from_utf8_lossy(text)
                    .lines()
                    .rfind(|line| !line.trim().is_empty())
                    .map(str::to_owned)
            });
        Status::Error(last_line.unwrap_or_else(|| format!("sbl failed ({})", output.status)))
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
    fn each_action_runs_its_subcommand_on_the_same_store() {
        let root = Path::new("/store");
        for (action, command) in [
            (Action::Start, &["launch", "--detach"][..]),
            (Action::Stop, &["stop"]),
            (Action::Delete, &["remove"]),
        ] {
            let expected: Vec<&str> = ["--sandbox-root", "/store"]
                .into_iter()
                .chain(command.iter().copied())
                .chain(["demo"])
                .collect();
            assert_eq!(action.args(root, "demo"), expected, "{action:?}");
        }
    }

    #[test]
    fn actions_that_cannot_apply_are_refused_before_running() {
        use {Action::*, State::*};
        for (action, state, refused) in [
            (Start, Stopped, false),
            (Start, Running, true),
            (Start, Detached, true),
            (Stop, Stopped, true),
            (Stop, Running, true),
            (Stop, Detached, false),
            (Delete, Stopped, false),
            (Delete, Running, false),
        ] {
            assert_eq!(
                action.refusal("demo", state).is_some(),
                refused,
                "{action:?} {state:?}"
            );
        }
        assert_eq!(
            Stop.refusal("demo", Running).as_deref(),
            Some("demo runs in a terminal, stop it there")
        );
    }

    #[test]
    fn failures_show_the_last_line_sbl_printed() {
        assert_eq!(
            Action::Delete.report("demo", &output(0, "hook output\n")),
            Status::Info("Deleted demo".into())
        );
        assert_eq!(
            Action::Start.report("demo", &output(1, "Warning\nError: needs a program\n\n")),
            Status::Error("Error: needs a program".into())
        );
        let Status::Error(message) = Action::Stop.report("demo", &output(5, "")) else {
            panic!("expected an error");
        };
        assert!(message.starts_with("sbl failed"), "{message}");
    }
}
