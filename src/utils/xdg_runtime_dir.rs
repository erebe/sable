//! Discover the user session paths to share inside the sandbox.

use super::mounts::{Entry, EntryKind, Layout};
use anyhow::{Context, Result};
use std::path::PathBuf;

/// Give applications private runtime storage and access to selected host services:
/// Wayland and audio, plus every other entry when `dbus` shares the session bus.
pub(crate) fn discover(dir: Option<PathBuf>, dbus: bool) -> Result<Layout> {
    let mut layout = Layout::default();
    // Commands started outside a login session can run without a runtime directory.
    let Some(dir) = dir.filter(|path| path.is_dir()) else {
        return Ok(layout);
    };

    // Applications such as RustRover bind new Unix sockets directly under
    // XDG_RUNTIME_DIR. Keep those sockets private and writable for this run.
    let children = dir
        .read_dir()
        .with_context(|| format!("listing {}", dir.display()))?;
    layout.entries.push(Entry {
        path: dir,
        kind: EntryKind::Tmpfs { mode: Some(0o700) },
    });
    for child in children {
        let child = child?;
        let name = child.file_name();
        let name = name.as_encoded_bytes();
        let desktop = name.starts_with(b"wayland-") || matches!(name, b"pipewire-0" | b"pulse");
        // dconf creates its own user file. JetBrains also needs its own AHP
        // directory and station socket, whose PID can collide with a host PID,
        // and its daemon deletes and rebinds its socket on startup.
        if name == b"dconf"
            || name.starts_with(b"air-ahp-")
            || name.starts_with(b"jb.station.ij.")
            || name.starts_with(b"jetbrainsd-")
            || (!dbus && !desktop)
        {
            continue;
        }
        let path = child.path();
        // Preserve links without binding their host targets into the sandbox.
        let kind = if child.file_type()?.is_symlink() {
            EntryKind::Symlink {
                target: path.read_link()?,
            }
        } else {
            // Session sockets can disappear between discovery and bwrap startup.
            EntryKind::OptionalReadOnlyBind
        };
        layout.entries.push(Entry { path, kind });
    }
    Ok(layout)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn missing_runtime_adds_no_entries() -> Result<()> {
        let root = tempfile::tempdir()?;
        for dir in [None, Some(root.path().join("missing"))] {
            assert!(discover(dir, true)?.entries.is_empty());
        }
        Ok(())
    }

    #[test]
    fn shared_bus_keeps_application_sockets_and_dconf_private() -> Result<()> {
        let root = tempfile::tempdir()?;
        let dir = root.path().to_owned();
        fs::create_dir(dir.join("dconf"))?;
        fs::create_dir(dir.join("air-ahp-test"))?;
        fs::write(dir.join("jb.station.ij.68.sock"), "")?;
        fs::write(dir.join("jetbrainsd-9d69a1d1e900149b15f1268bf6eca1d7"), "")?;
        fs::write(dir.join("bus"), "")?;
        let layout = discover(Some(dir.clone()), true)?;
        assert_eq!(
            layout.entries,
            [
                Entry {
                    path: dir.clone(),
                    kind: EntryKind::Tmpfs { mode: Some(0o700) }
                },
                Entry {
                    path: dir.join("bus"),
                    kind: EntryKind::OptionalReadOnlyBind
                }
            ]
        );
        Ok(())
    }

    #[test]
    fn default_shares_only_wayland_and_audio_below_a_private_parent() -> Result<()> {
        let root = tempfile::tempdir()?;
        let dir = root.path().to_owned();
        for name in ["bus", "systemd", "hypr", "wayland-0", "pipewire-0", "other"] {
            fs::write(dir.join(name), "")?;
        }
        fs::create_dir(dir.join("pulse"))?;

        let layout = discover(Some(dir.clone()), false)?;
        assert_eq!(layout.entries[0].path, dir);
        assert_eq!(
            layout.entries[0].kind,
            EntryKind::Tmpfs { mode: Some(0o700) }
        );
        let mut paths = Vec::new();
        for entry in &layout.entries[1..] {
            assert_eq!(entry.kind, EntryKind::OptionalReadOnlyBind);
            paths.push(entry.path.clone());
        }
        paths.sort();
        assert_eq!(
            paths,
            ["pipewire-0", "pulse", "wayland-0"].map(|name| dir.join(name))
        );
        Ok(())
    }
}
