//! Run the assembled launch steps, holding the sandbox lock until the command exits.

use anyhow::Result;
use std::os::unix::process::ExitStatusExt;

use super::{
    launch_plan::LaunchPlan,
    mount_sequence::{self, HostSession, Identity, Step},
};
use crate::{
    cli::Launch,
    command::hooks::{self, Event, Target},
    store::{Sandbox, Store},
    utils::bwrap::Bwrap,
};

pub fn run(store: Store, args: Launch) -> Result<()> {
    let (sandbox, plan) = LaunchPlan::prepare_sandbox(&store, &args)?;
    let session = HostSession::probe(args.runtime_dir, &plan, &store.root)?;
    let identity = Identity {
        dir: sandbox.path(),
        name: &args.name,
    };
    let steps = mount_sequence::assemble(&plan, &session, &identity)?;
    let mut bwrap = Bwrap::new();
    for step in steps {
        apply(&mut bwrap, &sandbox, step)?;
    }
    let argv = mount_sequence::program(args.argv, plan.exec, args.shell);
    let hooks = plan.hooks;
    let target = Target::new(&store, args.name);
    let (status, post_launch) = {
        let (commands, target) = (hooks.post_launch, target.clone());
        // The hook runs alongside the program, which it must not delay.
        bwrap.run(argv, move |pid| {
            hooks::spawn(commands, target, Event::Launched { pid })
        })?
    };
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

/// The Bubblewrap adapter: the only place a step touches the host, by preparing
/// overlay layers or opening a file to copy.
fn apply(bwrap: &mut Bwrap, sandbox: &Sandbox, step: Step) -> Result<()> {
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
