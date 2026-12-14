//! Apply the launch plan and session mounts, holding the sandbox lock until the command exits.

use anyhow::Result;
use std::{
    os::unix::process::ExitStatusExt,
    path::{self, Path, PathBuf},
};

use super::launch_plan::LaunchPlan;
use crate::{
    cli::Launch,
    command::hooks::{self, Event, Target},
    store::{Sandbox, Store},
    utils::{
        bwrap::{Bind, Bwrap},
        dns_resolver, gpu,
        mounts::{Entry, EntryKind, Layout},
        ssh_config, xdg_runtime_dir,
    },
};

pub fn run(store: Store, mut args: Launch) -> Result<()> {
    let (
        sandbox,
        LaunchPlan {
            root,
            mounts,
            extra,
            no_net,
            no_dbus,
            env,
            ch_dir,
            exec,
            hooks,
        },
    ) = LaunchPlan::prepare_sandbox(&store, &args)?;
    // The command line wins over the profile's exec, which wins over the user's shell.
    if args.argv.is_empty() {
        args.argv = match exec {
            Some(exec) => exec.into_iter().map(Into::into).collect(),
            None => vec![args.shell],
        };
    }
    // Runtime sockets, devices and generated system files belong to the current session.
    let mut session = xdg_runtime_dir::discover(args.runtime_dir, no_dbus)?;
    // Alternate roots supply their own /etc. Never copy in the host's SSH files.
    if root == Path::new("/") {
        session = session.merge(ssh_config::discover(&store.root)?);
    }
    // Session discovery must not restore paths hidden by the profile.
    session.entries.retain(|entry| !extra.excludes(&entry.path));
    let mut builder = LaunchBuilder::new(sandbox, &args.name, env);
    let sys = Path::new("/sys");
    if !extra.excludes(sys) {
        builder.bwrap.bind(Bind::ReadOnly, sys);
    }
    builder.apply_layout(&mounts, &root)?;
    builder.apply_layout(&session, Path::new("/"))?;

    // Bubblewrap's private /dev lacks GPU nodes. Device binds allow hardware rendering.
    if let Some(path) = gpu::discover().filter(|path| !extra.excludes(path)) {
        builder.bwrap.bind(Bind::Device, &path);
    }

    // The private /run hides both the resolv.conf symlink target and the nss-resolve socket.
    if let Some(path) = dns_resolver::discover().filter(|path| !extra.excludes(path)) {
        builder.bwrap.bind(Bind::ReadOnly, &path);
    }
    // Profile mounts come last so a parent tmpfs can hide default mounts
    // and later entries can selectively restore host paths inside it.
    builder.apply_layout(&extra, Path::new("/"))?;
    if no_net {
        builder.bwrap.unshare_network();
    }
    // An explicit ch_dir is a sandbox path, so it needs no translation and may be any mount.
    let working_dir = match ch_dir {
        Some(dir) => Some(dir),
        None => sandbox_working_dir(&path::absolute(".")?, &root, &extra),
    };
    if let Some(dir) = working_dir {
        builder.bwrap.chdir(&dir);
    }
    let target = Target {
        store: store.root,
        name: args.name,
    };
    let (status, post_launch) = {
        let (commands, target) = (hooks.post_launch, target.clone());
        // The hook runs alongside the program, which it must not delay.
        builder.bwrap.run(args.argv, move |pid| {
            hooks::spawn(commands, target, Event::Launched { pid })
        })?
    };
    // Let a hook call sbl on this sandbox, for example to merge its changes.
    drop(builder.sandbox);
    if let Some(thread) = post_launch.flatten() {
        // The thread only reports failures, and a panic has printed its own message.
        let _ = thread.join();
    }
    let exit_code = status
        .code()
        .unwrap_or_else(|| 128 + status.signal().unwrap_or(1));
    hooks::run(&hooks.post_stop, &target, Event::Stopped { exit_code });
    if exit_code != 0 {
        std::process::exit(exit_code);
    }
    Ok(())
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

struct LaunchBuilder {
    bwrap: Bwrap,
    sandbox: Sandbox,
}

impl LaunchBuilder {
    fn new(sandbox: Sandbox, name: &str, env: impl IntoIterator<Item = (String, String)>) -> Self {
        let mut bwrap = Bwrap::new();
        for (key, value) in env {
            bwrap.set_env(&key, value);
        }
        bwrap.set_env("SANDBOX", &sandbox.path);
        bwrap.set_env("SANDBOX_NAME", name);
        // Install private filesystems before mounting paths below them.
        bwrap.proc_and_dev();
        bwrap.tmpfs(Path::new("/tmp"), None);
        bwrap.tmpfs(Path::new("/run"), None);
        Self { bwrap, sandbox }
    }

    fn apply_layout(&mut self, layout: &Layout, root: &Path) -> Result<()> {
        for Entry { path, kind } in &layout.entries {
            // Discovered entries use sandbox paths. Explicit sources are already host paths.
            let source = || -> Result<PathBuf> { Ok(root.join(path.strip_prefix("/")?)) };
            match kind {
                EntryKind::Bind { src } => self.bwrap.bind_to(Bind::ReadWrite, src, path),
                EntryKind::Overlay { src } => self.overlay(src, path)?,
                EntryKind::Tmpfs { mode } => self.bwrap.tmpfs(path, *mode),
                EntryKind::CopyFile { src, mode } => self.bwrap.copy_file(src, path, *mode)?,
                EntryKind::Symlink { target } => self.bwrap.symlink(target, path),
                EntryKind::File { size } if *size <= 1024 * 1024 => {
                    self.bwrap.copy_file(&source()?, path, None)?
                }
                EntryKind::ReadOnlyBind { src } => self.bwrap.bind_to(Bind::ReadOnly, src, path),
                EntryKind::File { .. } | EntryKind::Directory { overlayable: false } => {
                    self.bwrap.bind_to(Bind::ReadOnly, &source()?, path)
                }
                EntryKind::OptionalReadOnlyBind => {
                    self.bwrap.bind_to(Bind::TryReadOnly, &source()?, path)
                }
                EntryKind::ParentDirectory => self.bwrap.dir(path),
                EntryKind::Directory { overlayable: true } => self.overlay(&source()?, path)?,
            }
        }
        Ok(())
    }

    fn overlay(&mut self, src: &Path, dst: &Path) -> Result<()> {
        // diff and merge resolve the upper tree against host paths.
        let (upper, work) = self.sandbox.prepare_layers(src)?;
        self.bwrap.overlay(src, &upper, &work, dst);
        Ok(())
    }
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
