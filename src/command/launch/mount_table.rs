//! Render the explicit mounts shown by `sbl layout list` as a table whose columns
//! line up.

use anyhow::{Result, bail};
use std::{fmt::Write, path::Path};

use crate::{
    cli::MountType,
    utils::mounts::{Entry, EntryKind},
};

const GAP: &str = "  ";

/// One line of the table: the position `layout remove` accepts, and printable cells.
struct Row {
    position: usize,
    mount_type: MountType,
    dst: String,
    src: Option<String>,
}

impl Row {
    fn new(position: usize, Entry { path, kind }: &Entry) -> Result<Self> {
        let (mount_type, src): (_, Option<&Path>) = match kind {
            EntryKind::Tmpfs { .. } => (MountType::Tmpfs, None),
            EntryKind::Overlay { src } => (MountType::Overlay, Some(src)),
            EntryKind::Bind { src } => (MountType::Bind, Some(src)),
            EntryKind::ReadOnlyBind { src } => (MountType::RoBind, Some(src)),
            EntryKind::CopyFile { src, .. } => (MountType::File, Some(src)),
            _ => bail!("unexpected profile entry at {}", path.display()),
        };
        Ok(Self {
            position,
            mount_type,
            dst: cell(path),
            src: src.map(cell),
        })
    }
}

/// Render numbered mounts, one per line: position, type, sandbox destination, then
/// the host source if any. Each column is as wide as its widest cell, so every
/// source starts at the same offset.
pub(super) fn render<'a>(mounts: impl IntoIterator<Item = (usize, &'a Entry)>) -> Result<String> {
    let rows = mounts
        .into_iter()
        .map(|(position, entry)| Row::new(position, entry))
        .collect::<Result<Vec<_>>>()?;
    let width = |cell: fn(&Row) -> usize| rows.iter().map(cell).max().unwrap_or(0);
    let position_width = width(|row| row.position.to_string().len());
    let type_width = width(|row| row.mount_type.to_string().len());
    let dst_width = width(|row| row.dst.chars().count());

    let mut table = String::new();
    for Row {
        position,
        mount_type,
        dst,
        src,
    } in &rows
    {
        write!(
            table,
            "{position:>position_width$}{GAP}{mount_type:<type_width$}{GAP}"
        )?;
        match src {
            Some(src) => writeln!(table, "{dst:<dst_width$}{GAP}{src}")?,
            None => writeln!(table, "{dst}")?,
        }
    }
    Ok(table)
}

/// Escape control characters such as newlines and tabs, so each mount stays on one
/// line and its columns stay aligned.
fn cell(path: &Path) -> String {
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

    fn entry(path: &str, kind: EntryKind) -> Entry {
        Entry {
            path: path.into(),
            kind,
        }
    }

    #[test]
    fn columns_are_as_wide_as_their_widest_cell() -> Result<()> {
        let mounts = [
            entry("/home/ada", EntryKind::Tmpfs { mode: None }),
            entry(
                "/home/ada/work/café",
                EntryKind::Overlay {
                    src: "/projects/café".into(),
                },
            ),
            entry("/data", EntryKind::Bind { src: "/srv".into() }),
            entry("/config", EntryKind::ReadOnlyBind { src: "/etc".into() }),
            entry(
                "/home/ada/notes",
                EntryKind::CopyFile {
                    src: "/template".into(),
                    mode: Some(0o600),
                },
            ),
        ];
        let positions = [1, 2, 3, 9, 10];
        assert_eq!(
            render(positions.into_iter().zip(&mounts))?,
            " 1  tmpfs    /home/ada
 2  overlay  /home/ada/work/café  /projects/café
 3  bind     /data                /srv
 9  ro-bind  /config              /etc
10  file     /home/ada/notes      /template
"
        );
        assert_eq!(render([])?, "");
        Ok(())
    }

    #[test]
    fn control_characters_in_paths_are_escaped() -> Result<()> {
        let mount = entry(
            "/a\tb",
            EntryKind::Bind {
                src: "/c\nd".into(),
            },
        );
        assert_eq!(render([(1, &mount)])?, "1  bind  /a\\tb  /c\\nd\n");
        Ok(())
    }

    #[test]
    fn entries_that_are_not_explicit_mounts_are_refused() {
        let mount = entry("/dst", EntryKind::ParentDirectory);
        assert!(render([(1, &mount)]).is_err());
    }
}
