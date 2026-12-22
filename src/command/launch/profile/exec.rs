//! Deserialize the default program a profile launches when none is given on the command line.

use crate::command::argv::Argv;
use anyhow::Result;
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
pub(in crate::command::launch) struct Exec(pub Argv);

impl TryFrom<Command> for Exec {
    type Error = anyhow::Error;

    fn try_from(command: Command) -> Result<Self> {
        let argv = match command {
            Command::Program(program) => vec![program],
            Command::Argv(argv) => argv,
        };
        Argv::new("exec", argv).map(Self)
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
            ("[printf, '']", &["printf", ""]),
        ] {
            assert_eq!(
                serde_saphyr::from_str::<Exec>(yaml)?.0.into_vec(),
                expected,
                "{yaml}"
            );
        }
        for invalid in ["''", "[]", "['', -l]", "{a: b}", r#"[sh, "a\0b"]"#] {
            assert!(
                serde_saphyr::from_str::<Exec>(invalid).is_err(),
                "{invalid}"
            );
        }
        Ok(())
    }
}
