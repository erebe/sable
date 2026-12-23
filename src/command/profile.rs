//! Inspect launch profiles without creating a sandbox.

use anyhow::{Result, bail};
use std::io::{self, Write};

use super::launch;
use crate::cli::{ProfileCheck, ProfileCommand};

pub(super) fn run(command: ProfileCommand) -> Result<()> {
    match command {
        ProfileCommand::Check(check) => match (&check.name, check.all) {
            (_, true) => check_all(&check),
            (Some(name), false) => check_one(name, &check),
            // clap requires a name without --all.
            (None, false) => bail!("expected a sandbox name or --all"),
        },
    }
}

/// Print the profile a new sandbox would get, after the files the scan skipped.
fn check_one(name: &str, check: &ProfileCheck) -> Result<()> {
    let dry_run = launch::dry_run(name, check.profile.as_deref(), &check.dirs)?;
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

/// Print one line per profile and partial, and fail if any of them failed.
fn check_all(check: &ProfileCheck) -> Result<()> {
    let checked = launch::lint(&check.dirs)?;
    let mut failed = 0;
    let mut stdout = io::stdout().lock();
    for launch::Checked { file, result } in &checked {
        match result {
            Ok(()) => writeln!(stdout, "ok     {}", file.display())?,
            Err(error) => {
                failed += 1;
                writeln!(stdout, "error  {}: {error:#}", file.display())?;
            }
        }
    }
    if checked.is_empty() {
        eprintln!("No profiles or partials to check");
    }
    if failed > 0 {
        bail!("{failed} of {} files failed", checked.len());
    }
    Ok(())
}
