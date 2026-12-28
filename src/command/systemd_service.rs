//! Start and control a transient service for each sandbox launch, in the caller's
//! user manager, or in the system manager for root.

mod foreground;
mod identity;
mod scope;
mod shutdown;

use crate::store::Store;
use anyhow::{Context, Result, ensure};
pub(super) use identity::{Service, lookup};
use scope::Scope;
pub(super) use shutdown::stop_service;
use std::{
    env,
    ffi::OsString,
    os::{
        linux::net::SocketAddrExt,
        unix::{
            ffi::OsStrExt,
            net::{SocketAddr, UnixDatagram},
        },
    },
    path::Path,
    process::Command,
};

/// Variables that the service manager sets for each service. The sandbox never inherits
/// them: forwarded with `--setenv`, the caller's values would override the ones systemd
/// gives the worker's service.
pub(super) const SERVICE_MANAGER_VARIABLES: &[&str] = &[
    "INVOCATION_ID",
    "JOURNAL_STREAM",
    "LISTEN_FDNAMES",
    "LISTEN_FDS",
    "LISTEN_PID",
    "MAINPID",
    "MANAGERPID",
    "MEMORY_PRESSURE_WATCH",
    "MEMORY_PRESSURE_WRITE",
    "NOTIFY_SOCKET",
    "SYSTEMD_EXEC_PID",
    "WATCHDOG_PID",
    "WATCHDOG_USEC",
];

/// Sandbox names only use characters that are valid in unit names, so no escaping is needed.
pub(super) fn unit(name: &str) -> String {
    format!("sbl-{name}.service")
}

/// Name of the sandbox whose service holds a process, from the content of its
/// `/proc/PID/cgroup`. Unlike its environment, a sandboxed program cannot rewrite
/// the cgroup it runs in, so this tells which launch a process belongs to.
pub(super) fn sandbox_in_cgroup(cgroup: &str) -> Option<&str> {
    cgroup
        .lines()
        .filter_map(|line| line.splitn(3, ':').nth(2))
        .flat_map(|path| path.rsplit('/'))
        .find_map(sandbox_of_unit)
}

/// The reverse of [`unit`].
fn sandbox_of_unit(unit: &str) -> Option<&str> {
    unit.strip_prefix("sbl-")?
        .strip_suffix(".service")
        .filter(|name| !name.is_empty())
}

/// Check that the manager is reachable and the unit name is free.
pub(super) fn check_available(store: &Store, name: &str) -> Result<()> {
    ensure!(lookup(store, name)?.is_none(), "sandbox {name} is busy");
    Ok(())
}

/// A hidden subcommand alone must not enable an unmanaged launch.
pub(super) fn verify_worker(store: &Store, name: &str) -> Result<()> {
    let id = env::var("INVOCATION_ID").context("worker requires a systemd service")?;
    let service = lookup(store, name)?.context("worker has no sandbox service")?;
    ensure!(
        service.invocation == id && service.main_pid == std::process::id() && !service.stopping,
        "worker is not the main process of {}",
        unit(name)
    );
    Ok(())
}

/// Report the boundary even when a hook immediately acquires the lock for a merge.
pub(super) fn notify_hooks() -> Result<()> {
    let path = env::var_os("NOTIFY_SOCKET").context("missing systemd notification socket")?;
    let address = match path.as_bytes().strip_prefix(b"@") {
        Some(name) => SocketAddr::from_abstract_name(name),
        None => SocketAddr::from_pathname(path),
    }
    .context("reading systemd notification address")?;
    let socket = UnixDatagram::unbound().context("opening systemd notification socket")?;
    socket
        .send_to_addr(format!("STATUS={}", identity::HOOKS).as_bytes(), &address)
        .context("notifying systemd of hook phase")?;
    Ok(())
}

/// Start `program args` as a transient service named after the sandbox, passing it
/// `variables` from the caller's environment.
pub(super) fn start(
    store: &Store,
    name: &str,
    detached: bool,
    program: &Path,
    args: &[OsString],
    variables: impl IntoIterator<Item = (String, OsString)>,
) -> Result<()> {
    let description = identity::description(store, detached)?;
    let variables = forwarded_variables(variables);
    let scope = Scope::current();
    let command = start_command(
        scope,
        &unit(name),
        &description,
        &variables,
        program,
        args,
        detached,
    );
    if detached {
        run(command)
    } else {
        foreground::run(command, scope, store, name, &description)
    }
}

pub(super) fn logs(name: &str, follow: bool, lines: Option<u32>) -> Result<()> {
    run(logs_command(Scope::current(), &unit(name), follow, lines))
}

fn start_command(
    scope: Scope,
    unit: &str,
    description: &str,
    variables: &[String],
    program: &Path,
    args: &[OsString],
    detached: bool,
) -> Command {
    let mut command = Command::new("systemd-run");
    command.args([
        scope.flag(),
        "--quiet",
        // Unload the unit even after a failure so the next launch can reuse its name.
        "--collect",
        // A launch maps the host working directory into the sandbox.
        "--same-dir",
        // Report a missing executable instead of starting a unit that fails at once.
        "--service-type=exec",
        // Pass program arguments verbatim, without systemd's $VARIABLE expansion.
        "--expand-environment=no",
        // Only the worker gets SIGTERM. Sable times program shutdown separately
        // so systemd never kills a slow post_stop hook at its usual deadline.
        "--property=KillMode=mixed",
        "--property=TimeoutStopSec=infinity",
        "--property=NotifyAccess=main",
    ]);
    if !detached {
        // Together these choose a PTY only if all three streams are terminals.
        command.args(["--wait", "--pty", "--pipe"]);
    }
    command
        .arg(format!("--unit={unit}"))
        .arg(format!("--description={description}"));
    // A name without a value makes systemd-run copy the value from its own environment,
    // which keeps secrets out of the world-readable command line.
    for name in variables {
        command.arg(format!("--setenv={name}"));
    }
    command.arg("--").arg(program).args(args);
    command
}

fn logs_command(scope: Scope, unit: &str, follow: bool, lines: Option<u32>) -> Command {
    let mut command = Command::new("journalctl");
    command.args([scope.flag(), &format!("--unit={unit}")]);
    if follow {
        command.arg("--follow");
    }
    if let Some(lines) = lines {
        command.arg(format!("--lines={lines}"));
    }
    command
}

/// Names of the variables to forward. The service manager starts the unit with its own
/// environment, so each one must be named; systemd-run copies the values from its own.
fn forwarded_variables(variables: impl IntoIterator<Item = (String, OsString)>) -> Vec<String> {
    variables
        .into_iter()
        .filter_map(|(name, value)| {
            // Values travel over D-Bus, which only carries UTF-8 strings.
            if value.to_str().is_none() {
                eprintln!("Not passing {name} to the service: its value is not UTF-8");
                return None;
            }
            Some(name)
        })
        .collect()
}

fn run(mut command: Command) -> Result<()> {
    let program = command.get_program().to_owned();
    let status = command
        .status()
        .with_context(|| format!("running {}", program.display()))?;
    ensure!(status.success(), "{} failed ({status})", program.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;

    fn args(command: &Command) -> Vec<&OsStr> {
        command.get_args().collect()
    }

    #[test]
    fn unit_names_carry_the_sandbox_name() {
        assert_eq!(unit("my.box-1_a"), "sbl-my.box-1_a.service");
    }

    #[test]
    fn a_process_in_a_sandbox_service_names_its_sandbox() {
        for (cgroup, sandbox) in [
            (
                "0::/user.slice/user-1000.slice/user@1000.service/app.slice/sbl-my.box-1_a.service\n",
                Some("my.box-1_a"),
            ),
            ("0::/system.slice/sbl-demo.service\n", Some("demo")),
            (
                "0::/user.slice/user-1000.slice/user@1000.service/app.slice/firefox.service\n",
                None,
            ),
            ("0::/user.slice/user-1000.slice/sbl-.service\n", None),
            ("0::/\n", None),
        ] {
            assert_eq!(sandbox_in_cgroup(cgroup), sandbox, "{cgroup}");
        }
    }

    #[test]
    fn start_forwards_variable_names_and_keeps_the_program_last() {
        let command = start_command(
            Scope::User,
            "sbl-demo.service",
            "Sable sandbox demo",
            &["HOME".into(), "API_TOKEN".into()],
            Path::new("/bin/sbl"),
            &["__worker".into(), "demo".into(), "--".into(), "a b".into()],
            true,
        );
        assert_eq!(command.get_program(), "systemd-run");
        let args = args(&command);
        let separator = args.iter().position(|arg| *arg == "--").unwrap();
        let (options, program) = args.split_at(separator);
        for expected in [
            "--user",
            "--same-dir",
            "--expand-environment=no",
            "--property=KillMode=mixed",
            "--unit=sbl-demo.service",
            "--description=Sable sandbox demo",
            "--setenv=HOME",
            "--setenv=API_TOKEN",
        ] {
            assert!(options.contains(&OsStr::new(expected)), "{expected}");
        }
        assert_eq!(program, ["--", "/bin/sbl", "__worker", "demo", "--", "a b"]);
    }

    #[test]
    fn root_starts_its_sandbox_in_the_system_manager() {
        let command = start_command(
            Scope::System,
            "sbl-demo.service",
            "Sable sandbox demo",
            &[],
            Path::new("/bin/sbl"),
            &[],
            false,
        );
        let args = args(&command);
        assert!(args.contains(&OsStr::new("--system")));
        assert!(!args.contains(&OsStr::new("--user")));
    }

    #[test]
    fn logs_target_the_sandbox_unit() {
        let logs = logs_command(Scope::User, "sbl-demo.service", false, None);
        assert_eq!(logs.get_program(), "journalctl");
        assert_eq!(args(&logs), ["--user", "--unit=sbl-demo.service"]);
        let logs = logs_command(Scope::System, "sbl-demo.service", true, Some(20));
        assert_eq!(
            args(&logs),
            [
                "--system",
                "--unit=sbl-demo.service",
                "--follow",
                "--lines=20"
            ]
        );
    }

    #[test]
    fn only_utf8_values_are_forwarded() {
        use std::os::unix::ffi::OsStringExt;
        let variables = [
            ("HOME", b"/home/ada".to_vec()),
            ("BINARY", vec![0xff]),
            ("LANG", b"C.UTF-8".to_vec()),
        ]
        .map(|(name, value)| (name.to_owned(), OsString::from_vec(value)));
        assert_eq!(forwarded_variables(variables), ["HOME", "LANG"]);
    }
}
