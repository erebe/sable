//! Run the assembled launch steps, holding the sandbox lock until the command exits.

use anyhow::Result;
use std::{ffi::OsString, os::unix::process::ExitStatusExt};

use super::{
    launch_plan::LaunchPlan,
    mount_sequence::{self, HostSession, Identity},
    podman_service,
    step::Step,
};
use crate::{
    cli::Launch,
    command::{
        argv::Argv,
        hooks::{self, Event, Target},
        systemd_service,
    },
    store::{Sandbox, Store},
    utils::bwrap::Bwrap,
};

pub(super) fn run(store: Store, args: Launch, sandbox: Sandbox, plan: LaunchPlan) -> Result<()> {
    let session = HostSession::probe(args.runtime_dir, &plan, store.root())?;
    // The service lives exactly as long as this launch: it starts before the sandbox
    // and stops, with every container, once the program has exited.
    let service = plan
        .containers
        .then(|| podman_service::start(&sandbox))
        .transpose()?;
    let identity = Identity {
        dir: sandbox.path(),
        name: &args.name,
        containers_api: service.as_ref().map(podman_service::Service::api_dir),
    };
    let steps = mount_sequence::assemble(&plan, &session, &identity)?;
    let mut bwrap = Bwrap::new();
    for key in systemd_service::SERVICE_MANAGER_VARIABLES {
        bwrap.remove_env(key);
    }
    for step in steps {
        apply(&mut bwrap, &sandbox, step)?;
    }
    let argv = program(args.argv, plan.exec, args.shell);
    let hooks = plan.hooks;
    let target = Target::new(&store, args.name);
    let (status, post_launch) = {
        let (commands, target) = (hooks.post_launch, target.clone());
        // The hook runs alongside the program, which it must not delay.
        bwrap.run(argv, move |pid| {
            hooks::spawn(commands, target, Event::Launched { pid })
        })?
    };
    // Stop the containers before releasing the lock, so the next launch starts
    // a new service on storage that no one else uses.
    drop(service);
    // A notification failure must not skip the hooks or change the exit status.
    if let Err(error) = systemd_service::notify_hooks() {
        eprintln!("Warning: {error:#}");
    }
    // Let a hook call sbl on this sandbox, for example to merge its changes.
    drop(sandbox);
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

/// The command line wins over the saved exec, which wins over the user's shell.
fn program(argv: Vec<OsString>, exec: Option<Argv>, shell: OsString) -> Vec<OsString> {
    if !argv.is_empty() {
        return argv;
    }
    match exec {
        Some(exec) => exec.into_vec().into_iter().map(Into::into).collect(),
        None => vec![shell],
    }
}

/// The Bubblewrap adapter: the only place a step touches the host, by preparing
/// overlay layers or opening a file to copy.
pub(super) fn apply(bwrap: &mut Bwrap, sandbox: &Sandbox, step: Step) -> Result<()> {
    match step {
        Step::SetEnv { key, value } => bwrap.set_env(&key, value),
        Step::ProcAndDev => bwrap.proc_and_dev(),
        Step::Tmpfs { path, mode } => bwrap.tmpfs(&path, mode),
        Step::Bind { kind, src, dst } => bwrap.bind_to(kind, &src, &dst),
        Step::Dir(path) => bwrap.dir(&path),
        Step::Symlink { target, link } => bwrap.symlink(&target, &link),
        Step::CopyFile { src, dst, mode } => bwrap.copy_file(&src, &dst, mode)?,
        Step::Overlay { src, dst } => {
            // diff and merge resolve the upper tree against host paths.
            let (upper, work) = sandbox.prepare_layers(&src)?;
            bwrap.overlay(&src, &upper, &work, &dst);
        }
        Step::ReadOnlyData { data, dst } => bwrap.ro_bind_data(data.as_bytes(), &dst)?,
        Step::UnshareNetwork => bwrap.unshare_network(),
        Step::Chdir(path) => bwrap.chdir(&path),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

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
