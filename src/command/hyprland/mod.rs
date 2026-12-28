//! `sbl hyprland`: keep each sandbox's windows on a Hyprland workspace of its own.
//!
//! Sandboxes share the host's Wayland socket, so Hyprland treats their windows like
//! any other client's. This router watches windows as they open and moves those whose
//! process runs in a sandbox's service to the workspace `sbx-NAME`.

mod ipc;

use super::systemd_service;
use anyhow::{Context, Result, bail};
use ipc::{Hyprland, WindowAddress};
use std::{fs, io::ErrorKind};

/// Route windows until Hyprland exits.
pub(super) fn run() -> Result<()> {
    let hyprland = Hyprland::from_env()?;
    for window in hyprland.opened_windows()? {
        // A window that cannot be routed must not stop the router for the others.
        if let Err(error) = route(&hyprland, &window?) {
            eprintln!("Warning: {error:#}");
        }
    }
    bail!("Hyprland closed its event socket")
}

fn route(hyprland: &Hyprland, window: &WindowAddress) -> Result<()> {
    let Some(pid) = hyprland.window_pid(window)? else {
        return Ok(());
    };
    let Some(sandbox) = sandbox_of(pid)? else {
        return Ok(());
    };
    hyprland.move_window_silently(window, &workspace(&sandbox))
}

/// The sandbox a process runs in, or `None` for host processes and processes that
/// have already exited.
fn sandbox_of(pid: u32) -> Result<Option<String>> {
    let path = format!("/proc/{pid}/cgroup");
    match fs::read_to_string(&path) {
        Ok(cgroup) => Ok(systemd_service::sandbox_in_cgroup(&cgroup).map(str::to_owned)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("reading {path}")),
    }
}

/// Unit names cannot hold a comma, so the name cannot spill into the dispatcher's
/// next argument.
fn workspace(sandbox: &str) -> String {
    format!("sbx-{sandbox}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_sandbox_gets_a_prefixed_workspace() {
        assert_eq!(workspace("my.box-1_a"), "sbx-my.box-1_a");
    }
}
