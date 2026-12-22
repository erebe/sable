//! Discover the subordinate ID files that the launcher masks with empty files.
//!
//! Only the setuid `newuidmap` and `newgidmap` helpers read these files, and
//! Bubblewrap's `no_new_privs` keeps them from gaining privileges. Tools such as
//! rootless Podman find ranges for the user, call the helpers and fail. With no
//! ranges listed, they fall back to mapping the user's own ID only.

use std::path::{Path, PathBuf};

const FILES: [&str; 2] = ["/etc/subuid", "/etc/subgid"];

/// The sandbox paths of the subordinate ID files present under `root`, the host
/// directory that appears as `/`. Missing files are left out, so masking them
/// never creates an empty file in an overlay.
pub(crate) fn discover(root: &Path) -> Vec<PathBuf> {
    FILES
        .iter()
        .map(PathBuf::from)
        .filter(|path| {
            path.strip_prefix("/")
                .is_ok_and(|relative| root.join(relative).is_file())
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Result;
    use std::fs;

    #[test]
    fn only_existing_subid_files_under_the_root_are_found() -> Result<()> {
        let root = tempfile::tempdir()?;
        let etc = root.path().join("etc");
        fs::create_dir_all(&etc)?;
        assert!(discover(root.path()).is_empty());

        fs::write(etc.join("subuid"), "ada:100000:65536\n")?;
        fs::create_dir(etc.join("subgid"))?;
        assert_eq!(discover(root.path()), [PathBuf::from("/etc/subuid")]);
        Ok(())
    }
}
