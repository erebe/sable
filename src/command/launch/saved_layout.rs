//! Inspect the explicit mounts saved in a sandbox's config.

use anyhow::{Result, bail};
use std::path::Path;

use super::config;
use crate::{
    cli::{LayoutCommand, MountType},
    store::Store,
    utils::mounts::{Entry, EntryKind},
};

pub(super) fn run(store: &Store, command: LayoutCommand) -> Result<()> {
    match command {
        LayoutCommand::List { name } => list(store, &name),
    }
}

fn list(store: &Store, name: &str) -> Result<()> {
    let plan = config::load_file(&store.inspect_config(name)?)?;
    for (index, entry) in plan.extra.entries.iter().enumerate() {
        println!("{}", describe(index + 1, entry)?);
    }
    Ok(())
}

/// One tab-separated line: position, type, destination, then the source if any.
fn describe(position: usize, Entry { path, kind }: &Entry) -> Result<String> {
    let (mount_type, src): (_, Option<&Path>) = match kind {
        EntryKind::Tmpfs { .. } => (MountType::Tmpfs, None),
        EntryKind::Overlay { src } => (MountType::Overlay, Some(src)),
        EntryKind::Bind { src } => (MountType::Bind, Some(src)),
        EntryKind::ReadOnlyBind { src } => (MountType::RoBind, Some(src)),
        EntryKind::CopyFile { src, .. } => (MountType::File, Some(src)),
        _ => bail!("unexpected profile entry at {}", path.display()),
    };
    let mut line = format!("{position}\t{mount_type}\t{}", path.display());
    if let Some(src) = src {
        line.push('\t');
        line.push_str(&src.display().to_string());
    }
    Ok(line)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_mount_is_described_with_its_profile_type_and_source() -> Result<()> {
        let entry = |path: &str, kind| Entry {
            path: path.into(),
            kind,
        };
        for (position, kind, expected) in [
            (1, EntryKind::Tmpfs { mode: None }, "1\ttmpfs\t/dst"),
            (
                2,
                EntryKind::Overlay { src: "/src".into() },
                "2\toverlay\t/dst\t/src",
            ),
            (
                3,
                EntryKind::Bind { src: "/src".into() },
                "3\tbind\t/dst\t/src",
            ),
            (
                4,
                EntryKind::ReadOnlyBind { src: "/src".into() },
                "4\tro-bind\t/dst\t/src",
            ),
            (
                5,
                EntryKind::CopyFile {
                    src: "/src".into(),
                    mode: Some(0o600),
                },
                "5\tfile\t/dst\t/src",
            ),
        ] {
            assert_eq!(describe(position, &entry("/dst", kind))?, expected);
        }
        assert!(describe(1, &entry("/dst", EntryKind::ParentDirectory)).is_err());
        Ok(())
    }
}
