//! Load a saved launch plan or discover and save the mounts for a new sandbox.

use anyhow::{Context, Result};
use std::{
    collections::BTreeMap,
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
};

use super::{
    config, extra, inherited_env,
    profile::{self, AutoMode, AutoMount, Profile, ProfileLayout},
    validate_containers, validate_path,
};
use crate::{
    cli::Launch,
    command::{argv::Argv, hooks::Hooks, systemd_service},
    store::{Mode, Sandbox, Store},
    utils::mounts::{Entry, EntryKind, Layout, Mounts},
};

/// Settings saved in `config.yaml` and reused when the sandbox reopens.
pub(in crate::command) struct LaunchPlan {
    /// Host directory that appears as `/` inside the sandbox.
    pub root: PathBuf,
    /// Mounts discovered under `root` with the profile's automatic mount policy applied.
    pub mounts: Layout,
    /// Paths excluded from discovery and explicit mounts applied last in profile order.
    pub extra: Layout,
    /// Whether to run the sandbox in a private network namespace.
    pub no_net: bool,
    /// Whether to share the host's D-Bus session socket and the other entries of
    /// `XDG_RUNTIME_DIR`, instead of only Wayland and audio.
    pub dbus: bool,
    /// Whether to describe the mounts in a read-only file inside the sandbox.
    pub expose_layout: bool,
    /// Whether to run a private Podman service and share its API socket.
    pub containers: bool,
    /// Environment variables from the profile that override inherited values on each launch.
    pub env: BTreeMap<String, String>,
    /// Host variables the sandbox inherits besides the defaults.
    pub inherit_env: Vec<String>,
    /// Sandbox directory to start in, overriding the translated host working directory.
    pub ch_dir: Option<PathBuf>,
    /// Program and arguments to run when the command line names none: the program given
    /// when the sandbox was created, or else the profile's `exec`.
    pub exec: Option<Argv>,
    /// Host commands to run after the sandbox launches, stops or is removed.
    pub hooks: Hooks,
}

impl LaunchPlan {
    pub(super) fn prepare_sandbox(store: &Store, args: &Launch) -> Result<(Sandbox, Self)> {
        if store.contains(&args.name)? {
            let prepared = Self::load_existing_sandbox(store, args)?;
            systemd_service::check_available(store, &args.name)?;
            Ok(prepared)
        } else {
            Self::create_new_sandbox(store, args)
        }
    }

    pub(super) fn load_existing_sandbox(store: &Store, args: &Launch) -> Result<(Sandbox, Self)> {
        let sandbox = store.open(&args.name, Mode::Modify)?;
        let plan = config::load(&sandbox)?;
        if args.profile.is_some() {
            eprintln!(
                "Using the saved config for {}, ignoring --profile",
                args.name
            );
        }
        extra::validate(&plan.extra, &plan.mounts, &[]).context("validating saved profile")?;
        if let Some(dir) = &plan.ch_dir {
            validate_path("ch_dir", dir).context("validating saved profile")?;
        }
        validate_containers(plan.containers, plan.no_net).context("validating saved profile")?;
        for name in &plan.inherit_env {
            inherited_env::check_name(name).context("validating saved profile")?;
        }
        Ok((sandbox, plan))
    }

    fn create_new_sandbox(store: &Store, args: &Launch) -> Result<(Sandbox, Self)> {
        // Invalid profiles and cancelled selections must leave no new sandbox behind.
        let xdg_roots = &args.dirs.xdg_roots;
        let mut plan = match profile::resolve(&args.name, args.profile.as_deref(), &args.dirs)? {
            Some(resolved) => Self::discover(
                resolved.profile,
                &resolved.created_dirs,
                store.root(),
                xdg_roots,
            )
            .with_context(|| format!("resolving profile {}", resolved.file.display()))?,
            None => Self::discover(Profile::default(), &[], store.root(), xdg_roots)?,
        };
        plan.exec = creation_exec(&args.argv, plan.exec.take())?;
        // A missing user manager must not leave a new sandbox behind.
        systemd_service::check_available(store, &args.name)?;
        let sandbox = store.open(&args.name, Mode::Create)?;
        config::save(&sandbox, &plan).context("saving sandbox config")?;
        Ok((sandbox, plan))
    }

    /// Turn the profile into the plan to save, creating the per-sandbox folders
    /// in `created_dirs` once the picker has run, before the layout is discovered.
    fn discover(
        profile: Profile,
        created_dirs: &[PathBuf],
        store_root: &Path,
        xdg_roots: &[PathBuf],
    ) -> Result<Self> {
        let ProfileLayout { auto, hide, extra } = profile.layout;
        let mut extra = extra::expand(
            extra,
            hide.map(|hide| hide.src).unwrap_or_default(),
            xdg_roots,
        )?;
        for dir in created_dirs {
            fs::create_dir_all(dir)
                .with_context(|| format!("creating sandbox folder {}", dir.display()))?;
        }
        // Keep the store out of both automatic and session mounts.
        if !extra.excludes(store_root) {
            extra.excluded_roots.push(store_root.to_owned());
        }
        let mut mounts = Mounts::discover(&auto.root, &extra)?;
        apply_auto_mounts(&auto, &mut mounts)?;
        extra::validate(&extra, &mounts, &[])?;
        Ok(Self {
            root: auto.root,
            mounts,
            extra,
            no_net: profile.no_net,
            dbus: profile.dbus.enabled,
            expose_layout: profile.expose_layout,
            containers: profile.containers,
            env: profile.env.0,
            inherit_env: profile.inherit_env.0,
            ch_dir: profile.ch_dir,
            exec: profile.exec.map(|exec| exec.0),
            hooks: profile.hooks.into(),
        })
    }
}

/// Remember the program given at creation so a bare reopen runs it again.
/// The saved config stores UTF-8 strings, so other arguments keep the profile's exec.
fn creation_exec(argv: &[OsString], profile_exec: Option<Argv>) -> Result<Option<Argv>> {
    if argv.is_empty() {
        return Ok(profile_exec);
    }
    match argv
        .iter()
        .map(|arg| arg.to_str().map(str::to_owned))
        .collect::<Option<Vec<_>>>()
    {
        Some(argv) => Argv::new("exec", argv).map(Some),
        None => {
            eprintln!("Not saving a program with non-UTF-8 arguments for later launches");
            Ok(profile_exec)
        }
    }
}

/// Resolve the policy once so the saved plan contains the actual mounts.
fn apply_auto_mounts(auto: &AutoMount, mounts: &mut Layout) -> Result<()> {
    let bind: fn(PathBuf) -> EntryKind = match auto.r#type {
        AutoMode::Overlay => return Ok(()),
        AutoMode::RoBind => |src| EntryKind::ReadOnlyBind { src },
        AutoMode::Bind => |src| EntryKind::Bind { src },
    };
    for Entry { path, kind } in &mut mounts.entries {
        if matches!(kind, EntryKind::Directory { overlayable: true }) {
            *kind = bind(auto.root.join(path.strip_prefix("/")?));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn creation_saves_the_command_line_program_over_the_profile_exec() -> Result<()> {
        use std::os::unix::ffi::OsStringExt;

        let profile = Some(Argv::new("exec", vec!["herdr".into(), "server".into()])?);
        let given = ["bash".into(), "-l".into()];
        assert_eq!(
            creation_exec(&given, profile.clone())?,
            Some(Argv::new("exec", vec!["bash".into(), "-l".into()])?)
        );
        assert_eq!(creation_exec(&[], profile.clone())?, profile);
        assert_eq!(creation_exec(&[], None)?, None);
        assert!(creation_exec(&[OsString::new()], profile.clone()).is_err());
        let invalid = [OsString::from_vec(vec![0xff])];
        assert_eq!(creation_exec(&invalid, profile.clone())?, profile);
        Ok(())
    }

    #[test]
    fn automatic_mount_modes_only_change_overlayable_directories() -> Result<()> {
        for (mode, expected) in [
            (
                AutoMode::Overlay,
                EntryKind::Directory { overlayable: true },
            ),
            (
                AutoMode::Bind,
                EntryKind::Bind {
                    src: "/rootfs/local".into(),
                },
            ),
            (
                AutoMode::RoBind,
                EntryKind::ReadOnlyBind {
                    src: "/rootfs/local".into(),
                },
            ),
        ] {
            let auto = AutoMount {
                r#type: mode,
                root: "/rootfs".into(),
            };
            let mut mounts = Layout::default();
            for (path, overlayable) in [("/local", true), ("/remote", false)] {
                mounts.entries.push(Entry {
                    path: path.into(),
                    kind: EntryKind::Directory { overlayable },
                });
            }
            apply_auto_mounts(&auto, &mut mounts)?;
            assert_eq!(mounts.entries[0].kind, expected);
            assert_eq!(
                mounts.entries[1].kind,
                EntryKind::Directory { overlayable: false }
            );
        }
        Ok(())
    }
}
