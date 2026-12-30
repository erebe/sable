//! The Bubblewrap operations a launch is made of, and how a saved entry becomes one.

use anyhow::Result;
use std::{
    ffi::OsString,
    path::{Path, PathBuf},
};

use crate::utils::{
    account::RuntimeOwner,
    bwrap::Bind,
    mounts::{Entry, EntryKind},
};

/// Discovered files up to this size are copied in rather than bound.
pub(super) const MAX_COPIED_FILE_SIZE: u64 = 1024 * 1024;

/// One Bubblewrap operation, in the order it must be applied. Host paths are
/// resolved; the adapter prepares layers, private runtime storage and copied files.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::command) enum Step {
    SetEnv {
        key: String,
        value: OsString,
    },
    ProcAndDev,
    Tmpfs {
        path: PathBuf,
        mode: Option<u32>,
    },
    /// Per-launch storage for the selected user, not their live host directory.
    PrivateRuntime {
        path: PathBuf,
        owner: RuntimeOwner,
    },
    Bind {
        kind: Bind,
        src: PathBuf,
        dst: PathBuf,
    },
    Dir {
        path: PathBuf,
        mode: Option<u32>,
    },
    Symlink {
        target: PathBuf,
        link: PathBuf,
    },
    CopyFile {
        src: PathBuf,
        dst: PathBuf,
        mode: Option<u32>,
    },
    /// A copy-on-write view of a host directory, backed by the sandbox's layers.
    Overlay {
        src: PathBuf,
        dst: PathBuf,
    },
    /// A read-only file holding `data`, kept only in memory.
    ReadOnlyData {
        data: String,
        dst: PathBuf,
    },
    UnshareNetwork,
    Chdir(PathBuf),
}

impl Step {
    pub(super) fn bind(kind: Bind, src: &Path, dst: &Path) -> Self {
        Self::Bind {
            kind,
            src: src.to_owned(),
            dst: dst.to_owned(),
        }
    }

    /// Bind a host path read-only at the same place in the sandbox.
    pub(super) fn read_only(path: impl AsRef<Path>) -> Self {
        let path = path.as_ref();
        Self::bind(Bind::ReadOnly, path, path)
    }
}

/// Resolve a saved entry identically for the launch sequence and the layout browser.
pub(in crate::command) fn entry_step(Entry { path, kind }: &Entry, root: &Path) -> Result<Step> {
    // Discovered entries use sandbox paths. Explicit sources are already host paths.
    let source = || -> Result<PathBuf> { Ok(root.join(path.strip_prefix("/")?)) };
    Ok(match kind {
        EntryKind::Bind { src } => Step::bind(Bind::ReadWrite, src, path),
        EntryKind::Overlay { src } => Step::Overlay {
            src: src.clone(),
            dst: path.clone(),
        },
        EntryKind::Tmpfs { mode } => Step::Tmpfs {
            path: path.clone(),
            mode: *mode,
        },
        EntryKind::CopyFile { src, mode } => Step::CopyFile {
            src: src.clone(),
            dst: path.clone(),
            mode: *mode,
        },
        EntryKind::Symlink { target } => Step::Symlink {
            target: target.clone(),
            link: path.clone(),
        },
        EntryKind::File { size } if *size <= MAX_COPIED_FILE_SIZE => Step::CopyFile {
            src: source()?,
            dst: path.clone(),
            mode: None,
        },
        EntryKind::ReadOnlyBind { src } => Step::bind(Bind::ReadOnly, src, path),
        EntryKind::File { .. } | EntryKind::Directory { overlayable: false } => {
            Step::bind(Bind::ReadOnly, &source()?, path)
        }
        EntryKind::OptionalReadOnlyBind => Step::bind(Bind::TryReadOnly, &source()?, path),
        EntryKind::ParentDirectory => Step::Dir {
            path: path.clone(),
            mode: None,
        },
        EntryKind::Directory { overlayable: true } => Step::Overlay {
            src: source()?,
            dst: path.clone(),
        },
    })
}
