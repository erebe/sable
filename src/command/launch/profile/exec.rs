//! Deserialize the default program a profile launches when none is given on the command line.

use anyhow::{Result, ensure};
use serde::Deserialize;

/// A string names a single program. A list holds the program followed by its arguments.
/// Sable never splits strings, so a program path containing spaces stays intact.
#[derive(Deserialize)]
#[serde(
    untagged,
    expecting = "a program or a list holding a program and its arguments"
)]
enum Command {
    Program(String),
    Argv(Vec<String>),
}

#[derive(Debug, Deserialize)]
#[serde(try_from = "Command")]
pub struct Exec(pub Vec<String>);

impl TryFrom<Command> for Exec {
    type Error = anyhow::Error;

    fn try_from(command: Command) -> Result<Self> {
        let argv = match command {
            Command::Program(program) => vec![program],
            Command::Argv(argv) => argv,
        };
        ensure!(
            argv.first().is_some_and(|program| !program.is_empty()),
            "exec must name a program"
        );
        ensure!(
            !argv.iter().any(|arg| arg.contains('\0')),
            "exec contains a NUL byte"
        );
        Ok(Self(argv))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_a_program_or_an_argument_list() -> Result<()> {
        for (yaml, expected) in [
            ("nvim", &["nvim"][..]),
            ("'/opt/my editor'", &["/opt/my editor"]),
            ("[bash, -l]", &["bash", "-l"]),
        ] {
            assert_eq!(serde_saphyr::from_str::<Exec>(yaml)?.0, expected, "{yaml}");
        }
        for invalid in ["''", "[]", "['', -l]", "{a: b}"] {
            assert!(
                serde_saphyr::from_str::<Exec>(invalid).is_err(),
                "{invalid}"
            );
        }
        Ok(())
    }
}
