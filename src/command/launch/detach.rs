//! Hand a prepared sandbox to the service manager so it keeps running without a terminal.

use anyhow::{Context, Result, ensure};
use std::{env, ffi::OsString, path::Path};

use super::launch_plan::LaunchPlan;
use crate::{cli::Launch, command::systemd_service, store::Store};

pub(super) fn run(store: &Store, args: Launch) -> Result<()> {
    // Create or validate the sandbox here: the folder picker still has a terminal, and
    // errors such as a busy sandbox reach the caller instead of the journal.
    let (sandbox, plan) = LaunchPlan::prepare_sandbox(store, &args)?;
    // The service has no terminal, so a shell would read end of file and exit at once.
    ensure!(
        !args.argv.is_empty() || plan.exec.is_some(),
        "--detach needs a program: name one after the sandbox, or set exec in its profile"
    );
    // The service reopens the sandbox under its own lock. Another launch can take the
    // lock in between, and the service then fails with a busy sandbox in its log.
    drop(sandbox);

    let program = env::current_exe().context("locating the sbl executable")?;
    let description = format!("Sable sandbox {} ({})", args.name, store.root.display());
    let argv = service_args(&store.root, &args.name, args.argv);
    systemd_service::start(&args.name, &description, &program, &argv)?;
    eprintln!(
        "Started {}. Follow its output with 'sbl logs {name} -f' and stop it with 'sbl stop {name}'",
        systemd_service::unit(&args.name),
        name = args.name,
    );
    Ok(())
}

/// Arguments for the service's own foreground launch. The sandbox exists by now, so the
/// service reopens its saved config and needs no profile.
fn service_args(store_root: &Path, name: &str, program: Vec<OsString>) -> Vec<OsString> {
    let mut argv = vec![
        "--sandbox-root".into(),
        store_root.into(),
        "launch".into(),
        name.into(),
    ];
    if !program.is_empty() {
        // Keep a program named like an option or a subcommand from being parsed as one.
        argv.push("--".into());
        argv.extend(program);
    }
    argv
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn service_reopens_the_sandbox_with_the_same_program() {
        let root = Path::new("/store");
        assert_eq!(
            service_args(root, "demo", vec!["rm".into(), "-p".into()]),
            [
                "--sandbox-root",
                "/store",
                "launch",
                "demo",
                "--",
                "rm",
                "-p"
            ]
        );
        assert_eq!(
            service_args(root, "demo", Vec::new()),
            ["--sandbox-root", "/store", "launch", "demo"]
        );
    }
}
