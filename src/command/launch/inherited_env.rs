//! Choose the host environment variables that reach the sandbox.
//!
//! The sandbox starts from an empty environment. Only the variables listed here, and
//! the names a profile adds, pass from the caller: first through the systemd service
//! that runs the worker, then into Bubblewrap.

use anyhow::{Result, ensure};
use std::ffi::OsString;

use crate::command::systemd_service::SERVICE_MANAGER_VARIABLES;

/// Identity and shell, terminal and locale, the session's sockets and the Wayland
/// desktop. X11 is not shared with the sandbox, so its variables are left out.
const DEFAULTS: [&str; 17] = [
    "HOME",
    "USER",
    "LOGNAME",
    "SHELL",
    "PATH",
    "TERM",
    "COLORTERM",
    "LANG",
    "LANGUAGE",
    "XDG_RUNTIME_DIR",
    "DBUS_SESSION_BUS_ADDRESS",
    "SSH_AUTH_SOCK",
    "WAYLAND_DISPLAY",
    "XDG_SESSION_TYPE",
    "XDG_CURRENT_DESKTOP",
    "MOZ_ENABLE_WAYLAND",
    "LIBVA_DRIVER_NAME",
];

/// Locale categories, such as `LC_ALL` and `LC_TIME`.
const LOCALE_PREFIX: &str = "LC_";

/// The host variables the sandbox inherits, in the order given. `extra` holds the
/// names a profile adds to the defaults.
pub(super) fn select(
    host: impl IntoIterator<Item = (OsString, OsString)>,
    extra: &[String],
) -> Vec<(String, OsString)> {
    host.into_iter()
        .filter_map(|(name, value)| {
            let name = name.into_string().ok()?;
            inherited(&name, extra).then_some((name, value))
        })
        .collect()
}

/// Check a name a profile adds to the defaults. The worker's service passes it on, so
/// it must be a name `systemd-run` accepts, and not one the service manager sets for
/// the worker itself.
pub(super) fn check_name(name: &str) -> Result<()> {
    ensure!(
        valid_name(name),
        "invalid environment variable name {name:?}"
    );
    ensure!(
        !SERVICE_MANAGER_VARIABLES.contains(&name),
        "{name} is set by the service manager for each service and cannot be inherited"
    );
    Ok(())
}

fn inherited(name: &str, extra: &[String]) -> bool {
    DEFAULTS.contains(&name)
        || (name.starts_with(LOCALE_PREFIX) && valid_name(name))
        || extra.iter().any(|allowed| allowed == name)
}

/// `systemd-run` rejects any other name, which would fail the whole launch.
fn valid_name(name: &str) -> bool {
    name.bytes()
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == b'_')
        && name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::ffi::OsStringExt;

    fn host() -> Vec<(OsString, OsString)> {
        [
            ("HOME", "/home/ada"),
            ("WEZTERM_PANE", "3"),
            ("LC_TIME", "en_GB.UTF-8"),
            ("GOPATH", "/home/ada/go"),
            ("NOTIFY_SOCKET", "/run/user/1000/systemd/notify"),
            ("LC_BAD%%", "x"),
            ("SSH_AUTH_SOCK", "/run/user/1000/agent"),
        ]
        .map(|(name, value)| (name.into(), value.into()))
        .into_iter()
        .chain([(OsString::from_vec(vec![0xff]), "x".into())])
        .collect()
    }

    fn names(selected: &[(String, OsString)]) -> Vec<&str> {
        selected.iter().map(|(name, _)| name.as_str()).collect()
    }

    #[test]
    fn only_default_locale_and_profile_names_are_inherited() {
        assert_eq!(
            names(&select(host(), &[])),
            ["HOME", "LC_TIME", "SSH_AUTH_SOCK"]
        );
        let selected = select(host(), &["GOPATH".into()]);
        assert_eq!(
            names(&selected),
            ["HOME", "LC_TIME", "GOPATH", "SSH_AUTH_SOCK"]
        );
        assert_eq!(selected[2].1, "/home/ada/go");
    }

    #[test]
    fn profiles_cannot_add_invalid_names_or_service_manager_variables() {
        for name in ["GOPATH", "_private", "EDITOR2"] {
            assert!(check_name(name).is_ok(), "{name}");
        }
        for name in [
            "",
            "1BAD",
            "BAD-NAME",
            "BASH_FUNC_f%%",
            "NOTIFY_SOCKET",
            "INVOCATION_ID",
        ] {
            assert!(check_name(name).is_err(), "{name}");
        }
    }

    #[test]
    fn defaults_leave_out_x11() {
        assert!(!DEFAULTS.contains(&"DISPLAY") && !DEFAULTS.contains(&"XAUTHORITY"));
    }
}
