//! Inspect launch profiles without creating a sandbox, and help write them.

use anyhow::{Result, bail};
use std::{
    io::{self, Write},
    path::Path,
};

use super::launch;
use crate::cli::{ProfileCheck, ProfileCommand, UserDirs};

pub(super) fn run(command: ProfileCommand) -> Result<()> {
    match command {
        ProfileCommand::Check(check) => match (&check.name, check.all) {
            (_, true) => check_all(&check),
            (Some(name), false) => check_one(name, &check),
            // clap requires a name without --all.
            (None, false) => bail!("expected a sandbox name or --all"),
        },
        ProfileCommand::Llm { dirs } => llm(&dirs),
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

/// Print the guide, then what this machine already has, so an LLM can reuse it.
fn llm(dirs: &UserDirs) -> Result<()> {
    let launch::ProfileCatalog {
        dir,
        profiles,
        partials,
    } = launch::profile_catalog(dirs)?;
    let mut out = io::stdout().lock();
    write!(out, "{}", launch::PROFILE_GUIDE)?;
    writeln!(out, "\n## This machine\n")?;
    if !dir.is_dir() {
        writeln!(
            out,
            "The profile directory `{}` does not exist yet. Create it, and its \
             `partials/` subdirectory, to add profiles.",
            dir.display()
        )?;
        return Ok(());
    }
    writeln!(out, "Profile directory: `{}`\n", dir.display())?;
    writeln!(out, "Profiles, in the order the scan tries them:\n")?;
    if profiles.is_empty() {
        writeln!(out, "- none yet")?;
    }
    for file in &profiles {
        let name = file_name(file);
        match launch::match_name(file) {
            Ok(pattern) => writeln!(out, "- `{name}`: match_name `{pattern}`")?,
            Err(error) => {
                // Parse errors quote the file over several lines; the first says what is wrong.
                let error = format!("{error:#}");
                let reason = error.lines().next().unwrap_or_default();
                writeln!(out, "- `{name}`: skipped by the scan: {reason}")?;
            }
        }
    }
    writeln!(out, "\nPartials you can import:\n")?;
    if partials.is_empty() {
        writeln!(out, "- none yet")?;
    }
    for file in &partials {
        let stem = file.file_stem().unwrap_or_default().to_string_lossy();
        writeln!(out, "- `{stem}`")?;
    }
    writeln!(
        out,
        "\nRead these files before writing new ones, and run `sbl profile check --all` \
         after changing any of them."
    )?;
    Ok(())
}

fn file_name(file: &Path) -> std::borrow::Cow<'_, str> {
    file.file_name().unwrap_or_default().to_string_lossy()
}
