//! Deserialize layout settings and normalize their paths.

use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::path::Path;

use super::{auto::AutoMount, extra::Mount, hide::Hide, paths};

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::command::launch) struct ProfileLayout {
    #[serde(default)]
    pub auto: AutoMount,
    pub hide: Option<Hide>,
    #[serde(default)]
    pub extra: Vec<Mount>,
}

impl ProfileLayout {
    pub(super) fn normalize(&mut self, home: Option<&Path>) -> Result<()> {
        let root = &mut self.auto.root;
        paths::resolve_path("layout.auto.root", root, home)?;
        *root = root
            .canonicalize()
            .with_context(|| format!("opening layout.auto.root {}", root.display()))?;
        ensure!(
            root.is_dir(),
            "layout.auto.root must be a directory: {}",
            root.display()
        );

        normalize_explicit(self.hide.as_mut(), &mut self.extra, home)
    }
}

/// Normalize the `layout` fields that partials share with full profiles.
pub(super) fn normalize_explicit(
    hide: Option<&mut Hide>,
    extra: &mut [Mount],
    home: Option<&Path>,
) -> Result<()> {
    if let Some(hide) = hide {
        paths::normalize("layout.hide.src", &mut hide.src, None)?;
    }
    for (index, mount) in extra.iter_mut().enumerate() {
        mount
            .normalize(home)
            .with_context(|| format!("layout.extra[{index}]"))?;
    }
    Ok(())
}
