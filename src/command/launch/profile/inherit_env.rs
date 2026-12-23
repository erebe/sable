//! Deserialize the host variables a profile passes to the sandbox besides the defaults.

use anyhow::{Result, anyhow};
use serde::Deserialize;

use crate::command::launch::inherited_env;

#[derive(Default, Deserialize)]
#[serde(try_from = "Vec<String>")]
pub(in crate::command::launch) struct InheritEnv(pub Vec<String>);

impl TryFrom<Vec<String>> for InheritEnv {
    type Error = anyhow::Error;

    fn try_from(names: Vec<String>) -> Result<Self> {
        for name in &names {
            // serde shows only the top message, so keep the field name in it.
            inherited_env::check_name(name).map_err(|error| anyhow!("inherit_env: {error}"))?;
        }
        Ok(Self(names))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_checked_while_parsing() -> Result<()> {
        let parsed: InheritEnv = serde_saphyr::from_str("[GOPATH, EDITOR]")?;
        assert_eq!(parsed.0, ["GOPATH", "EDITOR"]);
        for invalid in ["[NOTIFY_SOCKET]", "[BAD-NAME]", "GOPATH"] {
            assert!(
                serde_saphyr::from_str::<InheritEnv>(invalid).is_err(),
                "{invalid}"
            );
        }
        let error = serde_saphyr::from_str::<InheritEnv>("[INVOCATION_ID]")
            .err()
            .map(|error| error.to_string())
            .unwrap_or_default();
        assert!(error.contains("inherit_env"), "{error}");
        Ok(())
    }
}
