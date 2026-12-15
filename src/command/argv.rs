//! Commands shared by launch profiles and saved sandboxes.

use anyhow::{Result, ensure};

/// A nonempty program name and its arguments, ready to pass to a process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Argv(Vec<String>);

impl Argv {
    pub(super) fn new(field: &str, argv: Vec<String>) -> Result<Self> {
        ensure!(
            argv.first().is_some_and(|program| !program.is_empty()),
            "{field} must name a program"
        );
        ensure!(
            !argv.iter().any(|arg| arg.contains('\0')),
            "{field} contains a NUL byte"
        );
        Ok(Self(argv))
    }

    pub(super) fn program(&self) -> &str {
        &self.0[0]
    }

    pub(super) fn args(&self) -> &[String] {
        &self.0[1..]
    }

    pub(super) fn as_slice(&self) -> &[String] {
        &self.0
    }

    pub(super) fn into_vec(self) -> Vec<String> {
        self.0
    }
}
