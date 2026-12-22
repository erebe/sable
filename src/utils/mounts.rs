//! Discover the host filesystem layout without creating mounts or changing the host.

use anyhow::{Context, Result};
use linuxutils_mount::MountTable;
use rustix::fs::{Access, access};
use std::{
    collections::HashMap,
    fs::{DirEntry, File},
    io::BufReader,
    path::{Path, PathBuf},
};

/// Entries are ordered so that a parent always precedes its children.
#[derive(Debug, Default)]
pub(crate) struct Layout {
    pub entries: Vec<Entry>,
    /// Omit hidden paths and picker roots from automatic mounts.
    pub excluded_roots: Vec<PathBuf>,
}

impl Layout {
    pub(crate) fn excludes(&self, path: &Path) -> bool {
        self.excluded_roots
            .iter()
            .any(|root| path.starts_with(root))
    }

    /// Host paths under `root` that discovery leaves to these explicit mounts: each
    /// mount covering an overlay source, so a parent automatic overlay never mounts
    /// the same persistent upper/work directories a second time.
    pub(crate) fn left_to_explicit_mounts(&self, root: &Path) -> Result<Vec<PathBuf>> {
        let mut paths = Vec::new();
        for mount in &self.entries {
            let host = root.join(mount.path.strip_prefix("/")?);
            if self.entries.iter().any(
                |entry| matches!(&entry.kind, EntryKind::Overlay { src } if src.starts_with(&host)),
            ) {
                paths.push(host);
            }
        }
        Ok(paths)
    }

    /// Append entries in mount order.
    pub(crate) fn merge(mut self, other: Self) -> Self {
        self.entries.extend(other.entries);
        self.excluded_roots.extend(other.excluded_roots);
        self
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Entry {
    pub path: PathBuf,
    pub kind: EntryKind,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum EntryKind {
    Symlink {
        target: PathBuf,
    },
    File {
        size: u64,
    },
    /// A writable host mount at the entry's destination.
    Bind {
        src: PathBuf,
    },
    /// A copy-on-write view of a host directory at the entry's destination.
    Overlay {
        src: PathBuf,
    },
    /// Mount an empty temporary filesystem over the path.
    Tmpfs {
        mode: Option<u32>,
    },
    /// Copy a host file into the sandbox regardless of its size.
    CopyFile {
        src: PathBuf,
        mode: Option<u32>,
    },
    /// A read-only host mount at the entry's destination, including Unix sockets.
    ReadOnlyBind {
        src: PathBuf,
    },
    OptionalReadOnlyBind,
    /// Create an empty directory before mounting any selected children.
    ParentDirectory,
    Directory {
        overlayable: bool,
    },
}

#[derive(Clone, Debug)]
pub(crate) struct Mounts {
    overlayable_by_target: HashMap<PathBuf, bool>,
}

impl Mounts {
    /// Discover the host layout, excluding paths hidden or rebuilt by the profile.
    pub(crate) fn discover(root: &Path, profile: &Layout) -> Result<Layout> {
        if profile.excludes(root) {
            return Ok(Layout::default());
        }
        let file = File::open("/proc/self/mountinfo").context("opening /proc/self/mountinfo")?;
        let table = MountTable::parse_mountinfo(BufReader::new(file))
            .context("reading /proc/self/mountinfo")?;
        let mounts = Self::select_mount(&table);
        let mut layout = Layout::default();
        // When the profile covers an overlay source, leave its enclosing
        // profile mount (e.g. a tmpfs over home) to the profile alone.
        let mut excluded = profile.excluded_roots.clone();
        excluded.extend(profile.left_to_explicit_mounts(root)?);
        mounts.visit(root, Path::new("/"), &excluded, &mut layout.entries)?;
        Ok(layout)
    }

    fn select_mount(table: &MountTable) -> Self {
        // review: keep only the mount that are overlayable
        let mut overlayable_by_target = HashMap::with_capacity(table.len());
        for entry in table.iter() {
            let overlayable = matches!(
                entry.fstype.as_str(),
                "xfs" | "ext4" | "ext3" | "btrfs" | "f2fs" | "tmpfs" | "zfs" | "bcachefs"
            );
            overlayable_by_target.insert(entry.target.clone(), overlayable);
        }
        Self {
            overlayable_by_target,
        }
    }

    fn has_submount(&self, path: &Path) -> bool {
        self.overlayable_by_target
            .keys()
            .any(|m| m != path && m.starts_with(path))
    }

    fn overlayable(&self, path: &Path) -> bool {
        // The closest mounted ancestor determines the filesystem for this path.
        *path
            .ancestors()
            .find_map(|p| self.overlayable_by_target.get(p))
            .unwrap_or(&false)
    }

    // Mountinfo omits ordinary siblings like /usr and the /bin symlink. List /
    // once, descending only towards nested mounts and excluded paths.
    // reviews: return the entries instead of taking &mut
    fn visit(
        &self,
        parent: &Path,
        dst: &Path,
        excluded: &[PathBuf],
        entries: &mut Vec<Entry>,
    ) -> Result<()> {
        for child in parent
            .read_dir()
            .with_context(|| format!("listing {}", parent.display()))?
        {
            let child = child?;
            let src = child.path();
            let path = dst.join(child.file_name());
            if excluded.contains(&src) || (dst == Path::new("/") && skip_root_entry(&path)) {
                continue;
            }

            let Some(kind) = self
                .classify(&child, &src, excluded)
                .with_context(|| format!("inspecting {}", src.display()))?
            else {
                continue;
            };
            let descend = kind == EntryKind::ParentDirectory;
            entries.push(Entry {
                path: path.clone(),
                kind,
            });
            if descend {
                self.visit(&src, &path, excluded, entries)?;
            }
        }
        Ok(())
    }

    fn classify(
        &self,
        entry: &DirEntry,
        path: &Path,
        excluded: &[PathBuf],
    ) -> Result<Option<EntryKind>> {
        let kind = entry.file_type()?;
        if kind.is_symlink() {
            return Ok(Some(EntryKind::Symlink {
                target: path.read_link()?,
            }));
        }
        if kind.is_dir() {
            let directory = if access(path, Access::READ_OK | Access::EXEC_OK).is_err() {
                EntryKind::OptionalReadOnlyBind
            } else if excluded.iter().any(|dir| dir.starts_with(path)) || self.has_submount(path) {
                EntryKind::ParentDirectory
            } else {
                EntryKind::Directory {
                    overlayable: self.overlayable(path),
                }
            };
            return Ok(Some(directory));
        }
        if kind.is_file() && access(path, Access::READ_OK).is_ok() {
            return Ok(Some(EntryKind::File {
                size: entry.metadata()?.len(),
            }));
        }
        Ok(None)
    }
}

fn is_hidden(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|s| s.as_encoded_bytes().starts_with(b"."))
}

fn skip_root_entry(path: &Path) -> bool {
    // Skip root dotfiles and filesystems set up separately by the launcher.
    is_hidden(path)
        || matches!(
            path.to_str(),
            Some("/proc" | "/dev" | "/sys" | "/tmp" | "/run")
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mounts_from(input: &[u8]) -> Mounts {
        let table = MountTable::parse_mountinfo(input).unwrap();
        Mounts::select_mount(&table)
    }

    #[test]
    fn ordinary_root_paths_are_available_to_discovery() {
        for path in ["/boot", "/mnt", "/srv", "/workspaces"] {
            assert!(!skip_root_entry(Path::new(path)), "{path}");
        }
    }

    #[test]
    fn splits_only_mount_and_store_ancestors_in_parent_first_order() -> Result<()> {
        use std::{fs, os::unix::fs::symlink};

        let root = tempfile::tempdir()?;
        let data = root.path().join("data");
        let share = data.join("remote");
        let local = data.join("local");
        let store = root.path().join("state/store");
        fs::create_dir_all(&share)?;
        fs::create_dir_all(&local)?;
        fs::create_dir_all(&store)?;
        fs::write(local.join("covered"), "inside overlay")?;
        fs::write(store.join("private"), "hidden")?;
        fs::write(data.join(".file"), b"abc")?;
        symlink("local", data.join("link"))?;

        let mounts = Mounts {
            overlayable_by_target: HashMap::from([
                (root.path().to_owned(), true),
                (share.clone(), false),
            ]),
        };
        let mut entries = Vec::new();
        mounts.visit(
            root.path(),
            root.path(),
            std::slice::from_ref(&store),
            &mut entries,
        )?;
        let position = |path: &Path| entries.iter().position(|entry| entry.path == path).unwrap();
        let kind = |path: &Path| &entries[position(path)].kind;
        assert!(position(&data) < position(&share));
        assert_eq!(kind(&data), &EntryKind::ParentDirectory);
        assert_eq!(kind(&share), &EntryKind::Directory { overlayable: false });
        assert_eq!(kind(&local), &EntryKind::Directory { overlayable: true });
        assert_eq!(kind(&data.join(".file")), &EntryKind::File { size: 3 });
        assert_eq!(
            kind(&data.join("link")),
            &EntryKind::Symlink {
                target: "local".into()
            }
        );
        assert_eq!(kind(store.parent().unwrap()), &EntryKind::ParentDirectory);
        assert!(
            !entries
                .iter()
                .any(|e| e.path.starts_with(&store) || e.path == local.join("covered"))
        );
        Ok(())
    }

    #[test]
    fn only_explicit_mounts_covering_an_overlay_source_are_left_to_the_profile() -> Result<()> {
        let entry = |path: &str, kind| Entry {
            path: path.into(),
            kind,
        };
        let profile = Layout {
            entries: vec![
                entry("/home", EntryKind::Tmpfs { mode: None }),
                entry(
                    "/home/ada/work",
                    EntryKind::Overlay {
                        src: "/rootfs/home/ada/src".into(),
                    },
                ),
                entry(
                    "/home/ada/src",
                    EntryKind::Bind {
                        src: "/data".into(),
                    },
                ),
                entry("/opt", EntryKind::ReadOnlyBind { src: "/opt".into() }),
            ],
            excluded_roots: vec!["/srv".into()],
        };
        assert_eq!(
            profile.left_to_explicit_mounts(Path::new("/rootfs"))?,
            [Path::new("/rootfs/home"), Path::new("/rootfs/home/ada/src")]
        );
        Ok(())
    }

    #[test]
    fn distinguishes_mounts_from_parents_and_similar_prefixes() {
        let mounts = mounts_from(
            br"1 0 0:1 / / rw - xfs disk rw
2 1 0:2 / /data/my\040share rw shared:1 - nfs server rw
",
        );
        assert!(mounts.has_submount(Path::new("/data")));
        assert!(!mounts.has_submount(Path::new("/dat")));
        assert!(!mounts.has_submount(Path::new("/data/my share")));
        assert!(!mounts.overlayable(Path::new("/data/my share/docs")));
        assert!(mounts.overlayable(Path::new("/data/local")));
    }

    #[test]
    fn keeps_non_utf8_paths_and_decodes_backslashes() {
        use std::{ffi::OsStr, os::unix::ffi::OsStrExt};

        let input =
            b"1 0 0:1 / / rw - xfs disk rw\n2 1 0:2 / /dir/\xff\\134share rw - nfs server rw\n";
        let mounts = mounts_from(input);
        let path = Path::new(OsStr::from_bytes(b"/dir/\xff\\share/child"));
        assert!(!mounts.overlayable(path));
        assert!(mounts.overlayable(Path::new("/dir/other")));
    }

    #[test]
    fn rejects_incomplete_mount_tables() {
        assert!(
            MountTable::parse_mountinfo(&b"1 0 0:1 / / rw - xfs disk rw\n2 1 0:2 /"[..]).is_err()
        );
    }
}
