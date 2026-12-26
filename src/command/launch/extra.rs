//! Build ordered extra mounts and recheck their host sources on each launch.

use anyhow::{Context, Result, ensure};
use std::{
    fs, io,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

use super::{
    picker,
    profile::{Mappings, Mount, Sources},
    validate_path,
};
use crate::utils::{
    mounts::{Entry, EntryKind, Layout},
    xdg_dirs,
};

pub(super) fn expand(
    mounts: Vec<Mount>,
    excluded_roots: Vec<PathBuf>,
    xdg_roots: &[PathBuf],
) -> Result<Layout> {
    let mut layout = Layout {
        entries: Vec::new(),
        excluded_roots,
    };
    for (index, mount) in mounts.into_iter().enumerate() {
        append(&mut layout, mount, xdg_roots).with_context(|| format!("layout.extra[{index}]"))?;
    }
    Ok(layout)
}

/// Expand one explicit mount at the end of the layout.
pub(in crate::command) fn append(
    layout: &mut Layout,
    mount: Mount,
    xdg_roots: &[PathBuf],
) -> Result<()> {
    let (sources, mode, kind): (_, _, fn(PathBuf) -> EntryKind) = match mount {
        Mount::Tmpfs { dst } => {
            layout.entries.extend(dst.into_iter().map(|path| Entry {
                path,
                kind: EntryKind::Tmpfs { mode: None },
            }));
            return Ok(());
        }
        Mount::Overlay(sources) => (sources, "overlay", |src| EntryKind::Overlay { src }),
        Mount::Bind(sources) => (sources, "bind", |src| EntryKind::Bind { src }),
        Mount::RoBind(sources) => (sources, "ro-bind", |src| EntryKind::ReadOnlyBind { src }),
        Mount::File(mappings) => (Sources::Paths(mappings), "file", |src| {
            EntryKind::CopyFile { src, mode: None }
        }),
    };
    match sources {
        Sources::Paths(Mappings { src, dst }) => {
            let dst = dst.unwrap_or_else(|| src.clone());
            for (src, path) in src.into_iter().zip(dst) {
                layout.entries.push(Entry {
                    path,
                    kind: kind(src),
                });
            }
        }
        Sources::User { user, dst } => {
            for (src, path) in picker::select(&user, dst.as_deref(), mode)? {
                layout.entries.push(Entry {
                    path,
                    kind: kind(src),
                });
            }
            layout.excluded_roots.extend(user);
        }
        Sources::Xdg { xdg } => {
            for path in xdg_dirs::discover(&xdg, xdg_roots)? {
                validate_path("xdg", &path)?;
                layout.entries.push(Entry {
                    kind: kind(path.clone()),
                    path,
                });
            }
        }
    }
    Ok(())
}

/// Recheck host paths on every launch. In particular, a file can now point at
/// its own writable bind destination even if the original profile was safe.
/// A missing source listed in `pending` is accepted: a new sandbox would create it.
pub(in crate::command) fn validate(
    layout: &Layout,
    mounts: &Layout,
    pending: &[PathBuf],
) -> Result<()> {
    for (index, Entry { path, kind }) in layout.entries.iter().enumerate() {
        validate_path("dst", path)?;
        let src = match kind {
            EntryKind::Tmpfs { .. } => continue,
            EntryKind::Overlay { src }
            | EntryKind::Bind { src }
            | EntryKind::ReadOnlyBind { src }
            | EntryKind::CopyFile { src, .. } => src,
            _ => anyhow::bail!("unexpected profile entry at {}", path.display()),
        };
        validate_path("src", src)?;
        let meta = match fs::metadata(src) {
            Err(error) if error.kind() == io::ErrorKind::NotFound && pending.contains(src) => {
                continue;
            }
            meta => meta.with_context(|| format!("opening profile source {}", src.display()))?,
        };
        match kind {
            EntryKind::Overlay { .. } => ensure!(
                meta.is_dir(),
                "overlay source must be a directory: {}",
                src.display()
            ),
            EntryKind::CopyFile { .. } => {
                ensure!(
                    meta.is_file(),
                    "file source must be a regular file: {}",
                    src.display()
                );
                let previous = mounts.entries.iter().chain(&layout.entries[..index]);
                check_file_destination(previous, path, &meta)?;
            }
            _ => {}
        }
    }
    Ok(())
}

// --file truncates the destination before reading the open source descriptor.
// Resolve the most recent covering mount, including remapped bind directories.
fn check_file_destination<'a>(
    entries: impl DoubleEndedIterator<Item = &'a Entry>,
    dst: &Path,
    source: &fs::Metadata,
) -> Result<()> {
    for entry in entries.rev() {
        // An earlier copy writes into a mount without replacing the mount.
        if matches!(entry.kind, EntryKind::CopyFile { .. }) {
            continue;
        }
        let Ok(relative) = dst.strip_prefix(&entry.path) else {
            continue;
        };
        if let EntryKind::Bind { src } = &entry.kind {
            let target = if relative.as_os_str().is_empty() {
                src.clone()
            } else {
                src.join(relative)
            };
            if let Ok(meta) = fs::metadata(&target) {
                ensure!(
                    (meta.dev(), meta.ino()) != (source.dev(), source.ino()),
                    "file destination {} would truncate its source through a writable bind",
                    dst.display()
                );
            }
        }
        break;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::UserDirs;

    fn expand_file(file: &Path) -> Result<Layout> {
        let resolved =
            super::super::profile::resolve("test", Some(file), &UserDirs::default())?.unwrap();
        expand(resolved.profile.layout.extra, Vec::new(), &[])
    }

    #[test]
    fn only_pending_sources_may_be_missing() -> Result<()> {
        let root = tempfile::tempdir()?;
        let missing = root.path().join("dev-1");
        let layout = Layout {
            entries: vec![Entry {
                path: "/cache".into(),
                kind: EntryKind::Bind {
                    src: missing.clone(),
                },
            }],
            excluded_roots: Vec::new(),
        };
        let no_mounts = Layout::default();
        let error = validate(&layout, &no_mounts, &[]).unwrap_err();
        assert!(
            format!("{error:#}").contains("opening profile source"),
            "{error:#}"
        );
        validate(&layout, &no_mounts, std::slice::from_ref(&missing))?;
        // Once created, a pending source is checked like any other.
        fs::write(&missing, "")?;
        let overlay = Layout {
            entries: vec![Entry {
                path: "/cache".into(),
                kind: EntryKind::Overlay {
                    src: missing.clone(),
                },
            }],
            excluded_roots: Vec::new(),
        };
        assert!(validate(&overlay, &no_mounts, &[missing]).is_err());
        Ok(())
    }

    #[test]
    fn path_lists_expand_in_place_like_individual_mounts() -> Result<()> {
        let root = tempfile::tempdir()?;
        let file = root.path().join("profile.yaml");
        fs::write(
            &file,
            "match_name: '.*'
layout:
  extra:
    - {type: tmpfs, dst: [/private, /scratch]}
    - {type: overlay, src: [/etc, /usr], dst: [/private/config, /private/apps]}
    - type: bind
      src:
        - /home
        - /tmp
    - {type: ro-bind, src: /etc, dst: [/config]}
    - {type: file, src: [/etc/os-release, /etc/passwd], dst: [/scratch/os, /scratch/users]}
    - {type: ro-bind, src: [/usr], dst: /apps}
",
        )?;
        let grouped = expand_file(&file)?;
        fs::write(
            &file,
            "match_name: '.*'
layout:
  extra:
    - {type: tmpfs, src: /private}
    - {type: tmpfs, dst: /scratch}
    - {type: overlay, src: /etc, dst: /private/config}
    - {type: overlay, src: /usr, dst: /private/apps}
    - {type: bind, src: /home}
    - {type: bind, src: /tmp}
    - {type: ro-bind, src: /etc, dst: /config}
    - {type: file, src: /etc/os-release, dst: /scratch/os}
    - {type: file, src: /etc/passwd, dst: /scratch/users}
    - {type: ro-bind, src: /usr, dst: /apps}
",
        )?;
        assert_eq!(grouped.entries, expand_file(&file)?.entries);
        Ok(())
    }

    #[test]
    fn resolves_destinations_without_reordering_mounts() -> Result<()> {
        let root = tempfile::tempdir()?;
        let file = root.path().join("profile.yaml");
        fs::write(
            &file,
            "match_name: '.*'
layout:
  extra:
    - {type: tmpfs, dst: /private}
    - {type: overlay, src: /home}
    - {type: bind, src: /etc, dst: /private/config}
    - {type: ro-bind, src: /usr}
    - {type: file, src: /etc/os-release}
",
        )?;
        assert_eq!(
            expand_file(&file)?.entries,
            [
                Entry {
                    path: "/private".into(),
                    kind: EntryKind::Tmpfs { mode: None }
                },
                Entry {
                    path: "/home".into(),
                    kind: EntryKind::Overlay {
                        src: "/home".into()
                    }
                },
                Entry {
                    path: "/private/config".into(),
                    kind: EntryKind::Bind { src: "/etc".into() }
                },
                Entry {
                    path: "/usr".into(),
                    kind: EntryKind::ReadOnlyBind { src: "/usr".into() }
                },
                Entry {
                    path: "/etc/os-release".into(),
                    kind: EntryKind::CopyFile {
                        src: "/etc/os-release".into(),
                        mode: None
                    }
                },
            ]
        );
        Ok(())
    }
}
