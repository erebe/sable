//! Report what each sandbox is doing, for the table and its key actions.

use crate::{command::systemd_service::lookup, store::Store};
use anyhow::Result;

/// The runtime lock alone does not distinguish a launch from a merge or removal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum State {
    Stopped,
    Running,
    Detached,
    Stopping,
    Busy,
}

impl State {
    pub(super) fn of(store: &Store, name: &str) -> Result<Self> {
        Ok(match lookup(store, name)? {
            Some(service) if service.stopping || service.hooks => Self::Stopping,
            Some(service) if service.detached => Self::Detached,
            Some(_) => Self::Running,
            None if store.is_running(name)? => Self::Busy,
            None => Self::Stopped,
        })
    }

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Stopped => "stopped",
            Self::Running => "running",
            Self::Detached => "detached",
            Self::Stopping => "stopping",
            Self::Busy => "busy",
        }
    }
}
