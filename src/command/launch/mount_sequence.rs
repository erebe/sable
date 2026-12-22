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

use super::{launch_plan::LaunchPlan, layout_file, podman_service};
use crate::command::argv::Argv;
use crate::utils::{
    bwrap::Bind,
    dns_resolver, gpu,
    mounts::{Entry, EntryKind, Layout},
    ssh_config, subids, xdg_runtime_dir,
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
    /// Subordinate ID files present in the sandbox root, masked with empty files.
    pub subids: Vec<PathBuf>,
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
            subids: subids::discover(&plan.root),
            cwd,
        })
    }
}

/// One Bubblewrap operation, in the order it must be applied. Host paths are
/// resolved; the adapter only prepares overlay layers and opens copied files.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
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
    /// A read-only file holding `data`, kept only in memory.
    ReadOnlyData {
        data: String,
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
    /// The host directory holding the API socket of the sandbox's Podman service,
    /// when one runs.
    pub containers_api: Option<&'a Path>,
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
    let private_run_mounted = steps.len();
    if let Some(api) = sandbox.containers_api {
        // Read-only, so the program can use the socket but not replace it.
        steps.push(bind(
            Bind::ReadOnly,
            api,
            Path::new(podman_service::SOCKET_DIR),
        ));
        let url = format!(
            "unix://{}/{}",
            podman_service::SOCKET_DIR,
            podman_service::SOCKET
        );
        // podman --remote reads the first, the Docker CLI and testcontainers the second.
        for key in ["CONTAINER_HOST", "DOCKER_HOST"] {
            steps.push(Step::SetEnv {
                key: key.into(),
                value: url.clone().into(),
            });
        }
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
    // no_new_privs disables the setuid newuidmap and newgidmap, so listing no
    // ranges lets tools fall back to a single ID mapping. Before profile
    // mounts, so an explicit mount of either file restores it.
    for path in &session.subids {
        if !hidden(&plan.root.join(path.strip_prefix("/")?)) {
            steps.push(Step::ReadOnlyData {
                data: String::new(),
                dst: path.clone(),
            });
        }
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

    if plan.expose_layout {
        let data = layout_file::render(sandbox.name, &plan.extra.excluded_roots, &steps);
        // Right after the private /run, so later mounts cannot make its parent read-only.
        steps.splice(
            private_run_mounted..private_run_mounted,
            [
                Step::SetEnv {
                    key: layout_file::ENV.into(),
                    value: layout_file::PATH.into(),
                },
                Step::ReadOnlyData {
                    data,
                    dst: layout_file::PATH.into(),
                },
            ],
        );
    }
    Ok(steps)
}

/// The command line wins over the saved exec, which wins over the user's shell.
pub(super) fn program(argv: Vec<OsString>, exec: Option<Argv>, shell: OsString) -> Vec<OsString> {
    if !argv.is_empty() {
        return argv;
    }
    match exec {
        Some(exec) => exec.into_vec().into_iter().map(Into::into).collect(),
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

/// Resolve a saved entry identically for the launch sequence and the layout browser.
pub fn entry_step(Entry { path, kind }: &Entry, root: &Path) -> Result<Step> {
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
    use crate::command::hooks::Hooks;
    use std::collections::BTreeMap;

    fn entry(path: &str, kind: EntryKind) -> Entry {
        Entry {
            path: path.into(),
            kind,
        }
    }

    fn plan(root: &str, mounts: Vec<Entry>, extra: Layout) -> LaunchPlan {
        LaunchPlan {
            root: root.into(),
            mounts: Layout {
                entries: mounts,
                excluded_roots: Vec::new(),
            },
            extra,
            no_net: false,
            no_dbus: false,
            expose_layout: false,
            containers: false,
            env: BTreeMap::new(),
            ch_dir: None,
            exec: None,
            hooks: Hooks::default(),
        }
    }

    fn session(entries: Vec<Entry>) -> HostSession {
        HostSession {
            layout: Layout {
                entries,
                excluded_roots: Vec::new(),
            },
            gpu: Some("/dev/dri".into()),
            dns: Some("/run/systemd/resolve".into()),
            subids: vec!["/etc/subuid".into(), "/etc/subgid".into()],
            cwd: None,
        }
    }

    fn sandbox() -> Identity<'static> {
        Identity {
            dir: Path::new("/store/demo"),
            name: "demo",
            containers_api: None,
        }
    }

    fn empty_file(path: &str) -> Step {
        Step::ReadOnlyData {
            data: String::new(),
            dst: path.into(),
        }
    }

    fn mounted_paths(steps: &[Step]) -> Vec<&Path> {
        steps
            .iter()
            .filter_map(|step| match step {
                Step::Tmpfs { path, .. } | Step::Dir(path) => Some(path),
                Step::Bind { dst, .. }
                | Step::CopyFile { dst, .. }
                | Step::Overlay { dst, .. }
                | Step::ReadOnlyData { dst, .. } => Some(dst),
                Step::Symlink { link, .. } => Some(link),
                _ => None,
            })
            .map(PathBuf::as_path)
            .collect()
    }

    #[test]
    fn private_filesystems_come_first_and_explicit_mounts_last() -> Result<()> {
        let mut plan = plan(
            "/",
            vec![entry("/home", EntryKind::ParentDirectory)],
            Layout {
                entries: vec![
                    entry("/home/ada", EntryKind::Tmpfs { mode: None }),
                    entry(
                        "/home/ada/app",
                        EntryKind::Overlay {
                            src: "/home/ada/src/app".into(),
                        },
                    ),
                ],
                excluded_roots: Vec::new(),
            },
        );
        plan.env.insert("EDITOR".into(), "nvim".into());
        plan.no_net = true;
        plan.ch_dir = Some("/home/ada/app".into());
        let session = session(vec![entry(
            "/run/user/1000",
            EntryKind::Tmpfs { mode: Some(0o700) },
        )]);

        let tmpfs = |path: &str, mode| Step::Tmpfs {
            path: path.into(),
            mode,
        };
        let env = |key: &str, value: &str| Step::SetEnv {
            key: key.into(),
            value: value.into(),
        };
        assert_eq!(
            assemble(&plan, &session, &sandbox())?,
            [
                env("EDITOR", "nvim"),
                env("SANDBOX", "/store/demo"),
                env("SANDBOX_NAME", "demo"),
                Step::ProcAndDev,
                tmpfs("/tmp", None),
                tmpfs("/run", None),
                read_only("/sys"),
                Step::Dir("/home".into()),
                tmpfs("/run/user/1000", Some(0o700)),
                bind(Bind::Device, Path::new("/dev/dri"), Path::new("/dev/dri")),
                read_only("/run/systemd/resolve"),
                empty_file("/etc/subuid"),
                empty_file("/etc/subgid"),
                tmpfs("/home/ada", None),
                Step::Overlay {
                    src: "/home/ada/src/app".into(),
                    dst: "/home/ada/app".into(),
                },
                Step::UnshareNetwork,
                Step::Chdir("/home/ada/app".into()),
            ]
        );
        Ok(())
    }

    #[test]
    fn the_exposed_layout_follows_the_private_run_and_describes_every_mount() -> Result<()> {
        let mut plan = plan(
            "/",
            vec![entry("/home", EntryKind::ParentDirectory)],
            Layout {
                entries: vec![entry(
                    "/home/ada/work",
                    EntryKind::Overlay {
                        src: "/home/ada/src".into(),
                    },
                )],
                excluded_roots: vec!["/store".into()],
            },
        );
        let session = session(Vec::new());
        let without = assemble(&plan, &session, &sandbox())?;
        plan.expose_layout = true;
        let mut with = assemble(&plan, &session, &sandbox())?;

        let run = with
            .iter()
            .position(|step| mounted_paths(std::slice::from_ref(step)) == [Path::new("/run")])
            .expect("the private /run is always mounted");
        let added: Vec<Step> = with.drain(run + 1..run + 3).collect();
        assert_eq!(with, without, "nothing else changes");
        let [
            Step::SetEnv { key, value },
            Step::ReadOnlyData { data, dst },
        ] = added.as_slice()
        else {
            panic!("expected the variable and the file: {added:?}");
        };
        assert_eq!(
            (key.as_str(), value.as_os_str()),
            ("SANDBOX_LAYOUT", "/run/sable/layout".as_ref())
        );
        assert_eq!(dst, Path::new("/run/sable/layout"));
        assert_eq!(
            *data,
            layout_file::render("demo", &["/store".into()], &without)
        );
        Ok(())
    }

    #[test]
    fn the_podman_socket_follows_the_private_run_with_its_client_variables() -> Result<()> {
        let plan = plan("/", Vec::new(), Layout::default());
        let session = session(Vec::new());
        let without = assemble(&plan, &session, &sandbox())?;
        let with_service = Identity {
            containers_api: Some(Path::new("/store/demo/containers/api")),
            ..sandbox()
        };
        let mut with = assemble(&plan, &session, &with_service)?;

        let run = with
            .iter()
            .position(|step| mounted_paths(std::slice::from_ref(step)) == [Path::new("/run")])
            .expect("the private /run is always mounted");
        let added: Vec<Step> = with.drain(run + 1..run + 4).collect();
        assert_eq!(with, without, "nothing else changes");
        let url = "unix:///run/sable/containers/podman.sock";
        assert_eq!(
            added,
            [
                bind(
                    Bind::ReadOnly,
                    Path::new("/store/demo/containers/api"),
                    Path::new("/run/sable/containers")
                ),
                Step::SetEnv {
                    key: "CONTAINER_HOST".into(),
                    value: url.into()
                },
                Step::SetEnv {
                    key: "DOCKER_HOST".into(),
                    value: url.into()
                },
            ]
        );
        Ok(())
    }

    #[test]
    fn hidden_paths_are_never_restored_by_system_or_session_mounts() -> Result<()> {
        let hidden = ["/sys", "/run/user", "/dev/dri", "/run/systemd", "/store"];
        let plan = plan(
            "/",
            Vec::new(),
            Layout {
                entries: Vec::new(),
                excluded_roots: hidden.map(PathBuf::from).to_vec(),
            },
        );
        let session = session(vec![
            entry("/run/user/1000/bus", EntryKind::OptionalReadOnlyBind),
            entry(
                "/store/demo/upper/secret",
                EntryKind::CopyFile {
                    src: "/store/demo/upper/secret".into(),
                    mode: None,
                },
            ),
            entry("/run/media", EntryKind::OptionalReadOnlyBind),
        ]);
        let steps = assemble(&plan, &session, &sandbox())?;
        let mounted = mounted_paths(&steps);
        for path in hidden {
            assert!(
                !mounted.iter().any(|mounted| mounted.starts_with(path)),
                "{path} restored: {mounted:?}"
            );
        }
        assert!(mounted.contains(&Path::new("/run/media")));
        Ok(())
    }

    #[test]
    fn subid_files_are_masked_unless_hidden_and_extra_mounts_win() -> Result<()> {
        let restored = || {
            entry(
                "/etc/subuid",
                EntryKind::ReadOnlyBind {
                    src: "/rootfs/etc/subuid".into(),
                },
            )
        };
        let plan = plan(
            "/rootfs",
            Vec::new(),
            Layout {
                entries: vec![restored()],
                excluded_roots: vec!["/rootfs/etc/subgid".into()],
            },
        );
        let session = session(Vec::new());
        let steps = assemble(&plan, &session, &sandbox())?;
        let position = |step: &Step| steps.iter().position(|s| s == step);
        let mask = position(&empty_file("/etc/subuid")).expect("/etc/subuid is masked");
        let dns = position(&read_only("/run/systemd/resolve")).expect("DNS is mounted");
        let explicit = position(&entry_step(&restored(), Path::new("/"))?)
            .expect("the explicit mount is applied");
        assert!(dns < mask && mask < explicit, "{steps:?}");
        assert_eq!(
            position(&empty_file("/etc/subgid")),
            None,
            "hidden host file"
        );
        Ok(())
    }

    #[test]
    fn discovered_entries_map_under_the_root_while_explicit_sources_stay_host_paths() -> Result<()>
    {
        let plan = plan(
            "/rootfs",
            vec![
                entry("/etc", EntryKind::Directory { overlayable: true }),
                entry("/etc/hosts", EntryKind::File { size: 12 }),
                entry(
                    "/var/big",
                    EntryKind::File {
                        size: MAX_COPIED_FILE_SIZE + 1,
                    },
                ),
                entry("/nfs", EntryKind::Directory { overlayable: false }),
                entry("/root", EntryKind::OptionalReadOnlyBind),
                entry(
                    "/bin",
                    EntryKind::Symlink {
                        target: "usr/bin".into(),
                    },
                ),
            ],
            Layout {
                entries: vec![entry("/data", EntryKind::Bind { src: "/srv".into() })],
                excluded_roots: Vec::new(),
            },
        );
        let mut session = session(Vec::new());
        (session.gpu, session.dns, session.subids) = (None, None, Vec::new());
        let steps = assemble(&plan, &session, &sandbox())?;
        let mounts = steps
            .iter()
            .skip_while(|step| **step != read_only("/sys"))
            .skip(1)
            .collect::<Vec<_>>();
        assert_eq!(
            mounts,
            [
                &Step::Overlay {
                    src: "/rootfs/etc".into(),
                    dst: "/etc".into()
                },
                &Step::CopyFile {
                    src: "/rootfs/etc/hosts".into(),
                    dst: "/etc/hosts".into(),
                    mode: None
                },
                &bind(
                    Bind::ReadOnly,
                    Path::new("/rootfs/var/big"),
                    Path::new("/var/big")
                ),
                &bind(Bind::ReadOnly, Path::new("/rootfs/nfs"), Path::new("/nfs")),
                &bind(
                    Bind::TryReadOnly,
                    Path::new("/rootfs/root"),
                    Path::new("/root")
                ),
                &Step::Symlink {
                    target: "usr/bin".into(),
                    link: "/bin".into()
                },
                &bind(Bind::ReadWrite, Path::new("/srv"), Path::new("/data")),
            ]
        );
        Ok(())
    }

    #[test]
    fn host_working_directory_is_translated_unless_the_plan_names_one() -> Result<()> {
        let mut plan = plan("/rootfs", Vec::new(), Layout::default());
        let mut session = session(Vec::new());
        session.cwd = Some("/rootfs/src".into());
        let chdir = |plan: &LaunchPlan, session: &HostSession| -> Result<Option<Step>> {
            Ok(assemble(plan, session, &sandbox())?
                .into_iter()
                .find(|step| matches!(step, Step::Chdir(_))))
        };
        assert_eq!(chdir(&plan, &session)?, Some(Step::Chdir("/src".into())));
        plan.ch_dir = Some("/work".into());
        assert_eq!(chdir(&plan, &session)?, Some(Step::Chdir("/work".into())));
        Ok(())
    }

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

    #[test]
    fn the_command_line_wins_over_the_saved_exec_which_wins_over_the_shell() -> Result<()> {
        let shell = || OsString::from("/bin/zsh");
        let exec = Some(Argv::new("exec", vec!["herdr".into(), "server".into()])?);
        assert_eq!(
            program(vec!["bash".into()], exec.clone(), shell()),
            [OsString::from("bash")]
        );
        assert_eq!(program(Vec::new(), exec, shell()), ["herdr", "server"]);
        assert_eq!(program(Vec::new(), None, shell()), [shell()]);
        Ok(())
    }
}
