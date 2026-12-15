//! Order everything Bubblewrap sets up for one launch, from the saved plan and the
//! current host session.
//!
//! The order is security-sensitive: private filesystems first, the store and hidden
//! paths never restored, explicit mounts last. Assembling it reads nothing from the
//! host, so the whole sequence is checked by unit tests without Bubblewrap.

use anyhow::Result;
use std::{
    ffi::OsString,
    path::{self, Path, PathBuf},
};

use super::launch_plan::LaunchPlan;
use crate::utils::{
    bwrap::Bind,
    dns_resolver, gpu,
    mounts::{Entry, EntryKind, Layout},
    ssh_config, xdg_runtime_dir,
};

/// Discovered files up to this size are copied in rather than bound.
const MAX_COPIED_FILE_SIZE: u64 = 1024 * 1024;

/// What the current host session offers to this launch. Probed once, before
/// anything is mounted, so the order of the launch does not depend on the host.
pub(super) struct HostSession {
    /// Runtime sockets, and SSH client drop-ins when the sandbox root is the host's.
    pub layout: Layout,
    /// GPU device nodes, missing from Bubblewrap's private /dev.
    pub gpu: Option<PathBuf>,
    /// The systemd-resolved runtime directory, hidden by the private /run.
    pub dns: Option<PathBuf>,
    /// The host working directory to translate, unless the plan names its own.
    pub cwd: Option<PathBuf>,
}

impl HostSession {
    pub fn probe(
        runtime_dir: Option<PathBuf>,
        plan: &LaunchPlan,
        store_root: &Path,
    ) -> Result<Self> {
        // Runtime sockets, devices and generated system files belong to the current session.
        let mut layout = xdg_runtime_dir::discover(runtime_dir, plan.no_dbus)?;
        // Alternate roots supply their own /etc. Never copy in the host's SSH files.
        if plan.root == Path::new("/") {
            layout = layout.merge(ssh_config::discover(store_root)?);
        }
        let cwd = match plan.ch_dir {
            Some(_) => None,
            None => Some(path::absolute(".")?),
        };
        Ok(Self {
            layout,
            gpu: gpu::discover(),
            dns: dns_resolver::discover(),
            cwd,
        })
    }
}

/// One Bubblewrap operation, in the order it must be applied. Host paths are
/// resolved; the adapter only prepares overlay layers and opens copied files.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Step {
    SetEnv {
        key: String,
        value: OsString,
    },
    ProcAndDev,
    Tmpfs {
        path: PathBuf,
        mode: Option<u32>,
    },
    Bind {
        kind: Bind,
        src: PathBuf,
        dst: PathBuf,
    },
    Dir(PathBuf),
    Symlink {
        target: PathBuf,
        link: PathBuf,
    },
    CopyFile {
        src: PathBuf,
        dst: PathBuf,
        mode: Option<u32>,
    },
    /// A copy-on-write view of a host directory, backed by the sandbox's layers.
    Overlay {
        src: PathBuf,
        dst: PathBuf,
    },
    UnshareNetwork,
    Chdir(PathBuf),
}

/// The sandbox the steps are assembled for, as its program sees it.
pub(super) struct Identity<'a> {
    /// The sandbox directory on the host, exported as `SANDBOX`.
    pub dir: &'a Path,
    pub name: &'a str,
}

pub(super) fn assemble(
    plan: &LaunchPlan,
    session: &HostSession,
    sandbox: &Identity,
) -> Result<Vec<Step>> {
    let mut steps: Vec<Step> = plan
        .env
        .iter()
        .map(|(key, value)| Step::SetEnv {
            key: key.clone(),
            value: value.into(),
        })
        .collect();
    steps.push(Step::SetEnv {
        key: "SANDBOX".into(),
        value: sandbox.dir.into(),
    });
    steps.push(Step::SetEnv {
        key: "SANDBOX_NAME".into(),
        value: sandbox.name.into(),
    });
    // Install private filesystems before mounting paths below them.
    steps.push(Step::ProcAndDev);
    for path in ["/tmp", "/run"] {
        steps.push(Step::Tmpfs {
            path: path.into(),
            mode: None,
        });
    }

    let hidden = |path: &Path| plan.extra.excludes(path);
    if !hidden(Path::new("/sys")) {
        steps.push(read_only("/sys"));
    }
    push_layout(&mut steps, &plan.mounts.entries, &plan.root)?;
    // Session discovery must not restore paths hidden by the profile.
    let session_entries = session.layout.entries.iter().filter(|e| !hidden(&e.path));
    push_layout(&mut steps, session_entries, Path::new("/"))?;
    // Bubblewrap's private /dev lacks GPU nodes. Device binds allow hardware rendering.
    if let Some(path) = session.gpu.as_deref().filter(|path| !hidden(path)) {
        steps.push(bind(Bind::Device, path, path));
    }
    // The private /run hides both the resolv.conf symlink target and the nss-resolve socket.
    if let Some(path) = session.dns.as_deref().filter(|path| !hidden(path)) {
        steps.push(read_only(path));
    }
    // Profile mounts come last so a parent tmpfs can hide default mounts
    // and later entries can selectively restore host paths inside it.
    push_layout(&mut steps, &plan.extra.entries, Path::new("/"))?;

    if plan.no_net {
        steps.push(Step::UnshareNetwork);
    }
    // An explicit ch_dir is a sandbox path, so it needs no translation and may be any mount.
    let working_dir = match &plan.ch_dir {
        Some(dir) => Some(dir.clone()),
        None => session
            .cwd
            .as_deref()
            .and_then(|cwd| sandbox_working_dir(cwd, &plan.root, &plan.extra)),
    };
    steps.extend(working_dir.map(Step::Chdir));
    Ok(steps)
}

/// The command line wins over the saved exec, which wins over the user's shell.
pub(super) fn program(
    argv: Vec<OsString>,
    exec: Option<Vec<String>>,
    shell: OsString,
) -> Vec<OsString> {
    if !argv.is_empty() {
        return argv;
    }
    match exec {
        Some(exec) => exec.into_iter().map(Into::into).collect(),
        None => vec![shell],
    }
}

fn push_layout<'a>(
    steps: &mut Vec<Step>,
    entries: impl IntoIterator<Item = &'a Entry>,
    root: &Path,
) -> Result<()> {
    for entry in entries {
        steps.push(entry_step(entry, root)?);
    }
    Ok(())
}

fn entry_step(Entry { path, kind }: &Entry, root: &Path) -> Result<Step> {
    // Discovered entries use sandbox paths. Explicit sources are already host paths.
    let source = || -> Result<PathBuf> { Ok(root.join(path.strip_prefix("/")?)) };
    Ok(match kind {
        EntryKind::Bind { src } => bind(Bind::ReadWrite, src, path),
        EntryKind::Overlay { src } => Step::Overlay {
            src: src.clone(),
            dst: path.clone(),
        },
        EntryKind::Tmpfs { mode } => Step::Tmpfs {
            path: path.clone(),
            mode: *mode,
        },
        EntryKind::CopyFile { src, mode } => Step::CopyFile {
            src: src.clone(),
            dst: path.clone(),
            mode: *mode,
        },
        EntryKind::Symlink { target } => Step::Symlink {
            target: target.clone(),
            link: path.clone(),
        },
        EntryKind::File { size } if *size <= MAX_COPIED_FILE_SIZE => Step::CopyFile {
            src: source()?,
            dst: path.clone(),
            mode: None,
        },
        EntryKind::ReadOnlyBind { src } => bind(Bind::ReadOnly, src, path),
        EntryKind::File { .. } | EntryKind::Directory { overlayable: false } => {
            bind(Bind::ReadOnly, &source()?, path)
        }
        EntryKind::OptionalReadOnlyBind => bind(Bind::TryReadOnly, &source()?, path),
        EntryKind::ParentDirectory => Step::Dir(path.clone()),
        EntryKind::Directory { overlayable: true } => Step::Overlay {
            src: source()?,
            dst: path.clone(),
        },
    })
}

fn bind(kind: Bind, src: &Path, dst: &Path) -> Step {
    Step::Bind {
        kind,
        src: src.to_owned(),
        dst: dst.to_owned(),
    }
}

fn read_only(path: impl AsRef<Path>) -> Step {
    let path = path.as_ref();
    bind(Bind::ReadOnly, path, path)
}

/// Translate the host working directory to the sandbox's `/`. Paths outside
/// the selected root have no equivalent inside, so start at `/` instead.
fn sandbox_working_dir(cwd: &Path, root: &Path, extra: &Layout) -> Option<PathBuf> {
    let Ok(relative) = cwd.strip_prefix(root) else {
        return Some(PathBuf::from("/"));
    };
    let dst = Path::new("/").join(relative);

    // Exclusions use host paths, while explicit mounts use sandbox destinations.
    // Either can hide the directory. Omit --chdir so Bubblewrap can fall back
    // if the inherited working directory is unavailable.
    if extra.excludes(cwd)
        || extra
            .entries
            .iter()
            .any(|entry| dst.starts_with(&entry.path))
    {
        return None;
    }
    Some(dst)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn working_dir_respects_the_root_and_profile_mounts() {
        let extra = Layout {
            excluded_roots: vec!["/rootfs/private".into()],
            entries: vec![Entry {
                path: "/work".into(),
                kind: EntryKind::Tmpfs { mode: None },
            }],
        };
        let root = Path::new("/rootfs");
        for (cwd, expected) in [
            ("/rootfs/src", Some("/src")),
            ("/outside", Some("/")),
            ("/rootfs/private/src", None),
            ("/rootfs/work/src", None),
        ] {
            assert_eq!(
                sandbox_working_dir(Path::new(cwd), root, &extra).as_deref(),
                expected.map(Path::new),
                "{cwd}"
            );
        }
    }
}
