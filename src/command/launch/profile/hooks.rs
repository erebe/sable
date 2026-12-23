//! Deserialize the commands a profile runs on the host after sandbox lifecycle events.

use serde::Deserialize;

use super::exec::Exec;
use crate::command::hooks;

/// Each hook is a list of commands run in order. Like `exec`, a command is a program
/// or a list holding a program and its arguments.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::command::launch) struct Hooks {
    #[serde(default)]
    post_launch: Vec<Exec>,
    #[serde(default)]
    post_stop: Vec<Exec>,
    #[serde(default)]
    post_delete: Vec<Exec>,
}

impl Hooks {
    /// Append `other`'s commands after these, event by event, so an imported
    /// partial's hooks run before those of the profile importing it.
    pub(super) fn extend(&mut self, other: Self) {
        self.post_launch.extend(other.post_launch);
        self.post_stop.extend(other.post_stop);
        self.post_delete.extend(other.post_delete);
    }
}

impl From<Hooks> for hooks::Hooks {
    fn from(profile: Hooks) -> Self {
        let argv = |commands: Vec<Exec>| commands.into_iter().map(|exec| exec.0).collect();
        Self {
            post_launch: argv(profile.post_launch),
            post_stop: argv(profile.post_stop),
            post_delete: argv(profile.post_delete),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Result;

    #[test]
    fn each_hook_is_a_list_of_programs_or_argument_lists() -> Result<()> {
        let parsed: hooks::Hooks = serde_saphyr::from_str::<Hooks>(
            "{post_launch: [notify-send, [sh, -c, 'echo $SANDBOX_NAME']], post_delete: [cleanup]}",
        )?
        .into();
        assert_eq!(parsed.post_launch.len(), 2);
        assert_eq!(parsed.post_launch[0].as_slice(), ["notify-send"]);
        assert_eq!(
            parsed.post_launch[1].as_slice(),
            ["sh", "-c", "echo $SANDBOX_NAME"]
        );
        assert!(parsed.post_stop.is_empty());
        assert_eq!(parsed.post_delete.len(), 1);
        assert_eq!(parsed.post_delete[0].as_slice(), ["cleanup"]);
        Ok(())
    }

    #[test]
    fn extending_appends_each_event_in_order() -> Result<()> {
        let mut merged: Hooks = serde_saphyr::from_str("{post_launch: [a], post_delete: [c]}")?;
        merged.extend(serde_saphyr::from_str(
            "{post_launch: [b], post_stop: [d]}",
        )?);
        let merged: hooks::Hooks = merged.into();
        fn programs(commands: &hooks::Commands) -> Vec<&str> {
            commands.iter().map(|argv| argv.program()).collect()
        }
        assert_eq!(programs(&merged.post_launch), ["a", "b"]);
        assert_eq!(programs(&merged.post_stop), ["d"]);
        assert_eq!(programs(&merged.post_delete), ["c"]);
        Ok(())
    }

    #[test]
    fn rejects_unknown_events_single_commands_and_empty_commands() {
        for invalid in [
            "{pre_launch: [x]}",
            "{post_launch: notify-send}",
            "{post_stop: ['']}",
            "{post_delete: [[]]}",
        ] {
            assert!(
                serde_saphyr::from_str::<Hooks>(invalid).is_err(),
                "{invalid}"
            );
        }
    }
}
