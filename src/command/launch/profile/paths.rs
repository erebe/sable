//! Parse nonempty path lists and expand a leading home component.

use anyhow::Result;
use serde::{Deserialize, Deserializer, de::Error};
use std::path::{Path, PathBuf};

use super::super::validate_path;

#[derive(Deserialize)]
#[serde(
    untagged,
    expecting = "a path or a list of paths (quote \"~\" for the home directory)"
)]
enum Paths {
    One(PathBuf),
    Many(Vec<PathBuf>),
}

impl Paths {
    fn into_vec<E: Error>(self) -> Result<Vec<PathBuf>, E> {
        match self {
            Self::One(path) => Ok(vec![path]),
            Self::Many(paths) if paths.is_empty() => Err(E::custom("expected at least one path")),
            Self::Many(paths) => Ok(paths),
        }
    }
}

pub(super) fn deserialize<'de, D: Deserializer<'de>>(de: D) -> Result<Vec<PathBuf>, D::Error> {
    Paths::deserialize(de)?.into_vec()
}

pub(super) fn optional<'de, D: Deserializer<'de>>(de: D) -> Result<Option<Vec<PathBuf>>, D::Error> {
    Option::<Paths>::deserialize(de)?
        .map(Paths::into_vec)
        .transpose()
}

pub(super) fn normalize(field: &str, paths: &mut [PathBuf], home: Option<&Path>) -> Result<()> {
    for path in paths {
        resolve_path(field, path, home)?;
    }
    Ok(())
}

// Match a complete leading component so ~name and embedded tildes stay literal.
pub(super) fn resolve_path(field: &str, path: &mut PathBuf, home: Option<&Path>) -> Result<()> {
    if let Some(home) = home
        && let Ok(rest) = path.strip_prefix("~")
    {
        *path = if rest.as_os_str().is_empty() {
            home.to_owned()
        } else {
            home.join(rest)
        };
    }
    validate_path(field, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_leading_tilde_component_expands() -> Result<()> {
        let home = Some(Path::new("/home/test"));
        let mut path = PathBuf::from("~/folder/~/file");
        resolve_path("src", &mut path, home)?;
        assert_eq!(path, Path::new("/home/test/folder/~/file"));
        for invalid in ["relative", "~user/file", "~/../outside", "./~/file"] {
            assert!(resolve_path("dst", &mut PathBuf::from(invalid), home).is_err());
        }
        assert!(resolve_path("src", &mut PathBuf::from("~/file"), None).is_err());
        Ok(())
    }
}
