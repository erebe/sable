//! Deserialize environment assignments from a profile.

use anyhow::{Result, ensure};
use serde::Deserialize;
use std::collections::BTreeMap;

#[derive(Default, Deserialize)]
#[serde(try_from = "BTreeMap<String, String>")]
pub(in crate::command::launch) struct EnvVariables(pub BTreeMap<String, String>);

impl TryFrom<BTreeMap<String, String>> for EnvVariables {
    type Error = anyhow::Error;

    fn try_from(env: BTreeMap<String, String>) -> Result<Self> {
        for (key, value) in &env {
            ensure!(
                !key.is_empty() && !key.contains(char::is_whitespace) && !key.contains(['=', '\0']),
                "invalid environment variable name {key:?}"
            );
            ensure!(!value.contains('\0'), "env.{key} contains a NUL byte");
        }
        Ok(Self(env))
    }
}
