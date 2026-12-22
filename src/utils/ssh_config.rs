//! Prepare system-wide OpenSSH client configuration for the sandbox.

use super::mounts::{Entry, EntryKind, Layout};
use anyhow::{Context, Result};
use rustix::fs::{Access, access};
use std::path::Path;

/// Discover system-wide OpenSSH client settings for the sandbox.
///
/// Distributions and administrators put configuration snippets in `ssh_config.d`,
/// for example `Host` blocks that set a proxy or identity file for specific hosts.
/// When `/etc/ssh/ssh_config` contains `Include /etc/ssh/ssh_config.d/*.conf`,
/// the client reads matching files in lexical order at that point in the config.
/// Sable copies the snippets into a temporary directory at the same path so the
/// client can follow the original `Include` without relying on host file ownership.
pub(crate) fn discover(store_root: &Path) -> Result<Layout> {
    config_layout(Path::new("/etc/ssh/ssh_config.d"), store_root)
}

fn config_layout(dir: &Path, store_root: &Path) -> Result<Layout> {
    let mut layout = Layout::default();
    if dir.starts_with(store_root) || !dir.is_dir() {
        return Ok(layout);
    }

    // OpenSSH checks the owner of included files. Host root can appear unmapped
    // inside the user namespace, so give the sandbox user its own copies.
    // Mount tmpfs first to keep the copies out of the persistent overlay.
    layout.entries.push(Entry {
        path: dir.to_owned(),
        kind: EntryKind::Tmpfs { mode: None },
    });
    for entry in dir
        .read_dir()
        .with_context(|| format!("listing {}", dir.display()))?
    {
        let entry = entry?;
        if entry.file_name().as_encoded_bytes().starts_with(b".") {
            continue;
        }
        // Distribution-provided drop-ins may be symlinks to files under /usr.
        let path = entry.path();
        if path.is_file() && access(&path, Access::READ_OK).is_ok() {
            layout.entries.push(Entry {
                path: path.clone(),
                kind: EntryKind::CopyFile {
                    src: path,
                    mode: Some(0o644),
                },
            });
        }
    }
    Ok(layout)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::symlink};

    #[test]
    fn missing_or_hidden_directory_adds_no_entries() -> Result<()> {
        let root = tempfile::tempdir()?;
        let dir = root.path().join("ssh_config.d");
        assert!(
            config_layout(&dir, &root.path().join("store"))?
                .entries
                .is_empty()
        );
        fs::create_dir(&dir)?;
        assert!(config_layout(&dir, root.path())?.entries.is_empty());
        assert!(config_layout(&dir, &dir)?.entries.is_empty());
        Ok(())
    }

    #[test]
    fn mounts_tmpfs_before_copying_visible_files_and_symlink_targets() -> Result<()> {
        let root = tempfile::tempdir()?;
        let dir = root.path().join("ssh_config.d");
        fs::create_dir_all(dir.join("subdir"))?;
        fs::write(dir.join(".ignored"), "")?;
        fs::write(dir.join("local.conf"), "")?;
        fs::write(root.path().join("vendor.conf"), "")?;
        symlink("../vendor.conf", dir.join("vendor.conf"))?;
        symlink("missing", dir.join("broken.conf"))?;

        let layout = config_layout(&dir, &root.path().join("store"))?;
        assert_eq!(layout.entries[0].path, dir);
        assert_eq!(layout.entries[0].kind, EntryKind::Tmpfs { mode: None });
        let mut files = Vec::new();
        for entry in &layout.entries[1..] {
            assert_eq!(
                entry.kind,
                EntryKind::CopyFile {
                    src: entry.path.clone(),
                    mode: Some(0o644)
                }
            );
            files.push(entry.path.clone());
        }
        files.sort();
        assert_eq!(files, [dir.join("local.conf"), dir.join("vendor.conf")]);
        Ok(())
    }
}
