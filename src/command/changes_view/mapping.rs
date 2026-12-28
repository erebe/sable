//! Where the saved overlays show host paths inside the sandbox.
//!
//! Changes are saved under host paths, since each overlay's layers mirror its host
//! source. The saved layout says at which sandbox destination each source appears.

use crate::{
    command::launch::{self, LaunchPlan, Step, entry_step},
    utils::mounts::Entry,
};
use anyhow::Result;
use std::path::{Path, PathBuf};

/// One overlay mount: a host source and its sandbox destination.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Overlay {
    pub src: PathBuf,
    pub dst: PathBuf,
}

impl Overlay {
    /// Where a host path below the source appears in the sandbox.
    pub(super) fn sandbox_path(&self, host: &Path) -> Option<PathBuf> {
        Some(join(&self.dst, host.strip_prefix(&self.src).ok()?))
    }

    /// Which host path a sandbox path below the destination shows.
    fn host_path(&self, sandbox: &Path) -> Option<PathBuf> {
        Some(join(&self.src, sandbox.strip_prefix(&self.dst).ok()?))
    }
}

// `Path::join` with an empty path would add a trailing slash.
fn join(base: &Path, relative: &Path) -> PathBuf {
    if relative.as_os_str().is_empty() {
        base.to_owned()
    } else {
        base.join(relative)
    }
}

/// The overlays of a sandbox, in the order the launch applies them.
#[derive(Debug, Default)]
pub(super) struct Mapping {
    overlays: Vec<Overlay>,
}

impl Mapping {
    /// Read the saved layout of a sandbox that may be running.
    pub(super) fn load(config: &Path) -> Result<Self> {
        Self::from_plan(&launch::load_config_file(config)?)
    }

    fn from_plan(plan: &LaunchPlan) -> Result<Self> {
        Self::from_entries(&plan.root, &plan.mounts.entries, &plan.extra.entries)
    }

    /// Automatic entries resolve their sources under the configured root; explicit
    /// sources are host paths. Explicit mounts apply after automatic ones.
    fn from_entries(root: &Path, automatic: &[Entry], extra: &[Entry]) -> Result<Self> {
        let resolved = automatic
            .iter()
            .map(|entry| entry_step(entry, root))
            .chain(extra.iter().map(|entry| entry_step(entry, Path::new("/"))));
        let mut overlays = Vec::new();
        for step in resolved {
            if let Step::Overlay { src, dst } = step? {
                overlays.push(Overlay { src, dst });
            }
        }
        Ok(Self { overlays })
    }

    /// Overlays from `(src, dst)` pairs in launch order.
    #[cfg(test)]
    pub(super) fn from_pairs(pairs: &[(&str, &str)]) -> Self {
        let overlays = pairs
            .iter()
            .map(|(src, dst)| Overlay {
                src: src.into(),
                dst: dst.into(),
            })
            .collect();
        Self { overlays }
    }

    pub(super) fn overlays(&self) -> &[Overlay] {
        &self.overlays
    }

    /// The overlay that shows a host path. Overlays of nested sources share their
    /// layers, so a change can appear at several destinations: prefer the most
    /// specific source, then the last one applied.
    pub(super) fn overlay_of(&self, host: &Path) -> Option<&Overlay> {
        self.overlays
            .iter()
            .filter(|overlay| host.starts_with(&overlay.src))
            .max_by_key(|overlay| overlay.src.components().count())
    }

    /// The host path that a sandbox path shows. A deeper destination mounted over
    /// another hides it, and so does a later one at the same destination. Absent
    /// when no overlay covers the path, for example above every destination.
    pub(super) fn host_of(&self, sandbox: &Path) -> Option<PathBuf> {
        self.overlays
            .iter()
            .filter(|overlay| sandbox.starts_with(&overlay.dst))
            .max_by_key(|overlay| overlay.dst.components().count())
            .and_then(|overlay| overlay.host_path(sandbox))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::utils::mounts::EntryKind;

    fn entry(path: &str, kind: EntryKind) -> Entry {
        Entry {
            path: path.into(),
            kind,
        }
    }

    fn overlay(dst: &str, src: &str) -> Entry {
        entry(dst, EntryKind::Overlay { src: src.into() })
    }

    fn sandbox_of(mapping: &Mapping, host: &str) -> Option<PathBuf> {
        let host = Path::new(host);
        mapping.overlay_of(host)?.sandbox_path(host)
    }

    #[test]
    fn explicit_overlays_map_their_source_to_the_destination() -> Result<()> {
        let extra = [
            overlay("/home/ada/work/app", "/home/ada/progs/app"),
            entry("/tmp", EntryKind::Tmpfs { mode: None }),
        ];
        let mapping = Mapping::from_entries(Path::new("/"), &[], &extra)?;
        assert_eq!(mapping.overlays().len(), 1);
        assert_eq!(
            sandbox_of(&mapping, "/home/ada/progs/app/src/main.rs"),
            Some("/home/ada/work/app/src/main.rs".into())
        );
        assert_eq!(
            sandbox_of(&mapping, "/home/ada/progs/app"),
            Some("/home/ada/work/app".into())
        );
        assert_eq!(sandbox_of(&mapping, "/home/ada/progs/app-old/x"), None);
        Ok(())
    }

    #[test]
    fn automatic_overlays_take_their_source_from_the_root() -> Result<()> {
        let automatic = [entry("/etc", EntryKind::Directory { overlayable: true })];
        let mapping = Mapping::from_entries(Path::new("/srv/root"), &automatic, &[])?;
        assert_eq!(
            sandbox_of(&mapping, "/srv/root/etc/hosts"),
            Some("/etc/hosts".into())
        );
        assert_eq!(sandbox_of(&mapping, "/etc/hosts"), None);
        Ok(())
    }

    #[test]
    fn the_most_specific_source_wins_and_uncovered_paths_have_no_destination() -> Result<()> {
        let automatic = [entry("/home", EntryKind::Directory { overlayable: true })];
        let extra = [overlay("/home/ada/work/app", "/home/ada/progs/app")];
        let mapping = Mapping::from_entries(Path::new("/"), &automatic, &extra)?;
        assert_eq!(
            sandbox_of(&mapping, "/home/ada/progs/app/x"),
            Some("/home/ada/work/app/x".into())
        );
        assert_eq!(
            sandbox_of(&mapping, "/home/ada/notes"),
            Some("/home/ada/notes".into())
        );
        assert_eq!(sandbox_of(&mapping, "/var/log/x"), None);
        Ok(())
    }

    #[test]
    fn sandbox_paths_map_back_through_the_overlay_that_shows_them() -> Result<()> {
        let automatic = [entry("/home", EntryKind::Directory { overlayable: true })];
        let extra = [
            overlay("/home/ada/work/app", "/home/ada/progs/app"),
            overlay("/data", "/mnt/old"),
            overlay("/data", "/mnt/new"),
        ];
        let mapping = Mapping::from_entries(Path::new("/"), &automatic, &extra)?;
        assert_eq!(
            mapping.host_of(Path::new("/home/ada/work/app/x")),
            Some("/home/ada/progs/app/x".into())
        );
        assert_eq!(
            mapping.host_of(Path::new("/home/ada/work")),
            Some("/home/ada/work".into())
        );
        assert_eq!(
            mapping.host_of(Path::new("/data/file")),
            Some("/mnt/new/file".into())
        );
        assert_eq!(mapping.host_of(Path::new("/")), None);
        Ok(())
    }
}
