//! Parse the ordered layout.extra entries and normalize explicit paths.

use anyhow::{Result, ensure};
use serde::Deserialize;
use std::path::{Path, PathBuf};

use super::paths;

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case", deny_unknown_fields)]
pub(in crate::command) enum Mount {
    Tmpfs {
        #[serde(alias = "src", deserialize_with = "paths::deserialize")]
        dst: Vec<PathBuf>,
    },
    Overlay(Sources),
    Bind(Sources),
    RoBind(Sources),
    File(Mappings),
}

#[derive(Deserialize)]
#[serde(
    untagged,
    deny_unknown_fields,
    expecting = "src or user with an optional dst, or xdg with a list of programs"
)]
pub(in crate::command) enum Sources {
    Paths(Mappings),
    Xdg {
        xdg: Vec<String>,
    },
    User {
        #[serde(deserialize_with = "paths::deserialize")]
        user: Vec<PathBuf>,
        dst: Option<PathBuf>,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::command) struct Mappings {
    #[serde(deserialize_with = "paths::deserialize")]
    pub src: Vec<PathBuf>,
    #[serde(default, deserialize_with = "paths::optional")]
    pub dst: Option<Vec<PathBuf>>,
}

impl Mount {
    pub(super) fn normalize(&mut self, home: Option<&Path>) -> Result<()> {
        match self {
            Self::Tmpfs { dst } => paths::normalize("dst", dst, home),
            Self::File(mappings) => mappings.normalize(home),
            Self::Overlay(sources) | Self::Bind(sources) | Self::RoBind(sources) => match sources {
                Sources::Paths(mappings) => mappings.normalize(home),
                Sources::User { user, dst } => {
                    paths::normalize("user", user, home)?;
                    if let Some(dst) = dst {
                        paths::resolve_path("dst", dst, home)?;
                    }
                    Ok(())
                }
                Sources::Xdg { .. } => Ok(()),
            },
        }
    }
}

impl Mappings {
    fn normalize(&mut self, home: Option<&Path>) -> Result<()> {
        paths::normalize("src", &mut self.src, home)?;
        if let Some(dst) = &mut self.dst {
            paths::normalize("dst", dst, home)?;
            ensure!(
                self.src.len() == dst.len(),
                "src and dst must have the same number of paths (got {} and {})",
                self.src.len(),
                dst.len()
            );
        }
        Ok(())
    }
}
