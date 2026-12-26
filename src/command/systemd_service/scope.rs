//! Choose the service manager that owns the caller's sandbox units.

use rustix::process::getuid;

/// Root has no user manager under `sudo`: no `user@0.service`, and sudo drops
/// `XDG_RUNTIME_DIR`. The system manager is root's own, so its launches go there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Scope {
    User,
    System,
}

impl Scope {
    pub(super) fn current() -> Self {
        if getuid().is_root() {
            Self::System
        } else {
            Self::User
        }
    }

    /// The option that selects this manager in systemctl, systemd-run and journalctl.
    pub(super) fn flag(self) -> &'static str {
        match self {
            Self::User => "--user",
            Self::System => "--system",
        }
    }

    /// What must be running when the manager cannot be reached.
    pub(super) fn requirement(self) -> &'static str {
        match self {
            Self::User => "a systemd user session is required",
            Self::System => "the systemd system manager is required",
        }
    }
}
