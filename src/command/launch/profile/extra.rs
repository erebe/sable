//! Parse the ordered layout.extra entries and normalize explicit paths.

use anyhow::{Result, ensure};
use serde::Deserialize;
use std::path::{Path, PathBuf};

use super::{paths, sandbox_name};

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

    /// Replace the sandbox name placeholder in every path of this mount. Returns the
    /// directory sources that held it: they are per-sandbox folders that a new
    /// sandbox creates. File sources and picker roots must already exist.
    pub(super) fn name_sandbox(&mut self, name: &str) -> Vec<PathBuf> {
        let substitute_all = |paths: &mut [PathBuf]| {
            for path in paths {
                sandbox_name::substitute(path, name);
            }
        };
        match self {
            Self::Tmpfs { dst } => substitute_all(dst),
            Self::File(mappings) => {
                mappings.name_sandbox(name);
            }
            Self::Overlay(sources) | Self::Bind(sources) | Self::RoBind(sources) => match sources {
                Sources::Paths(mappings) => return mappings.name_sandbox(name),
                Sources::User { user, dst } => {
                    substitute_all(user);
                    substitute_all(dst.as_mut_slice());
                }
                Sources::Xdg { .. } => {}
            },
        }
        Vec::new()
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

    /// Substitute the sandbox name in `src` and `dst`, returning the sources that held it.
    fn name_sandbox(&mut self, name: &str) -> Vec<PathBuf> {
        for dst in self.dst.iter_mut().flatten() {
            sandbox_name::substitute(dst, name);
        }
        self.src
            .iter_mut()
            .filter_map(|src| sandbox_name::substitute(src, name).then(|| src.clone()))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn named(yaml: &str) -> Result<(Mount, Vec<PathBuf>)> {
        let mut mount: Mount = serde_saphyr::from_str(yaml)?;
        let created = mount.name_sandbox("dev-1");
        Ok((mount, created))
    }

    #[test]
    fn only_directory_sources_with_the_placeholder_are_created() -> Result<()> {
        for kind in ["bind", "ro-bind", "overlay"] {
            let (mount, created) = named(&format!(
                "{{type: {kind}, src: ['/c/${{SANDBOX_NAME}}', /fixed], \
                 dst: ['/d/${{SANDBOX_NAME}}', /e]}}"
            ))?;
            assert_eq!(created, [PathBuf::from("/c/dev-1")], "{kind}");
            let (Mount::Bind(Sources::Paths(mappings))
            | Mount::RoBind(Sources::Paths(mappings))
            | Mount::Overlay(Sources::Paths(mappings))) = mount
            else {
                panic!("{kind} has path sources");
            };
            assert_eq!(mappings.src, [PathBuf::from("/c/dev-1"), "/fixed".into()]);
            assert_eq!(
                mappings.dst.unwrap(),
                [PathBuf::from("/d/dev-1"), "/e".into()]
            );
        }
        Ok(())
    }

    #[test]
    fn files_pickers_and_tmpfs_are_substituted_but_never_created() -> Result<()> {
        let (Mount::File(file), created) = named("{type: file, src: '/f/${SANDBOX_NAME}'}")? else {
            panic!("file mount");
        };
        assert!(created.is_empty());
        assert_eq!(file.src, [PathBuf::from("/f/dev-1")]);

        let (Mount::Bind(Sources::User { user, dst }), created) =
            named("{type: bind, user: '/u/${SANDBOX_NAME}', dst: '/d/${SANDBOX_NAME}'}")?
        else {
            panic!("picker mount");
        };
        assert!(created.is_empty());
        assert_eq!(user, [PathBuf::from("/u/dev-1")]);
        assert_eq!(dst, Some("/d/dev-1".into()));

        let (Mount::Tmpfs { dst }, created) = named("{type: tmpfs, dst: '/t/${SANDBOX_NAME}'}")?
        else {
            panic!("tmpfs mount");
        };
        assert!(created.is_empty());
        assert_eq!(dst, [PathBuf::from("/t/dev-1")]);
        Ok(())
    }
}
