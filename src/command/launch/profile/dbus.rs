//! Deserialize whether a profile shares the host's session bus.

use serde::Deserialize;

/// Off unless a profile asks for it, because a program that reaches the session bus
/// can have the host's systemd run commands outside the sandbox.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::command::launch) struct Dbus {
    #[serde(default)]
    pub enabled: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Result;

    #[test]
    fn the_bus_is_shared_only_when_enabled() -> Result<()> {
        for (yaml, enabled) in [
            ("{}", false),
            ("enabled: false", false),
            ("enabled: true", true),
        ] {
            let dbus: Dbus = serde_saphyr::from_str(yaml)?;
            assert_eq!(dbus.enabled, enabled, "{yaml}");
        }
        assert!(!Dbus::default().enabled);
        for invalid in ["true", "[]", "enabled: maybe", "enable: true"] {
            assert!(
                serde_saphyr::from_str::<Dbus>(invalid).is_err(),
                "{invalid}"
            );
        }
        Ok(())
    }
}
