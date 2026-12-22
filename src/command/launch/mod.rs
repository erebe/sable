//! Launch a new or existing sandbox.

mod config;
mod extra;
mod launch_plan;
mod layout_file;
mod mount_sequence;
mod picker;
mod podman_service;
mod profile;
mod run;
mod service;

pub use config::{load as load_config, load_file as load_config_file, replace as replace_config};
pub use extra::{append as append_mount, validate as validate_mounts};
pub use launch_plan::LaunchPlan;
pub use mount_sequence::{Step, entry_step};
pub use profile::{Mappings, Mount, Sources};

use anyhow::{Result, ensure};
use std::path::{Component, Path};

use crate::{
    cli::Launch,
    command::hooks::Hooks,
    store::{Sandbox, Store},
};

pub(super) fn run(store: Store, args: Launch) -> Result<()> {
    let (sandbox, plan) = LaunchPlan::prepare_sandbox(&store, &args)?;
    if args.detach {
        service::start(&store, args, sandbox, plan)
    } else {
        run::run(store, args, sandbox, plan)
    }
}

/// Hooks saved in the sandbox's config, read before `sbl rm` deletes it.
pub(super) fn saved_hooks(sandbox: &Sandbox) -> Result<Hooks> {
    config::load_hooks(sandbox)
}

/// Delete the images and volumes of the sandbox's Podman service, if it ever ran.
pub(super) fn remove_containers(sandbox: &Sandbox) -> Result<()> {
    podman_service::remove_storage(sandbox)
}

/// The Podman service shares the host network, so a sandbox without network could
/// not reach the ports its containers publish.
fn validate_containers(containers: bool, no_net: bool) -> Result<()> {
    ensure!(
        !(containers && no_net),
        "containers and no_net cannot both be set: the sandbox could not reach its containers"
    );
    Ok(())
}

fn validate_path(field: &str, path: &Path) -> Result<()> {
    ensure!(
        path.is_absolute() && !path.components().any(|c| c == Component::ParentDir),
        "{field} must be an absolute path without '..': {}",
        path.display()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn containers_need_the_network() {
        assert!(validate_containers(true, true).is_err());
        for (containers, no_net) in [(true, false), (false, true), (false, false)] {
            assert!(validate_containers(containers, no_net).is_ok());
        }
    }
}
