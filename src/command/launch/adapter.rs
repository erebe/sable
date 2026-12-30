//! The Bubblewrap adapter: the only place a launch step touches the host.

use anyhow::Result;

use super::step::Step;
use crate::{store::Sandbox, utils::bwrap::Bwrap};

/// Apply the steps in order, stopping at the first one that fails. The caller sets up
/// the builder's environment and namespaces, which differ between sandboxes.
pub(super) fn apply_steps(bwrap: &mut Bwrap, sandbox: &Sandbox, steps: Vec<Step>) -> Result<()> {
    for step in steps {
        apply(bwrap, sandbox, step)?;
    }
    Ok(())
}

/// Keep the prepared runtime directory and open files with the Bubblewrap command.
fn apply(bwrap: &mut Bwrap, sandbox: &Sandbox, step: Step) -> Result<()> {
    match step {
        Step::SetEnv { key, value } => bwrap.set_env(&key, value),
        Step::ProcAndDev => bwrap.proc_and_dev(),
        Step::Tmpfs { path, mode } => bwrap.tmpfs(&path, mode),
        Step::PrivateRuntime { path, owner } => bwrap.private_runtime(&path, owner)?,
        Step::Bind { kind, src, dst } => bwrap.bind_to(kind, &src, &dst),
        Step::Dir { path, mode } => bwrap.dir(&path, mode),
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
