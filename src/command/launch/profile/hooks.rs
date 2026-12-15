//! Deserialize the commands a profile runs on the host after sandbox lifecycle events.

use serde::Deserialize;

use super::exec::Exec;
use crate::command::hooks;

/// Each hook is a list of commands run in order. Like `exec`, a command is a program
/// or a list holding a program and its arguments.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Hooks {
    #[serde(default)]
    post_launch: Vec<Exec>,
    #[serde(default)]
    post_stop: Vec<Exec>,
    #[serde(default)]
    post_delete: Vec<Exec>,
}

impl From<Hooks> for hooks::Hooks {
    fn from(profile: Hooks) -> Self {
        let argv =
            |commands: Vec<Exec>| commands.into_iter().map(|exec| exec.0.into_vec()).collect();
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
        assert_eq!(
            parsed,
            hooks::Hooks {
                post_launch: vec![
                    vec!["notify-send".into()],
                    vec!["sh".into(), "-c".into(), "echo $SANDBOX_NAME".into()],
                ],
                post_stop: Vec::new(),
                post_delete: vec![vec!["cleanup".into()]],
            }
        );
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
