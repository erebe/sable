//! Resolve saved destinations for both views and render the plain table.

use crate::{
    command::launch::{LaunchPlan, Step, entry_step},
    utils::{bwrap::Bind, mounts::Entry},
};
use anyhow::{Result, bail};
use std::{fmt::Write, path::Path};

/// The saved section an entry came from, independent of how it is mounted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    Automatic,
    /// The original index identifies the selected entry even at stacked destinations.
    Explicit(usize),
}

impl Origin {
    /// Origin shown in the tree and plain table.
    pub fn label(self) -> &'static str {
        match self {
            Self::Automatic => "auto",
            Self::Explicit(_) => "explicit",
        }
    }
}

/// The saved setup operations include more kinds than `layout add` accepts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Tmpfs,
    Overlay,
    Bind,
    RoBind,
    OptionalRoBind,
    File,
    Symlink,
    Directory,
}

impl Kind {
    /// Short label for the resolved launch operation.
    pub fn label(self) -> &'static str {
        match self {
            Self::Tmpfs => "tmpfs",
            Self::Overlay => "overlay",
            Self::Bind => "bind",
            Self::RoBind => "ro-bind",
            Self::OptionalRoBind => "ro-bind?",
            Self::File => "file",
            Self::Symlink => "symlink",
            Self::Directory => "dir",
        }
    }
}

/// Keep the original path for comparison, never the escaped display string.
pub struct Row<'a> {
    pub path: &'a Path,
    pub origin: Origin,
    pub kind: Kind,
    pub dst: String,
    pub src: Option<String>,
}

impl<'a> Row<'a> {
    fn new(entry: &'a Entry, origin: Origin, root: &Path) -> Result<Self> {
        let (kind, src) = match entry_step(entry, root)? {
            Step::Tmpfs { .. } => (Kind::Tmpfs, None),
            Step::Overlay { src, .. } => (Kind::Overlay, Some(src)),
            Step::Bind {
                kind: Bind::ReadWrite,
                src,
                ..
            } => (Kind::Bind, Some(src)),
            Step::Bind {
                kind: Bind::ReadOnly,
                src,
                ..
            } => (Kind::RoBind, Some(src)),
            Step::Bind {
                kind: Bind::TryReadOnly,
                src,
                ..
            } => (Kind::OptionalRoBind, Some(src)),
            Step::CopyFile { src, .. } => (Kind::File, Some(src)),
            Step::Symlink { target, .. } => (Kind::Symlink, Some(target)),
            Step::Dir(_) => (Kind::Directory, None),
            _ => bail!("unexpected saved mount at {}", entry.path.display()),
        };
        Ok(Self {
            path: &entry.path,
            origin,
            kind,
            dst: cell(&entry.path),
            src: src.as_deref().map(cell),
        })
    }
}

/// Resolve both saved groups without probing the host or changing application order.
pub fn from_plan(plan: &LaunchPlan) -> Result<Vec<Row<'_>>> {
    rows(&plan.root, &plan.mounts.entries, &plan.extra.entries)
}

/// Automatic entries use the configured root. Explicit sources are host paths.
/// Stable sorting keeps stacked mounts in application order at each destination.
pub fn rows<'a>(root: &Path, automatic: &'a [Entry], extra: &'a [Entry]) -> Result<Vec<Row<'a>>> {
    let mut rows = automatic
        .iter()
        .map(|e| Row::new(e, Origin::Automatic, root))
        .chain(
            extra
                .iter()
                .enumerate()
                .map(|(index, e)| Row::new(e, Origin::Explicit(index), Path::new("/"))),
        )
        .collect::<Result<Vec<_>>>()?;
    rows.sort_by_key(|row| row.path);
    Ok(rows)
}

/// Align the optional source or link target after the widest destination.
pub fn render(rows: &[Row]) -> Result<String> {
    let width = |cell: fn(&Row) -> usize| rows.iter().map(cell).max().unwrap_or(0);
    let position_width = rows.len().to_string().len();
    let origin_width = width(|row| row.origin.label().len());
    let type_width = width(|row| row.kind.label().len());
    let dst_width = width(|row| row.dst.chars().count());
    let mut table = String::new();
    for (position, row) in (1..).zip(rows) {
        write!(
            table,
            "{position:>position_width$}  {:<origin_width$}  {:<type_width$}  ",
            row.origin.label(),
            row.kind.label()
        )?;
        match &row.src {
            Some(src) => writeln!(table, "{:<dst_width$}  {src}", row.dst)?,
            None => writeln!(table, "{}", row.dst)?,
        }
    }
    Ok(table)
}

/// Escape controls so each mount stays on one line in either view.
pub fn cell(path: &Path) -> String {
    let mut cell = String::new();
    for c in path.display().to_string().chars() {
        if c.is_control() {
            cell.extend(c.escape_default());
        } else {
            cell.push(c);
        }
    }
    cell
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{command::layout::tests::entry, utils::mounts::EntryKind};

    #[test]
    fn automatic_entries_follow_launch_resolution_under_alternate_roots() -> Result<()> {
        let auto = [
            entry("/a", EntryKind::Directory { overlayable: true }),
            entry("/b", EntryKind::Directory { overlayable: false }),
            entry("/c", EntryKind::ParentDirectory),
            entry("/d", EntryKind::OptionalReadOnlyBind),
            entry(
                "/e",
                EntryKind::Symlink {
                    target: "usr/bin".into(),
                },
            ),
            entry("/f", EntryKind::File { size: 1024 * 1024 }),
            entry(
                "/g",
                EntryKind::File {
                    size: 1024 * 1024 + 1,
                },
            ),
        ];
        let rows = rows(Path::new("/image"), &auto, &[])?;
        assert_eq!(
            render(&rows)?,
            "1  auto  overlay   /a  /image/a
2  auto  ro-bind   /b  /image/b
3  auto  dir       /c
4  auto  ro-bind?  /d  /image/d
5  auto  symlink   /e  usr/bin
6  auto  file      /f  /image/f
7  auto  ro-bind   /g  /image/g
"
        );
        Ok(())
    }

    #[test]
    fn parents_come_first_and_ties_keep_launch_order() -> Result<()> {
        let auto = [entry("/app", EntryKind::ParentDirectory)];
        let extra = [
            entry("/app-x", EntryKind::Tmpfs { mode: None }),
            entry("/app/café", EntryKind::Bind { src: "/srv".into() }),
            entry("/app", EntryKind::ReadOnlyBind { src: "/etc".into() }),
            entry("/app", EntryKind::Tmpfs { mode: None }),
        ];
        let rows = rows(Path::new("/image"), &auto, &extra)?;
        assert_eq!(rows[1].origin, Origin::Explicit(2));
        assert_eq!(rows[2].origin, Origin::Explicit(3));
        assert_eq!(rows[4].origin, Origin::Explicit(0));
        assert_eq!(
            render(&rows)?,
            "1  auto      dir      /app
2  explicit  ro-bind  /app       /etc
3  explicit  tmpfs    /app
4  explicit  bind     /app/café  /srv
5  explicit  tmpfs    /app-x
"
        );
        assert_eq!(render(&[])?, "");
        Ok(())
    }

    #[test]
    fn control_characters_in_paths_are_escaped() -> Result<()> {
        let mounts = [entry(
            "/a\tb",
            EntryKind::Bind {
                src: "/c\nd".into(),
            },
        )];
        let rows = rows(Path::new("/"), &[], &mounts)?;
        assert_eq!(render(&rows)?, "1  explicit  bind  /a\\tb  /c\\nd\n");
        Ok(())
    }
}
