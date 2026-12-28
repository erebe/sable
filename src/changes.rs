//! Translate OverlayFS upper entries into host-relative changes without following links.

use anyhow::{Context, Result, ensure};
use std::{
    fs::Metadata,
    io::ErrorKind,
    os::unix::fs::{FileTypeExt, MetadataExt},
    path::{Path, PathBuf},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Op {
    Add,
    Modify,
    Delete,
    Replace,
}

impl Op {
    /// The letter `diff` prints before the path.
    pub(crate) fn letter(self) -> char {
        match self {
            Self::Add => 'A',
            Self::Modify => 'M',
            Self::Delete => 'D',
            Self::Replace => 'R',
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Change {
    pub op: Op,
    pub path: PathBuf,
    pub directory: bool,
}

pub(crate) fn print(changes: &[Change]) {
    for change in changes {
        let suffix = if change.directory { "/" } else { "" };
        println!("{} {}{suffix}", change.op.letter(), change.path.display());
    }
}

pub(crate) fn metadata(path: &Path) -> Result<Option<Metadata>> {
    match path.symlink_metadata() {
        Ok(meta) => Ok(Some(meta)),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err).with_context(|| format!("checking {}", path.display())),
    }
}

pub(crate) fn scan(upper: &Path, filter: &Path) -> Result<Vec<Change>> {
    let mut changes = Vec::new();
    visit(upper, Path::new("/"), filter, false, &mut changes)?;
    Ok(changes)
}

fn visit(
    upper: &Path,
    host: &Path,
    filter: &Path,
    new_tree: bool,
    out: &mut Vec<Change>,
) -> Result<()> {
    let mut entries = upper
        .read_dir()
        .with_context(|| format!("reading {}", upper.display()))?
        .collect::<std::io::Result<Vec<_>>>()?;
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let src = entry.path();
        let path = host.join(entry.file_name());
        // Walk only the requested subtree and the directories leading to it.
        let selected = path.starts_with(filter);
        if !selected && !(filter.starts_with(&path) && entry.file_type()?.is_dir()) {
            continue;
        }
        let meta = entry.metadata()?;
        let directory = meta.is_dir();
        let attr = |name| {
            xattr::get(&src, format!("user.overlay.{name}"))
                .with_context(|| format!("checking overlay metadata for {}", path.display()))
        };
        let whiteout = (meta.file_type().is_char_device() && meta.rdev() == 0)
            || (meta.is_file() && meta.len() == 0 && attr("whiteout")?.is_some());
        if whiteout {
            if !new_tree {
                out.push(Change {
                    op: Op::Delete,
                    path,
                    directory: false,
                });
            }
            continue;
        }
        if directory {
            ensure!(
                attr("redirect")?.is_none(),
                "{}: overlay directory redirects cannot be merged",
                path.display()
            );
        } else if meta.is_file() {
            ensure!(
                attr("metacopy")?.is_none(),
                "{}: metadata-only copy cannot be merged",
                path.display()
            );
        }
        // A replaced subtree has no remaining host children, even if the old
        // host path was a file or a link to a directory.
        let old = if new_tree { None } else { metadata(&path)? };
        if !selected {
            // Never replace an ancestor (including an opaque directory) to
            // merge a child. Compare the selected subtree with the live host.
            ensure!(
                old.is_none_or(|m| m.is_dir()),
                "cannot merge below {} without replacing it",
                path.display()
            );
            visit(&src, &path, filter, false, out)?;
            continue;
        }
        let op = match old {
            None => Some(Op::Add),
            Some(m) if m.is_dir() != directory => Some(Op::Replace),
            Some(_) if !directory => Some(Op::Modify),
            Some(_) if attr("opaque")?.as_deref() == Some(b"y") => Some(Op::Replace),
            Some(_) => None,
        };
        if !directory {
            out.extend(op.map(|op| Change {
                op,
                path,
                directory,
            }));
            continue;
        }
        let mut children = Vec::new();
        visit(&src, &path, filter, op.is_some(), &mut children)?;
        // An added directory with nothing to merge below it, often a mount point
        // that Bubblewrap created, would only leave an empty directory on the
        // host. A replaced one stays: merging it removes the host's content.
        if let Some(op) = op
            && !(op == Op::Add && children.is_empty())
        {
            out.push(Change {
                op,
                path,
                directory,
            });
        }
        out.extend(children);
    }
    Ok(())
}
