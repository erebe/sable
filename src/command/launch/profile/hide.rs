//! Resolve the host paths excluded by layout.hide.

use serde::Deserialize;
use std::path::PathBuf;

use super::paths;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::command::launch) struct Hide {
    #[serde(deserialize_with = "paths::deserialize")]
    pub src: Vec<PathBuf>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Result;

    #[test]
    fn hide_accepts_one_or_many_paths_without_extra_mounts() -> Result<()> {
        for (src, expected) in [
            ("/boot", vec![PathBuf::from("/boot")]),
            (
                "[/boot, /mnt]",
                vec![PathBuf::from("/boot"), PathBuf::from("/mnt")],
            ),
        ] {
            let hide: Hide = serde_saphyr::from_str(&format!("src: {src}"))?;
            assert_eq!(hide.src, expected);
        }
        Ok(())
    }
}
