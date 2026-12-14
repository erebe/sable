//! Check conflicts and apply only the entries selected by the overlay scan.

use anyhow::{Context, Result, bail, ensure};
use rustix::fs::{Access, OFlags, access};
use std::{
    fs::{self, File},
    io::{self, IsTerminal, Write},
    os::unix::{ffi::OsStrExt, fs::OpenOptionsExt},
    path::Path,
    process::{Command, Stdio},
    time::SystemTime,
};

use crate::{
    changes::{self, Change, Op, metadata},
    cli::ChangeSelection,
    store::{Lock, Store},
};

pub(super) fn run(
    store: &Store,
    selection: ChangeSelection,
    force: bool,
    yes: bool,
    lock: Lock,
) -> Result<()> {
    let sandbox = store.open_existing(&selection.name, lock)?;
    let filter = selection.filter.as_path();
    let upper = sandbox.upper();
    let stamp = sandbox.path.join(".created");
    let baseline = match metadata(&stamp)? {
        Some(m) => {
            ensure!(m.is_file(), "invalid .created stamp");
            m.modified()?
        }
        None => {
            eprintln!("Warning: no .created stamp, using the age of upper/");
            upper.metadata()?.modified()?
        }
    };
    let changes = changes::scan(&upper, filter)?;
    if changes.is_empty() {
        println!("nothing to merge");
        return Ok(());
    }
    validate(&changes, &store.root, baseline, force)?;
    if !yes {
        ensure!(
            io::stdin().is_terminal(),
            "not a terminal, pass -y to merge without asking"
        );
        changes::print(&changes);
        eprint!(
            "Apply these {} change(s) to the real disk? [y/N] ",
            changes.len()
        );
        let mut line = String::new();
        io::stdin().read_line(&mut line)?;
        ensure!(
            line.trim().eq_ignore_ascii_case("y"),
            "aborted, nothing merged"
        );
        ensure!(
            changes == changes::scan(&upper, filter)?,
            "changes differ from preview, retry merge"
        );
        validate(&changes, &store.root, baseline, force)?;
    }
    apply(&changes, &upper)
        .context("merge failed, some host changes may already have been applied")?;
    // Advancing the shared timestamp would hide conflicts outside a partial merge.
    if filter == Path::new("/") {
        File::options()
            .write(true)
            .create(true)
            .truncate(false)
            .custom_flags(OFlags::NOFOLLOW.bits() as i32)
            .open(stamp)?
            .set_modified(SystemTime::now())?;
    }
    println!(
        "merged {} change(s). Saved overlay retained at {}",
        changes.len(),
        sandbox.path.display()
    );
    Ok(())
}

fn validate(changes: &[Change], store: &Path, baseline: SystemTime, force: bool) -> Result<()> {
    let mut conflicts = Vec::new();
    for change in changes {
        let path = &change.path;
        ensure!(
            !path.starts_with(store) && !store.starts_with(path),
            "refusing to overwrite the sandbox store via {}",
            path.display()
        );
        // New directories and their descendants will be created by rsync.
        // Check the nearest existing parent, never a symlink target.
        let mut parent = path.parent().unwrap();
        while !parent.is_dir() {
            parent = parent.parent().context("missing parent")?;
        }
        ensure!(
            parent.canonicalize()? == parent,
            "symlink in merge destination {}",
            path.display()
        );
        access(parent, Access::WRITE_OK | Access::EXEC_OK)
            .with_context(|| format!("cannot write to {}, nothing merged", parent.display()))?;
        if !force && change.op != Op::Add && newer(path, baseline)? {
            conflicts.push(path.display().to_string());
        }
    }
    if !conflicts.is_empty() {
        bail!(
            "host paths changed since sandbox creation or last merge, nothing merged (use --force to override)\n{}",
            conflicts.join("\n")
        );
    }
    Ok(())
}

// Removing or replacing a directory would also discard edits to its contents.
fn newer(path: &Path, baseline: SystemTime) -> Result<bool> {
    let Some(meta) = metadata(path)? else {
        return Ok(false);
    };
    if meta.modified()? > baseline {
        return Ok(true);
    }
    if meta.is_dir() {
        for entry in path.read_dir()? {
            if newer(&entry?.path(), baseline)? {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn remove(path: &Path) -> Result<()> {
    match metadata(path)? {
        Some(m) if m.is_dir() => fs::remove_dir_all(path)?,
        Some(_) => fs::remove_file(path)?,
        None => (),
    }
    Ok(())
}

fn apply(changes: &[Change], upper: &Path) -> Result<()> {
    // Start rsync before touching replacements. A NUL-separated manifest
    // preserves arbitrary Unix paths and excludes whiteouts and overlay xattrs.
    let mut child = Command::new("rsync")
        .args([
            "-aH",
            "--checksum",
            "--no-implied-dirs",
            "--from0",
            "--files-from=-",
            "--",
        ])
        .arg(upper.join(""))
        .arg("/")
        .stdin(Stdio::piped())
        .spawn()
        .context("starting rsync")?;
    let mut send = || -> Result<()> {
        let mut input = child.stdin.take().context("missing rsync stdin")?;
        for change in changes.iter().filter(|c| c.op == Op::Replace) {
            remove(&change.path)?;
        }
        for change in changes.iter().filter(|c| c.op != Op::Delete) {
            input.write_all(change.path.strip_prefix("/")?.as_os_str().as_bytes())?;
            input.write_all(&[0])?;
        }
        Ok(())
    };
    let sent = send();
    let status = child.wait()?;
    sent?;
    ensure!(status.success(), "rsync exited with {status}");
    for change in changes.iter().filter(|c| c.op == Op::Delete) {
        remove(&change.path)?;
    }
    Ok(())
}
