//! Inspect launch profiles without creating a sandbox.

use anyhow::Result;
use std::io::{self, Write};

use super::launch;
use crate::cli::{ProfileCheck, ProfileCommand};

pub(super) fn run(command: ProfileCommand) -> Result<()> {
    match command {
        ProfileCommand::Check(check) => check_one(&check),
    }
}

/// Print the profile a new sandbox would get, after the files the scan skipped.
fn check_one(check: &ProfileCheck) -> Result<()> {
    let dry_run = launch::dry_run(&check.name, check.profile.as_deref(), &check.dirs)?;
    for skipped in &dry_run.skipped {
        eprintln!(
            "warning: skipped {}: {:#}",
            skipped.file.display(),
            skipped.error
        );
    }
    io::stdout().write_all(dry_run.report.to_yaml()?.as_bytes())?;
    Ok(())
}
