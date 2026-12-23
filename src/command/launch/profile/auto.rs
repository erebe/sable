//! Parse layout.auto and supply its defaults.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::command::launch) struct AutoMount {
    pub r#type: AutoMode,
    #[serde(default = "default_root")]
    pub root: PathBuf,
}

impl Default for AutoMount {
    fn default() -> Self {
        Self {
            r#type: AutoMode::Overlay,
            root: default_root(),
        }
    }
}

fn default_root() -> PathBuf {
    "/".into()
}

// Serialized for `sbl profile check`, with the names a profile uses.
#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(in crate::command::launch) enum AutoMode {
    Overlay,
    RoBind,
    Bind,
}

#[cfg(test)]
mod tests {
    use super::super::layout::ProfileLayout;
    use super::*;
    use anyhow::Result;
    use std::path::Path;

    #[test]
    fn canonicalizes_explicit_root_after_home_expansion() -> Result<()> {
        let home = tempfile::tempdir()?;
        let target = home.path().join("target");
        std::fs::create_dir(&target)?;
        std::os::unix::fs::symlink("target", home.path().join("rootfs"))?;
        let mut layout: ProfileLayout =
            serde_saphyr::from_str("{auto: {type: overlay, root: ~/rootfs}}")?;
        layout.normalize(Some(home.path()))?;
        assert_eq!(layout.auto.root, target.canonicalize()?);
        assert!(matches!(layout.auto.r#type, AutoMode::Overlay));
        Ok(())
    }

    #[test]
    fn normalization_rejects_missing_roots_and_regular_files() -> Result<()> {
        let home = tempfile::tempdir()?;
        std::fs::write(home.path().join("file"), "")?;
        for name in ["missing", "file"] {
            let mut layout = ProfileLayout::default();
            layout.auto.root = home.path().join(name);
            let error = layout.normalize(None).unwrap_err();
            assert!(error.to_string().contains("layout.auto.root"), "{error}");
        }
        Ok(())
    }

    #[test]
    fn omitted_auto_defaults_to_overlay_at_root() -> Result<()> {
        let layout: ProfileLayout = serde_saphyr::from_str("{}")?;
        assert_eq!(layout.auto.root, Path::new("/"));
        assert!(matches!(layout.auto.r#type, AutoMode::Overlay));
        Ok(())
    }
}
