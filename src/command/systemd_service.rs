//! Run sandboxes as systemd user services so they outlive the terminal that started them.

use anyhow::{Context, Result, ensure};
use std::{
    env,
    ffi::OsString,
    path::Path,
    process::{Command, Stdio},
};

/// Variables that the service manager sets for each service. The caller's values describe
/// the caller's own service and would override the ones systemd gives the new service.
const SERVICE_MANAGER_VARIABLES: &[&str] = &[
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

/// Start `program args` as a transient user service named after the sandbox.
pub(super) fn start(
    name: &str,
    description: &str,
    program: &Path,
    args: &[OsString],
) -> Result<()> {
    let variables = forwarded_variables(env::vars_os());
    run(start_command(
        &unit(name),
        description,
        &variables,
        program,
        args,
    ))
}

pub(super) fn stop(name: &str) -> Result<()> {
    run(stop_command(&unit(name)))
}

/// Whether the sandbox runs as a service. A missing systemctl means no service runs.
pub(super) fn is_active(name: &str) -> bool {
    is_active_command(&unit(name))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

pub(super) fn logs(name: &str, follow: bool, lines: Option<u32>) -> Result<()> {
    run(logs_command(&unit(name), follow, lines))
}

fn start_command(
    unit: &str,
    description: &str,
    variables: &[String],
    program: &Path,
    args: &[OsString],
) -> Command {
    let mut command = Command::new("systemd-run");
    command.args([
        "--user",
        "--quiet",
        // Unload the unit even after a failure so the next launch can reuse its name.
        "--collect",
        // A launch maps the host working directory into the sandbox.
        "--same-dir",
        // Report a missing executable instead of starting a unit that fails at once.
        "--service-type=exec",
        // Pass program arguments verbatim, without systemd's $VARIABLE expansion.
        "--expand-environment=no",
        // Stop signals sbl alone, which owns shutting the sandbox down. The stop
        // timeout still sends SIGKILL to every process in the unit.
        "--property=KillMode=mixed",
    ]);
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

fn stop_command(unit: &str) -> Command {
    let mut command = Command::new("systemctl");
    command.args(["--user", "stop", unit]);
    command
}

fn is_active_command(unit: &str) -> Command {
    let mut command = Command::new("systemctl");
    command.args(["--user", "is-active", "--quiet", unit]);
    command
}

fn logs_command(unit: &str, follow: bool, lines: Option<u32>) -> Command {
    let mut command = Command::new("journalctl");
    command.args(["--user", &format!("--unit={unit}")]);
    if follow {
        command.arg("--follow");
    }
    if let Some(lines) = lines {
        command.arg(format!("--lines={lines}"));
    }
    command
}

/// Names of the variables a foreground launch would pass to the sandbox. The service
/// manager starts with its own environment, so each one must be forwarded explicitly.
fn forwarded_variables(variables: impl IntoIterator<Item = (OsString, OsString)>) -> Vec<String> {
    variables
        .into_iter()
        .filter_map(|(name, value)| {
            let name = name.into_string().ok().filter(|name| valid_name(name))?;
            if SERVICE_MANAGER_VARIABLES.contains(&name.as_str()) {
                return None;
            }
            // Values travel over D-Bus, which only carries UTF-8 strings.
            if value.to_str().is_none() {
                eprintln!("Not passing {name} to the service: its value is not UTF-8");
                return None;
            }
            Some(name)
        })
        .collect()
}

fn valid_name(name: &str) -> bool {
    name.bytes()
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == b'_')
        && name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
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
    fn start_forwards_variable_names_and_keeps_the_program_last() {
        let command = start_command(
            "sbl-demo.service",
            "Sable sandbox demo",
            &["HOME".into(), "API_TOKEN".into()],
            Path::new("/bin/sbl"),
            &["launch".into(), "demo".into(), "--".into(), "a b".into()],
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
        assert_eq!(program, ["--", "/bin/sbl", "launch", "demo", "--", "a b"]);
    }

    #[test]
    fn stop_and_logs_target_the_sandbox_unit() {
        let stop = stop_command("sbl-demo.service");
        assert_eq!(stop.get_program(), "systemctl");
        assert_eq!(args(&stop), ["--user", "stop", "sbl-demo.service"]);

        let active = is_active_command("sbl-demo.service");
        assert_eq!(active.get_program(), "systemctl");
        assert_eq!(
            args(&active),
            ["--user", "is-active", "--quiet", "sbl-demo.service"]
        );

        let logs = logs_command("sbl-demo.service", false, None);
        assert_eq!(logs.get_program(), "journalctl");
        assert_eq!(args(&logs), ["--user", "--unit=sbl-demo.service"]);
        let logs = logs_command("sbl-demo.service", true, Some(20));
        assert_eq!(
            args(&logs),
            [
                "--user",
                "--unit=sbl-demo.service",
                "--follow",
                "--lines=20"
            ]
        );
    }

    #[test]
    fn only_portable_caller_variables_are_forwarded() {
        use std::os::unix::ffi::OsStringExt;
        let variables = [
            ("HOME", b"/home/ada".to_vec()),
            ("_private", b"x".to_vec()),
            ("JOURNAL_STREAM", b"8:1234".to_vec()),
            ("INVOCATION_ID", b"abc".to_vec()),
            ("1BAD", b"x".to_vec()),
            ("BAD-NAME", b"x".to_vec()),
            ("BINARY", vec![0xff]),
        ]
        .map(|(name, value)| (OsString::from(name), OsString::from_vec(value)));
        assert_eq!(forwarded_variables(variables), ["HOME", "_private"]);
    }
}
