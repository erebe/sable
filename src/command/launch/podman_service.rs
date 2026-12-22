//! Run a private Podman API service for one sandbox, so its tests can start
//! containers such as Postgres without reaching the host's files.
//!
//! Inside the sandbox, `no_new_privs` disables `newuidmap`, so Podman there gets
//! a single ID and images that switch users fail. The service instead runs in its
//! own Bubblewrap sandbox, as root of a user namespace that sbl maps from the host
//! with the user's subordinate ranges. It starts from an empty root that holds only
//! the system files and this sandbox's `containers/` directory, so containers can
//! bind-mount nothing else. The sandbox reaches it only through its API socket.

use anyhow::{Context, Result, bail, ensure};
use rustix::process::{Pid, Signal, kill_process};
use std::{
    env,
    ffi::OsString,
    fs::{self, DirBuilder, File},
    io::{ErrorKind, Read, Seek, SeekFrom},
    os::unix::{fs::DirBuilderExt, net::UnixStream},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use super::{mount_sequence::Step, run};
use crate::{
    store::Sandbox,
    utils::{
        bwrap::{Bind, Bwrap},
        dns_resolver,
        id_ranges::{self, IdRanges},
        subids,
    },
};

/// Where the API socket's directory appears, both in the sandbox and in the service.
pub(super) const SOCKET_DIR: &str = "/run/sable/containers";
pub(super) const SOCKET: &str = "podman.sock";

/// Where the service keeps images and volumes, inside its own sandbox.
const STORAGE: &str = "/var/lib/sable/containers";
const STORAGE_CONF: &str = "/run/sable/storage.conf";
const TUN: &str = "/dev/net/tun";
const READY_TIMEOUT: Duration = Duration::from_secs(10);
const STOP_TIMEOUT: Duration = Duration::from_secs(5);

/// Host tools the service needs, with the package that usually provides them.
const TOOLS: [(&str, &str); 4] = [
    ("podman", "podman"),
    ("newuidmap", "shadow or uidmap"),
    ("newgidmap", "shadow or uidmap"),
    ("getsubids", "shadow or uidmap"),
];

/// The running service. Dropping it stops its containers, then the service.
pub(super) struct Service {
    child: Child,
    dirs: Dirs,
}

/// The service's state under the sandbox's `containers/` directory.
struct Dirs {
    root: PathBuf,
    storage: PathBuf,
    home: PathBuf,
    api: PathBuf,
    /// Runtime and home directory of the host-side client that stops the containers.
    client: PathBuf,
}

impl Dirs {
    fn new(root: PathBuf) -> Self {
        Self {
            storage: root.join("storage"),
            home: root.join("home"),
            api: root.join("api"),
            client: root.join("client"),
            root,
        }
    }

    fn create(&self) -> Result<()> {
        for dir in [
            &self.root,
            &self.storage,
            &self.home,
            &self.api,
            &self.client,
        ] {
            DirBuilder::new()
                .mode(0o700)
                .recursive(true)
                .create(dir)
                .with_context(|| format!("creating {}", dir.display()))?;
        }
        Ok(())
    }
}

/// Host paths the service sandbox shows, probed once before it starts.
struct HostSystem {
    /// `/bin`, `/lib`, `/lib64` and `/sbin`, as symlinks or read-only binds.
    top_level: Vec<Step>,
    /// The subordinate ID files present in `/etc`, masked like in the sandbox.
    subids: Vec<PathBuf>,
    dns: Option<PathBuf>,
    tun: bool,
}

impl HostSystem {
    fn probe() -> Result<Self> {
        let mut top_level = Vec::new();
        for name in ["/bin", "/lib", "/lib64", "/sbin"] {
            let path = Path::new(name);
            match path.read_link() {
                Ok(target) => top_level.push(Step::Symlink {
                    target,
                    link: path.into(),
                }),
                Err(_) if path.is_dir() => top_level.push(read_only(path)),
                Err(_) => {}
            }
        }
        Ok(Self {
            top_level,
            subids: subids::discover(Path::new("/")),
            dns: dns_resolver::discover(),
            tun: Path::new(TUN).exists(),
        })
    }
}

/// Start the sandbox's Podman service and wait until its socket accepts connections.
pub(super) fn start(sandbox: &Sandbox) -> Result<Service> {
    let ranges = preflight().context("starting the Podman service for containers: true")?;
    let dirs = Dirs::new(sandbox.containers_dir());
    dirs.create()?;
    let socket = dirs.api.join(SOCKET);
    match fs::remove_file(&socket) {
        Err(error) if error.kind() != ErrorKind::NotFound => {
            return Err(error).with_context(|| format!("removing {}", socket.display()));
        }
        _ => {}
    }
    let log_path = dirs.root.join("service.log");
    let log =
        File::create(&log_path).with_context(|| format!("creating {}", log_path.display()))?;

    let bwrap = isolated_bwrap(
        sandbox,
        steps(&dirs, (ranges.uid(), ranges.gid()), &HostSystem::probe()?),
    )?;
    let argv = ["podman", "system", "service", "--time=0"]
        .map(OsString::from)
        .into_iter()
        .chain([format!("unix://{SOCKET_DIR}/{SOCKET}").into()])
        .collect();
    let child = bwrap
        .spawn_with_id_maps(argv, &ranges, log)
        .context("starting the Podman service")?;
    let mut service = Service { child, dirs };
    service
        .wait_ready(&socket)
        .with_context(|| format!("see {}", log_path.display()))?;
    Ok(service)
}

/// Delete the service's images and volumes. Their files belong to subordinate IDs,
/// so only a process in the same kind of mapped namespace can remove them.
pub(super) fn remove_storage(sandbox: &Sandbox) -> Result<()> {
    let dirs = Dirs::new(sandbox.containers_dir());
    if !dirs.root.try_exists()? {
        return Ok(());
    }
    let ranges = preflight().context("removing the Podman storage")?;
    let host = HostSystem::probe()?;
    let mut steps = vec![Step::SetEnv {
        key: "PATH".into(),
        value: "/usr/local/bin:/usr/bin:/bin".into(),
    }];
    steps.extend(host.top_level);
    steps.extend([
        read_only("/usr"),
        bind(Bind::ReadWrite, &dirs.root, Path::new("/containers")),
    ]);
    let bwrap = isolated_bwrap(sandbox, steps)?;
    let mut output = tempfile::tempfile().context("creating a temporary log")?;
    let argv = [
        "rm",
        "-rf",
        "--",
        "/containers/storage",
        "/containers/home",
        "/containers/client",
    ]
    .map(OsString::from)
    .to_vec();
    let mut child = bwrap.spawn_with_id_maps(argv, &ranges, output.try_clone()?)?;
    let status = child.wait().context("waiting for rm")?;
    if !status.success() {
        let mut text = String::new();
        output.seek(SeekFrom::Start(0))?;
        output.read_to_string(&mut text)?;
        bail!(
            "removing {} failed ({status}): {}",
            dirs.storage.display(),
            text.trim()
        );
    }
    Ok(())
}

impl Service {
    /// The host directory holding the API socket, shared read-only with the sandbox.
    pub(super) fn api_dir(&self) -> &Path {
        &self.dirs.api
    }

    fn wait_ready(&mut self, socket: &Path) -> Result<()> {
        let deadline = Instant::now() + READY_TIMEOUT;
        loop {
            if UnixStream::connect(socket).is_ok() {
                return Ok(());
            }
            if let Some(status) = self.child.try_wait()? {
                bail!("the Podman service exited ({status})");
            }
            ensure!(
                Instant::now() < deadline,
                "the Podman service did not open its socket within {} s",
                READY_TIMEOUT.as_secs()
            );
            thread::sleep(Duration::from_millis(50));
        }
    }

    fn stop_containers(&self) -> Result<()> {
        let mut url = OsString::from("unix://");
        url.push(self.dirs.api.join(SOCKET));
        // A client keeps state in its runtime directory. Give it a private one, so
        // it never creates the host's $XDG_RUNTIME_DIR/libpod, which every later
        // sandbox would then see read-only.
        let output = Command::new("podman")
            .env_clear()
            .env("PATH", env::var_os("PATH").unwrap_or_default())
            .env("HOME", &self.dirs.client)
            .env("XDG_RUNTIME_DIR", &self.dirs.client)
            .arg("--remote")
            .arg("--url")
            .arg(url)
            .args(["stop", "--all", "--time", "10"])
            .stdin(Stdio::null())
            .output()
            .context("running podman stop")?;
        ensure!(
            output.status.success(),
            "podman stop failed ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        );
        Ok(())
    }

    /// Ending Bubblewrap ends the service's PID namespace, and so every container.
    fn terminate(&mut self) -> Result<()> {
        if let Some(pid) = Pid::from_raw(self.child.id().try_into()?) {
            // The process may have exited already, which wait reports below.
            let _ = kill_process(pid, Signal::TERM);
        }
        let deadline = Instant::now() + STOP_TIMEOUT;
        while self.child.try_wait()?.is_none() {
            if Instant::now() >= deadline {
                self.child.kill()?;
                self.child.wait()?;
                break;
            }
            thread::sleep(Duration::from_millis(50));
        }
        Ok(())
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        // Stop the containers first, so databases shut down cleanly instead of
        // being killed with the namespace.
        if let Err(error) = self.stop_containers() {
            eprintln!("Warning: stopping the sandbox's containers: {error:#}");
        }
        if let Err(error) = self.terminate() {
            eprintln!("Warning: stopping the Podman service: {error:#}");
        }
    }
}

/// Check the host tools, then read the user's subordinate ranges.
fn preflight() -> Result<IdRanges> {
    let path = env::var_os("PATH").unwrap_or_default();
    for (tool, package) in TOOLS {
        ensure!(
            env::split_paths(&path).any(|dir| dir.join(tool).is_file()),
            "{tool} is missing: install {package} on the host"
        );
    }
    id_ranges::discover(&current_user()?)
}

/// The user name that `/etc/subuid` lists, from the passwd database.
fn current_user() -> Result<String> {
    let output = Command::new("id")
        .arg("-un")
        .output()
        .context("running id -un")?;
    ensure!(output.status.success(), "id -un failed ({})", output.status);
    Ok(String::from_utf8(output.stdout)
        .context("reading the user name")?
        .trim()
        .to_owned())
}

/// A Bubblewrap sandbox that is root of its own user namespace, with an empty
/// environment, and `steps` as its only content.
fn isolated_bwrap(sandbox: &Sandbox, steps: Vec<Step>) -> Result<Bwrap> {
    let mut bwrap = Bwrap::new();
    bwrap.unshare_user_as_root();
    // The host's variables, such as CONTAINERS_CONF, would point to files outside.
    bwrap.clear_env();
    for step in steps {
        run::apply(&mut bwrap, sandbox, step)?;
    }
    Ok(bwrap)
}

/// Everything the service sandbox shows, in order. Nothing from the host
/// appears unless it is listed here.
fn steps(dirs: &Dirs, (uid, gid): (u32, u32), host: &HostSystem) -> Vec<Step> {
    let env = |key: &str, value: String| Step::SetEnv {
        key: key.into(),
        value: value.into(),
    };
    let mut steps = vec![
        env(
            "PATH",
            "/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin".into(),
        ),
        env("HOME", "/root".into()),
        env("XDG_RUNTIME_DIR", "/run".into()),
        env("CONTAINERS_STORAGE_CONF", STORAGE_CONF.into()),
        // sbl has already mapped the namespace, as `podman unshare` would.
        env("_CONTAINERS_USERNS_CONFIGURED", "done".into()),
        env("_CONTAINERS_ROOTLESS_UID", uid.to_string()),
        env("_CONTAINERS_ROOTLESS_GID", gid.to_string()),
        Step::ProcAndDev,
    ];
    steps.extend(["/tmp", "/var/tmp", "/run"].map(|path| Step::Tmpfs {
        path: path.into(),
        mode: None,
    }));
    steps.push(read_only("/usr"));
    steps.extend(host.top_level.iter().cloned());
    steps.push(read_only("/etc"));
    // The namespace is already mapped. Podman must not try newuidmap again.
    steps.extend(host.subids.iter().map(|path| Step::ReadOnlyData {
        data: String::new(),
        dst: path.clone(),
    }));
    // Podman reads the cgroup mode from /sys.
    steps.push(read_only("/sys"));
    if host.tun {
        // pasta creates the containers' network with a tap device.
        steps.push(bind(Bind::Device, Path::new(TUN), Path::new(TUN)));
    }
    if let Some(dns) = &host.dns {
        steps.push(read_only(dns));
    }
    steps.extend([
        bind(Bind::ReadWrite, &dirs.storage, Path::new(STORAGE)),
        bind(Bind::ReadWrite, &dirs.home, Path::new("/root")),
        bind(Bind::ReadWrite, &dirs.api, Path::new(SOCKET_DIR)),
        Step::ReadOnlyData {
            data: format!(
                "[storage]\ndriver = \"overlay\"\ngraphroot = \"{STORAGE}\"\nrunroot = \"/run/containers\"\n"
            ),
            dst: STORAGE_CONF.into(),
        },
    ]);
    steps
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_service_sees_only_system_files_and_its_own_directory() {
        let dirs = Dirs::new("/store/demo/containers".into());
        let host = HostSystem {
            top_level: vec![Step::Symlink {
                target: "usr/bin".into(),
                link: "/bin".into(),
            }],
            subids: vec!["/etc/subuid".into()],
            dns: Some("/run/systemd/resolve".into()),
            tun: true,
        };
        let steps = steps(&dirs, (1000, 1001), &host);

        let system = ["/usr", "/etc", "/sys", TUN, "/run/systemd/resolve"].map(Path::new);
        for step in &steps {
            if let Step::Bind { kind, src, .. } = step {
                let own = src.starts_with(&dirs.root);
                assert!(own || system.contains(&src.as_path()), "{step:?}");
                assert!(
                    own || *kind != Bind::ReadWrite,
                    "only its own directory is writable: {step:?}"
                );
            }
        }
        for expected in [
            Step::SetEnv {
                key: "_CONTAINERS_USERNS_CONFIGURED".into(),
                value: "done".into(),
            },
            Step::SetEnv {
                key: "_CONTAINERS_ROOTLESS_GID".into(),
                value: "1001".into(),
            },
            Step::ReadOnlyData {
                data: String::new(),
                dst: "/etc/subuid".into(),
            },
            bind(
                Bind::ReadWrite,
                Path::new("/store/demo/containers/api"),
                Path::new(SOCKET_DIR),
            ),
        ] {
            assert!(steps.contains(&expected), "missing {expected:?}");
        }
        // Mounts below /run need the private /run first.
        let position = |dst: &str| {
            steps.iter().position(|step| match step {
                Step::Tmpfs { path, .. } => path == Path::new(dst),
                Step::Bind { dst: d, .. } | Step::ReadOnlyData { dst: d, .. } => {
                    d == Path::new(dst)
                }
                _ => false,
            })
        };
        assert!(position("/run") < position(SOCKET_DIR));
        assert!(position("/run") < position(STORAGE_CONF));
    }
}
