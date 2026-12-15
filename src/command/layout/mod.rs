//! Inspect and change the explicit mounts saved in a sandbox's config.
//!
//! Changes only rewrite `config.yaml`, so they apply from the next launch. The
//! automatic mounts discovered at creation stay as saved.

mod mount_table;

use anyhow::{Context, Result, bail, ensure};
use std::{
    fs,
    path::{Path, PathBuf},
};

use super::launch::{self, LaunchPlan, Mappings, Mount, Sources};
use crate::{
    cli::{LayoutCommand, MountType},
    store::Store,
    utils::mounts::{Entry, EntryKind, Layout},
};

pub(super) fn run(store: &Store, command: LayoutCommand) -> Result<()> {
    match command {
        LayoutCommand::List { name } => list(store, &name),
        LayoutCommand::Add {
            name,
            r#type,
            path,
            dst,
        } => add(store, &name, mount(r#type, path, dst)?),
        LayoutCommand::Remove { name, dst } => remove(store, &name, &dst),
    }
}

fn list(store: &Store, name: &str) -> Result<()> {
    let plan = launch::load_config_file(&store.inspect_config(name)?)?;
    let entries = &plan.extra.entries;
    let numbered = (1..).zip(by_destination(&plan.extra).map(|index| &entries[index]));
    print!("{}", mount_table::render(numbered)?);
    Ok(())
}

/// Indexes of the explicit mounts in the order `layout list` shows and numbers them:
/// by destination, so a parent comes before its children, and in mount order for
/// equal destinations. The saved mount order, which decides what hides what, is
/// unchanged.
fn by_destination(layout: &Layout) -> impl Iterator<Item = usize> {
    let mut order: Vec<usize> = (0..layout.entries.len()).collect();
    // Path ordering compares components, so /a/b sorts before /a-b. The sort is stable.
    order.sort_by(|&a, &b| layout.entries[a].path.cmp(&layout.entries[b].path));
    order.into_iter()
}

fn add(store: &Store, name: &str, mount: Mount) -> Result<()> {
    let sandbox = store.open_for_layout(name)?;
    let mut plan = launch::load_config(&sandbox)?;
    let first_added = plan.extra.entries.len();
    launch::append_mount(&mut plan.extra, mount, &[])?;
    launch::validate_mounts(&plan.extra, &plan.mounts)?;
    for entry in &plan.extra.entries[first_added..] {
        keep_store_hidden(entry, &store.root)?;
    }
    check_automatic_overlays(&plan)?;
    launch::replace_config(&sandbox, &plan).context("saving sandbox config")
}

fn remove(store: &Store, name: &str, dst: &Path) -> Result<()> {
    let sandbox = store.open_for_layout(name)?;
    let mut plan = launch::load_config(&sandbox)?;
    // Later mounts cover earlier ones at the same destination.
    let Some(index) = plan
        .extra
        .entries
        .iter()
        .rposition(|entry| entry.path == dst)
    else {
        bail!(
            "sandbox {name} has no explicit mount at {} (see 'sbl layout list {name}')",
            dst.display()
        );
    };
    plan.extra.entries.remove(index);
    // Leave the remaining sources to the next launch, which rechecks them all: the
    // mount being removed may be the one whose source no longer exists.
    launch::replace_config(&sandbox, &plan).context("saving sandbox config")
}

/// Build the profile mount the command line describes, so it expands like `layout.extra`.
fn mount(mount_type: MountType, path: PathBuf, dst: Option<PathBuf>) -> Result<Mount> {
    let mappings = |dst: Option<PathBuf>| Mappings {
        src: vec![path.clone()],
        dst: dst.map(|dst| vec![dst]),
    };
    Ok(match mount_type {
        MountType::Tmpfs => {
            ensure!(dst.is_none(), "a tmpfs takes only its destination");
            Mount::Tmpfs { dst: vec![path] }
        }
        MountType::Overlay => Mount::Overlay(Sources::Paths(mappings(dst))),
        MountType::Bind => Mount::Bind(Sources::Paths(mappings(dst))),
        MountType::RoBind => Mount::RoBind(Sources::Paths(mappings(dst))),
        MountType::File => Mount::File(mappings(dst)),
    })
}

/// Discovery keeps the store out of the sandbox, but explicit mounts come last and
/// would expose it again. A sandbox that sees its own config could add host hooks.
fn keep_store_hidden(Entry { kind, .. }: &Entry, store_root: &Path) -> Result<()> {
    let src = match kind {
        EntryKind::Overlay { src }
        | EntryKind::Bind { src }
        | EntryKind::ReadOnlyBind { src }
        | EntryKind::CopyFile { src, .. } => src,
        _ => return Ok(()),
    };
    let resolved = fs::canonicalize(src)
        .with_context(|| format!("resolving profile source {}", src.display()))?;
    ensure!(
        !resolved.starts_with(store_root) && !store_root.starts_with(&resolved),
        "source {} would expose the sandbox store {}",
        src.display(),
        store_root.display()
    );
    Ok(())
}

/// Discovery leaves the host path of an explicit mount covering an overlay source to
/// that mount, so the source's layers are never mounted twice. The saved automatic
/// mounts were discovered without the new mount, so refuse one that needed this.
fn check_automatic_overlays(plan: &LaunchPlan) -> Result<()> {
    let left = plan.extra.left_to_explicit_mounts(&plan.root)?;
    for Entry { path, kind } in &plan.mounts.entries {
        if *kind != (EntryKind::Directory { overlayable: true }) {
            continue;
        }
        let host = plan.root.join(path.strip_prefix("/")?);
        if let Some(covered) = left
            .iter()
            .find(|covered| covered.starts_with(&host) || host.starts_with(covered))
        {
            bail!(
                "the automatic overlay of {} would share overlay layers with the explicit \
                 mount over {}; put this mount in a profile for a new sandbox instead",
                host.display(),
                covered.display()
            );
        }
    }
    Ok(())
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
    fn mounts_are_numbered_by_destination_with_parents_first_and_ties_in_mount_order() {
        let tmpfs = || EntryKind::Tmpfs { mode: None };
        let layout = Layout {
            entries: vec![
                entry("/home/ada/.claude/skills", tmpfs()),
                entry("/home/ada-x", tmpfs()),
                entry("/home/ada", tmpfs()),
                entry("/data", EntryKind::Bind { src: "/srv".into() }),
                entry("/home/ada/.claude", tmpfs()),
                entry("/data", tmpfs()),
            ],
            excluded_roots: Vec::new(),
        };
        assert_eq!(
            by_destination(&layout).collect::<Vec<_>>(),
            [3, 5, 2, 4, 0, 1]
        );
    }

    #[test]
    fn added_mounts_expand_like_profile_entries() -> Result<()> {
        let mut layout = Layout::default();
        for (mount_type, path, dst) in [
            (MountType::Tmpfs, "/scratch", None),
            (MountType::Overlay, "/src/app", Some("/work/app")),
            (MountType::Bind, "/data", None),
            (MountType::RoBind, "/etc", Some("/config")),
            (MountType::File, "/etc/hosts", Some("/scratch/hosts")),
        ] {
            let mount = mount(mount_type, path.into(), dst.map(PathBuf::from))?;
            launch::append_mount(&mut layout, mount, &[])?;
        }
        assert_eq!(
            layout.entries,
            [
                entry("/scratch", EntryKind::Tmpfs { mode: None }),
                entry(
                    "/work/app",
                    EntryKind::Overlay {
                        src: "/src/app".into()
                    }
                ),
                entry(
                    "/data",
                    EntryKind::Bind {
                        src: "/data".into()
                    }
                ),
                entry("/config", EntryKind::ReadOnlyBind { src: "/etc".into() }),
                entry(
                    "/scratch/hosts",
                    EntryKind::CopyFile {
                        src: "/etc/hosts".into(),
                        mode: None
                    }
                ),
            ]
        );
        assert!(layout.excluded_roots.is_empty());
        assert!(mount(MountType::Tmpfs, "/a".into(), Some("/b".into())).is_err());
        Ok(())
    }

    #[test]
    fn sources_inside_or_around_the_store_are_refused() -> Result<()> {
        let root = tempfile::tempdir()?;
        let store = root.path().join("store");
        let other = root.path().join("other");
        fs::create_dir_all(store.join("demo"))?;
        fs::create_dir(&other)?;
        let bind = |src: &Path| entry("/dst", EntryKind::Bind { src: src.into() });
        for exposed in [root.path(), &store, &store.join("demo")] {
            assert!(
                keep_store_hidden(&bind(exposed), &store).is_err(),
                "{exposed:?}"
            );
        }
        let link = root.path().join("link");
        std::os::unix::fs::symlink(&store, &link)?;
        assert!(keep_store_hidden(&bind(&link), &store).is_err());
        keep_store_hidden(&bind(&other), &store)?;
        keep_store_hidden(&entry("/", EntryKind::Tmpfs { mode: None }), &store)?;
        Ok(())
    }

    #[test]
    fn mounts_that_discovery_would_have_split_an_automatic_overlay_for_are_refused() {
        let plan = |extra: Vec<Entry>| LaunchPlan {
            root: "/".into(),
            mounts: Layout {
                entries: vec![
                    entry("/home", EntryKind::Directory { overlayable: true }),
                    entry("/srv", EntryKind::ParentDirectory),
                    entry("/srv/data", EntryKind::Directory { overlayable: false }),
                ],
                excluded_roots: Vec::new(),
            },
            extra: Layout {
                entries: extra,
                excluded_roots: Vec::new(),
            },
            no_net: false,
            no_dbus: false,
            env: Default::default(),
            ch_dir: None,
            exec: None,
            hooks: Default::default(),
        };
        let overlay = |src: &str, dst: &str| entry(dst, EntryKind::Overlay { src: src.into() });
        for refused in [
            vec![overlay("/home/ada/app", "/home/ada/app")],
            vec![
                overlay("/home/ada/app", "/work/app"),
                entry("/home", EntryKind::Tmpfs { mode: None }),
            ],
        ] {
            assert!(check_automatic_overlays(&plan(refused)).is_err());
        }
        for accepted in [
            vec![overlay("/projects/app", "/home/ada/app")],
            vec![overlay("/srv/data", "/srv/data")],
            vec![entry(
                "/home/ada",
                EntryKind::Bind {
                    src: "/data".into(),
                },
            )],
        ] {
            assert!(check_automatic_overlays(&plan(accepted)).is_ok());
        }
    }
}
