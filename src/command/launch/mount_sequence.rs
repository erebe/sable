//! Order everything Bubblewrap sets up for one launch, from the saved plan and the
//! current host session.

use anyhow::Result;
use std::path::{self, Path, PathBuf};

use super::launch_plan::LaunchPlan;
use crate::utils::{dns_resolver, gpu, mounts::Layout, ssh_config, xdg_runtime_dir};

/// What the current host session offers to this launch. Probed once, before
/// anything is mounted, so the order of the launch does not depend on the host.
pub(super) struct HostSession {
    /// Runtime sockets, and SSH client drop-ins when the sandbox root is the host's.
    pub layout: Layout,
    /// GPU device nodes, missing from Bubblewrap's private /dev.
    pub gpu: Option<PathBuf>,
    /// The systemd-resolved runtime directory, hidden by the private /run.
    pub dns: Option<PathBuf>,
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
            cwd,
        })
    }
}
