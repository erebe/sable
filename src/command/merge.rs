//! Check conflicts and apply only the entries selected by the overlay scan.

use anyhow::{Context, Result, bail, ensure};
use rustix::fs::{Access, access};
use std::{
    fs,
    io::{self, IsTerminal, Write},
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::SystemTime,
};

use super::changes_view::{self, Source};
use crate::{
    changes::{self, Change, Op, metadata},
    cli::ChangeSelection,
    store::{Lock, Sandbox, Store},
};

pub(super) fn run(
    store: &Store,
    selection: ChangeSelection,
    force: bool,
    yes: bool,
    lock: Lock,
) -> Result<()> {
    let sandbox = store.open_existing(&selection.name, lock)?;
    if sandbox.bypassed_lock() {
        eprintln!(
            "Warning: sandbox {} is busy, continuing without its lock",
            selection.name
        );
    }
    let mut merger = Merger::new(store, sandbox)?;
    let pending = merger.pending(&selection.filter, force)?;
    if pending.changes.is_empty() {
        println!("nothing to merge");
        return Ok(());
    }
    if !yes && io::stdin().is_terminal() && io::stdout().is_terminal() {
        return browse(store, &selection, &mut merger, force);
    }
    pending.refuse_conflicts()?;
    if !yes {
        ensure!(
            io::stdin().is_terminal(),
            "not a terminal, pass -y to merge without asking"
        );
        changes::print(&pending.changes);
        eprint!(
            "Apply these {} change(s) to the real disk? [y/N] ",
            pending.changes.len()
        );
        let mut line = String::new();
        io::stdin().read_line(&mut line)?;
        ensure!(
            line.trim().eq_ignore_ascii_case("y"),
            "aborted, nothing merged"
        );
        merger.recheck(&pending, force)?;
    }
    merger.commit(&pending)?;
    println!(
        "merged {} change(s). Saved overlay retained at {}",
        pending.changes.len(),
        merger.sandbox.path().display()
    );
    Ok(())
}

/// Merge from the change browser, then report what it merged.
fn browse(
    store: &Store,
    selection: &ChangeSelection,
    merger: &mut Merger,
    force: bool,
) -> Result<()> {
    let source = Source::Merge { merger, force };
    let merged = changes_view::browse(store, &selection.name, &selection.filter, source)?;
    if merged > 0 {
        println!(
            "merged {merged} change(s). Saved overlay retained at {}",
            merger.sandbox.path().display()
        );
    }
    Ok(())
}

/// A locked sandbox whose changes can be merged, in parts or all at once.
pub(super) struct Merger {
    sandbox: Sandbox,
    store_root: PathBuf,
    baseline: SystemTime,
}

/// The changes under a filter, as scanned and checked before asking to merge them.
#[derive(Debug)]
pub(super) struct Pending {
    pub filter: PathBuf,
    pub changes: Vec<Change>,
    /// Host paths changed since the baseline, empty when forced.
    pub conflicts: Vec<PathBuf>,
}

impl Pending {
    /// Refuse to merge over host paths changed since the baseline.
    pub(super) fn refuse_conflicts(&self) -> Result<()> {
        if self.conflicts.is_empty() {
            return Ok(());
        }
        let paths: Vec<_> = self
            .conflicts
            .iter()
            .map(|path| path.display().to_string())
            .collect();
        bail!(
            "host paths changed since sandbox creation or last merge, nothing merged (use --force to override)\n{}",
            paths.join("\n")
        )
    }
}

impl Merger {
    /// Hold the sandbox, and so its lock, until the merger is dropped.
    pub(super) fn new(store: &Store, sandbox: Sandbox) -> Result<Self> {
        Ok(Self {
            baseline: sandbox.baseline()?,
            store_root: store.root().to_owned(),
            sandbox,
        })
    }

    /// The sandbox's upper layer, where its changes are saved.
    pub(super) fn upper(&self) -> PathBuf {
        self.sandbox.upper()
    }

    /// Scan the changes under `filter` and check that they can be applied. Forcing
    /// skips the search for conflicts.
    pub(super) fn pending(&self, filter: &Path, force: bool) -> Result<Pending> {
        let changes = changes::scan(&self.sandbox.upper(), filter)?;
        let conflicts = validate(&changes, &self.store_root, self.baseline, force)?;
        Ok(Pending {
            filter: filter.to_owned(),
            changes,
            conflicts,
        })
    }

    /// Scan again after the user confirmed, and refuse if the changes moved or a
    /// conflict appeared since the preview.
    pub(super) fn recheck(&self, preview: &Pending, force: bool) -> Result<()> {
        let pending = self.pending(&preview.filter, force)?;
        ensure!(
            pending.changes == preview.changes,
            "changes differ from preview, retry merge"
        );
        pending.refuse_conflicts()
    }

    /// Apply the changes to the host. Only a full merge moves the conflict baseline.
    pub(super) fn commit(&mut self, pending: &Pending) -> Result<()> {
        apply(&pending.changes, &self.sandbox.upper())
            .context("merge failed, some host changes may already have been applied")?;
        if pending.filter == Path::new("/") {
            self.sandbox.mark_merged()?;
            self.baseline = self.sandbox.baseline()?;
        }
        Ok(())
    }
}

/// Refuse changes that would write the store or through a symlink, or that the
/// caller cannot write. Return the host paths changed since `baseline`.
fn validate(
    changes: &[Change],
    store: &Path,
    baseline: SystemTime,
    force: bool,
) -> Result<Vec<PathBuf>> {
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
            conflicts.push(path.clone());
        }
    }
    Ok(conflicts)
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
