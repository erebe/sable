//! Identify a particular launch, not just a reusable systemd unit name.

use super::{Scope, unit};
use crate::store::Store;
use anyhow::{Context, Result, bail, ensure};
use std::{fs, os::unix::fs::MetadataExt, process::Command};

pub(super) const HOOKS: &str = "Sable: hooks";

/// The unit name is shared by all stores under one service manager. Keep the identity
/// machine-readable and independent of how systemctl escapes arbitrary paths.
fn store_id(store: &Store) -> Result<String> {
    let meta = fs::metadata(store.root())
        .with_context(|| format!("identifying store {}", store.root().display()))?;
    Ok(format!("{}:{}", meta.dev(), meta.ino()))
}

/// The caller knows this tag before systemd has assigned an invocation ID.
pub(in crate::command) fn description(store: &Store, detached: bool) -> Result<String> {
    let mode = if detached { "detached" } else { "foreground" };
    let uuid =
        fs::read_to_string("/proc/sys/kernel/random/uuid").context("allocating launch ID")?;
    Ok(format!(
        "Sable {} {mode} {}",
        store_id(store)?,
        uuid.trim().replace('-', "")
    ))
}

#[derive(Debug)]
pub(in crate::command) struct Service {
    pub description: String,
    pub invocation: String,
    pub main_pid: u32,
    pub detached: bool,
    pub stopping: bool,
    pub hooks: bool,
}

/// Do not interpret an unavailable manager, a foreign unit or a partial reply as
/// absence. In particular, a hook can be running without holding the store lock.
pub(in crate::command) fn lookup(store: &Store, name: &str) -> Result<Option<Service>> {
    let unit = unit(name);
    let scope = Scope::current();
    let output = Command::new("systemctl")
        .args([
            scope.flag(),
            "show",
            "--all",
            "--property=LoadState,ActiveState,Description,InvocationID,MainPID,StatusText",
            &unit,
        ])
        .output()
        .context("querying the systemd service manager with systemctl")?;
    let text = std::str::from_utf8(&output.stdout).context("reading systemctl show output")?;
    if (output.status.success() || output.status.code() == Some(4))
        && text.lines().any(|line| line == "LoadState=not-found")
    {
        return Ok(None);
    }
    ensure!(
        output.status.success(),
        "systemctl failed querying {unit} ({}): {}",
        scope.requirement(),
        String::from_utf8_lossy(&output.stderr).trim()
    );
    parse(text, &store_id(store)?).with_context(|| format!("identifying {unit}"))
}

fn parse(text: &str, store: &str) -> Result<Option<Service>> {
    let property = |key| {
        text.lines()
            .filter_map(|line| line.split_once('='))
            .find_map(|(k, v)| (k == key).then_some(v))
            .with_context(|| format!("missing systemd property {key}"))
    };
    ensure!(
        property("LoadState")? == "loaded",
        "unexpected unit load state"
    );
    let description = property("Description")?;
    let mut fields = description.split(' ');
    let (Some("Sable"), Some(owner), Some(mode), Some(tag), None) = (
        fields.next(),
        fields.next(),
        fields.next(),
        fields.next(),
        fields.next(),
    ) else {
        bail!("not a managed Sable unit");
    };
    ensure!(owner == store, "unit belongs to a different sandbox store");
    ensure!(valid_id(tag), "invalid Sable launch ID");
    let detached = match mode {
        "foreground" => false,
        "detached" => true,
        _ => bail!("unknown Sable launch mode"),
    };
    let stopping = match property("ActiveState")? {
        "inactive" | "failed" => return Ok(None),
        "activating" | "active" | "reloading" => false,
        "deactivating" => true,
        state => bail!("unexpected unit state {state}"),
    };
    let invocation = property("InvocationID")?;
    ensure!(valid_id(invocation), "invalid systemd invocation ID");
    Ok(Some(Service {
        description: description.into(),
        invocation: invocation.into(),
        main_pid: property("MainPID")?
            .parse()
            .context("reading unit main PID")?,
        detached,
        stopping,
        hooks: property("StatusText")? == HOOKS,
    }))
}

fn valid_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_matching_store_and_known_unit_are_controllable() -> Result<()> {
        let reply = "LoadState=loaded\nMainPID=21\nActiveState=deactivating\nStatusText=Sable: hooks\n\
            Description=Sable 5:77 foreground 12345678123456781234567812345678\n\
            InvocationID=01234567012345670123456701234567\n";
        let service = parse(reply, "5:77")?.unwrap();
        assert!(service.hooks && service.stopping && !service.detached);
        assert_eq!(service.main_pid, 21);
        assert!(parse(reply, "5:78").is_err());
        assert!(parse(&reply.replace("Sable 5", "Other 5"), "5:77").is_err());
        assert!(parse(&reply.replace("InvocationID=", "Missing="), "5:77").is_err());
        assert!(parse("", "5:77").is_err());
        Ok(())
    }
}
