//! Run the user's commands on the host after a sandbox launches, stops or is removed.
//!
//! Hooks run outside Bubblewrap, as the user, with the caller's working directory and
//! environment. They cannot undo the event, so a failing hook only prints a warning.

use std::{
    path::PathBuf,
    process::Command,
    thread::{self, JoinHandle},
};

use super::argv::Argv;
use crate::store::Store;

/// Commands run in order for one event, each a program followed by its arguments.
pub(super) type Commands = Vec<Argv>;

/// Commands saved in `config.yaml`. An empty list runs nothing.
#[derive(Debug, Default, Clone, PartialEq)]
pub(super) struct Hooks {
    /// Run once the sandboxed program has started, without delaying it.
    pub post_launch: Commands,
    /// Run after the sandbox has exited and its lock is released.
    pub post_stop: Commands,
    /// Run after `sbl rm` has deleted the sandbox.
    pub post_delete: Commands,
}

/// The sandbox a hook is about.
#[derive(Debug, Clone)]
pub(super) struct Target {
    store: PathBuf,
    dir: PathBuf,
    name: String,
}

impl Target {
    /// Resolve the paths now: `sbl rm` runs its hook after the directory is gone.
    pub(super) fn new(store: &Store, name: String) -> Self {
        Self {
            store: store.root().to_owned(),
            dir: store.sandbox_dir(&name),
            name,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub(super) enum Event {
    Launched { pid: i32 },
    Stopped { exit_code: i32 },
    Deleted,
}

impl Event {
    fn name(self) -> &'static str {
        match self {
            Self::Launched { .. } => "post_launch",
            Self::Stopped { .. } => "post_stop",
            Self::Deleted => "post_delete",
        }
    }
}

/// Run each command once the previous one has exited. Commands are independent:
/// a failure is reported and the next command still runs.
pub(super) fn run(commands: &[Argv], target: &Target, event: Event) {
    for argv in commands {
        let program = argv.program();
        match command(argv, target, event).status() {
            Ok(status) if status.success() => {}
            Ok(status) => eprintln!(
                "The {} hook command {program} failed ({status})",
                event.name()
            ),
            Err(error) => eprintln!(
                "Cannot run the {} hook command {program}: {error}",
                event.name()
            ),
        }
    }
}

/// Run the commands on another thread so the caller is not delayed. Returns nothing
/// to wait for when there are no commands.
pub(super) fn spawn(commands: Commands, target: Target, event: Event) -> Option<JoinHandle<()>> {
    (!commands.is_empty()).then(|| thread::spawn(move || run(&commands, &target, event)))
}

fn command(argv: &Argv, target: &Target, event: Event) -> Command {
    let mut command = Command::new(argv.program());
    command
        .args(argv.args())
        .env("SABLE_HOOK", event.name())
        .env("SANDBOX_NAME", &target.name)
        .env("SANDBOX", &target.dir)
        .env("SANDBOX_ROOT", &target.store);
    match event {
        Event::Launched { pid } => {
            command.env("SANDBOX_PID", pid.to_string());
        }
        Event::Stopped { exit_code } => {
            command.env("SANDBOX_EXIT_STATUS", exit_code.to_string());
        }
        Event::Deleted => {}
    }
    command
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{ffi::OsStr, path::Path};

    fn target() -> Target {
        let store = Store::new(Path::new("/store")).expect("an absolute store path is valid");
        Target::new(&store, "demo".into())
    }

    fn env(command: &Command) -> Vec<(&OsStr, &OsStr)> {
        command
            .get_envs()
            .filter_map(|(key, value)| Some((key, value?)))
            .collect()
    }

    #[test]
    fn hooks_receive_the_sandbox_and_event_details() -> anyhow::Result<()> {
        let argv = Argv::new("post_launch", vec!["notify".into(), "a b".into()])?;
        let command = command(&argv, &target(), Event::Launched { pid: 42 });
        assert_eq!(command.get_program(), "notify");
        assert_eq!(command.get_args().collect::<Vec<_>>(), ["a b"]);
        let env = env(&command);
        for expected in [
            ("SABLE_HOOK", "post_launch"),
            ("SANDBOX_NAME", "demo"),
            ("SANDBOX", "/store/demo"),
            ("SANDBOX_ROOT", "/store"),
            ("SANDBOX_PID", "42"),
        ] {
            assert!(
                env.contains(&(OsStr::new(expected.0), OsStr::new(expected.1))),
                "{expected:?}"
            );
        }
        Ok(())
    }

    #[test]
    fn only_the_stop_hook_receives_the_exit_status() -> anyhow::Result<()> {
        let argv = Argv::new("post_stop", vec!["true".into()])?;
        let stop = command(&argv, &target(), Event::Stopped { exit_code: 143 });
        assert!(env(&stop).contains(&(OsStr::new("SANDBOX_EXIT_STATUS"), OsStr::new("143"))));
        let rm = command(&argv, &target(), Event::Deleted);
        assert!(env(&rm).iter().all(|(key, _)| {
            !key.to_str()
                .is_some_and(|key| ["SANDBOX_PID", "SANDBOX_EXIT_STATUS"].contains(&key))
        }));
        assert!(env(&rm).contains(&(OsStr::new("SABLE_HOOK"), OsStr::new("post_delete"))));
        Ok(())
    }
}
