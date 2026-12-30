//! Select and resolve the launch profile for a new sandbox.

mod auto;
mod dbus;
mod env;
mod exec;
mod extra;
mod hide;
mod hooks;
mod import;
mod inherit_env;
mod layout;
mod paths;
mod sandbox_name;

use anyhow::{Context, Result, bail};
use regex::Regex;
use serde::{Deserialize, de::DeserializeOwned};
use std::{
    fs,
    io::BufReader,
    path::{Path, PathBuf},
};

use crate::cli::UserDirs;
pub(super) use auto::{AutoMode, AutoMount};
use dbus::Dbus;
use env::EnvVariables;
use exec::Exec;
pub(in crate::command) use extra::{Mappings, Mount, Sources};
pub(super) use hooks::Hooks;
pub(super) use import::{Composition, ImportName, Origin};
pub(super) use inherit_env::InheritEnv;
pub(super) use layout::ProfileLayout;

#[derive(Deserialize)]
struct ProfileForSelect {
    #[serde(with = "serde_regex")]
    match_name: Regex,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Profile {
    // ProfileForSelect handles matching. Explicit profiles must still supply a valid regex.
    #[serde(rename = "match_name", with = "serde_regex")]
    _match_name: Regex,
    /// Partials whose fields apply before this profile's own. Empty once resolved.
    #[serde(default)]
    import: Vec<ImportName>,
    #[serde(default)]
    pub no_net: bool,
    #[serde(default)]
    pub dbus: Dbus,
    /// Describe the mounts in `$SANDBOX_LAYOUT` for the program inside.
    #[serde(default)]
    pub expose_layout: bool,
    /// Run a private Podman service for the sandbox and share its API socket.
    #[serde(default)]
    pub containers: bool,
    #[serde(default)]
    pub env: EnvVariables,
    /// Host variables the sandbox inherits besides the defaults.
    #[serde(default)]
    pub inherit_env: InheritEnv,
    /// Sandbox directory to start in instead of the translated host working directory.
    #[serde(default)]
    pub ch_dir: Option<PathBuf>,
    /// Program to run when the command line names none.
    #[serde(default)]
    pub exec: Option<Exec>,
    #[serde(default)]
    pub layout: ProfileLayout,
    /// Host commands to run after the sandbox launches, stops or is removed.
    #[serde(default)]
    pub hooks: Hooks,
}

impl Default for Profile {
    fn default() -> Self {
        Self {
            _match_name: Regex::new(".*").expect("valid catch-all regex"),
            import: Vec::new(),
            no_net: false,
            dbus: Dbus::default(),
            expose_layout: false,
            containers: false,
            env: EnvVariables::default(),
            inherit_env: InheritEnv::default(),
            ch_dir: None,
            exec: None,
            layout: ProfileLayout::default(),
            hooks: Hooks::default(),
        }
    }
}

impl Profile {
    /// Replace the sandbox name placeholder in the explicit mounts, partials' included.
    /// Returns the per-sandbox source directories that a new sandbox creates.
    fn name_sandbox(&mut self, name: &str) -> Vec<PathBuf> {
        self.layout
            .extra
            .iter_mut()
            .flat_map(|mount| mount.name_sandbox(name))
            .collect()
    }
}

/// Return the profile a new sandbox called `name` gets, with its filename for
/// diagnostics: the `requested` one, or else the first whose `match_name` matches.
pub(super) fn resolve(
    name: &str,
    requested: Option<&Path>,
    dirs: &UserDirs,
) -> Result<Option<Resolved>> {
    Ok(inspect(name, requested, dirs)?.selected)
}

/// The outcome of profile selection for a sandbox name, as `sbl profile check` shows it.
pub(super) struct Inspection {
    /// `None` when no profile matches, so the defaults apply.
    pub selected: Option<Resolved>,
    /// Candidates the scan could not read before reaching its match.
    pub skipped: Vec<Skipped>,
}

/// A selected profile with its imports merged and the sandbox name substituted.
pub(super) struct Resolved {
    pub file: PathBuf,
    pub profile: Profile,
    pub composition: Composition,
    /// Sources named after the sandbox, created with a new sandbox if missing.
    pub created_dirs: Vec<PathBuf>,
}

/// A profile file the scan passed over because it could not read its `match_name`.
pub(in crate::command) struct Skipped {
    pub file: PathBuf,
    pub error: anyhow::Error,
}

/// Select and resolve the profile like [`resolve`], and report what the scan
/// skipped and how imports were merged.
pub(super) fn inspect(name: &str, requested: Option<&Path>, dirs: &UserDirs) -> Result<Inspection> {
    let Selection { file, skipped } = select(name, requested, dirs.profile_dir().as_deref())?;
    let selected = file
        .map(|file| resolve_file(file, name, dirs))
        .transpose()?;
    Ok(Inspection { selected, skipped })
}

/// Read and resolve the profile in `file` for a sandbox called `name`, whatever
/// its `match_name`.
pub(super) fn resolve_file(file: PathBuf, name: &str, dirs: &UserDirs) -> Result<Resolved> {
    let mut profile: Profile = read(&file)?;
    let composition = prepare(
        &mut profile,
        dirs.home.as_deref(),
        dirs.profile_dir().as_deref(),
    )
    .with_context(|| format!("resolving profile {}", file.display()))?;
    let created_dirs = profile.name_sandbox(name);
    Ok(Resolved {
        file,
        profile,
        composition,
        created_dirs,
    })
}

/// Resolve the partial in `file` on its own for a sandbox called `name`, as a
/// default profile that imports only it, so a partial no profile imports yet can
/// still be checked.
pub(super) fn resolve_partial(file: PathBuf, name: &str, dirs: &UserDirs) -> Result<Resolved> {
    let stem = file.file_stem().unwrap_or_default().to_string_lossy();
    let partial = ImportName::try_from(stem.into_owned())?;
    let mut profile = Profile {
        import: vec![partial],
        ..Profile::default()
    };
    let composition = prepare(
        &mut profile,
        dirs.home.as_deref(),
        dirs.profile_dir().as_deref(),
    )?;
    let created_dirs = profile.name_sandbox(name);
    Ok(Resolved {
        file,
        profile,
        composition,
        created_dirs,
    })
}

/// The profiles and partials in the profile directory, in the order the scan and
/// `sbl profile check --all` read them.
pub(in crate::command) struct Catalog {
    /// The profile directory, which may not exist yet.
    pub dir: PathBuf,
    pub profiles: Vec<PathBuf>,
    pub partials: Vec<PathBuf>,
}

pub(in crate::command) fn catalog(dirs: &UserDirs) -> Result<Catalog> {
    let Some(dir) = dirs.profile_dir() else {
        bail!("no profile directory: cannot determine the home directory");
    };
    Ok(Catalog {
        profiles: list(&dir)?,
        partials: list(&import::dir(&dir))?,
        dir,
    })
}

/// The `match_name` of the profile in `file`, as the scan reads it.
pub(in crate::command) fn match_name(file: &Path) -> Result<String> {
    read::<ProfileForSelect>(file).map(|profile| profile.match_name.as_str().to_owned())
}

/// Instructions for an LLM that writes profiles, printed by `sbl profile llm`.
pub(in crate::command) const GUIDE: &str = include_str!("guide.md");

/// Normalize the profile's own paths, then merge its imports and validate the result.
fn prepare(
    profile: &mut Profile,
    home: Option<&Path>,
    profile_dir: Option<&Path>,
) -> Result<Composition> {
    profile.layout.normalize(home)?;
    if let Some(dir) = &mut profile.ch_dir {
        paths::resolve_path("ch_dir", dir, home)?;
    }
    let composition = import::apply(profile, profile_dir, home)?;
    super::validate_containers(profile.containers, profile.no_net)?;
    Ok(composition)
}

struct Selection {
    file: Option<PathBuf>,
    skipped: Vec<Skipped>,
}

fn select(name: &str, requested: Option<&Path>, dir: Option<&Path>) -> Result<Selection> {
    let mut skipped = Vec::new();
    if let Some(requested) = requested {
        let file = explicit_path(requested, dir)?;
        return Ok(Selection {
            file: Some(file),
            skipped,
        });
    }
    let Some(dir) = dir else {
        return Ok(Selection {
            file: None,
            skipped,
        });
    };
    // Only the first matching file needs to deserialize its layout and environment.
    for file in list(dir)? {
        match read::<ProfileForSelect>(&file) {
            Ok(candidate) if candidate.match_name.is_match(name) => {
                return Ok(Selection {
                    file: Some(file),
                    skipped,
                });
            }
            Ok(_) => {}
            Err(error) => skipped.push(Skipped { file, error }),
        }
    }
    Ok(Selection {
        file: None,
        skipped,
    })
}

/// The `*.yaml` files directly in `dir`, in the order the scan tries them. A
/// missing directory has none. Subdirectories such as `partials/` are skipped.
fn list(dir: &Path) -> Result<Vec<PathBuf>> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => {
            return Err(err).with_context(|| format!("listing profiles in {}", dir.display()));
        }
    };
    let mut files = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "yaml") && path.is_file())
        .collect::<Vec<_>>();
    files.sort();
    Ok(files)
}

/// Resolve `-p` without scanning profiles or matching the sandbox name.
///
/// The lookup order lets users refer to a configured profile by name while
/// still being able to select a local file with the same name.
/// - `dev` prefers `profile.d/dev.yaml` and falls back to a local file named `dev`.
/// - `dev.yaml` prefers the local path and falls back to `profile.d/dev.yaml`.
/// - Paths with a directory component, including `./dev`, are always literal.
///
/// Without a configured profile directory, use the supplied path as written.
fn explicit_path(requested: &Path, dir: Option<&Path>) -> Result<PathBuf> {
    if requested.file_name() != Some(requested.as_os_str()) {
        return Ok(requested.to_owned());
    }
    let Some(dir) = dir else {
        return Ok(requested.to_owned());
    };
    if requested.extension().is_some_and(|ext| ext == "yaml") {
        return Ok(if requested.try_exists()? {
            requested.to_owned()
        } else {
            dir.join(requested)
        });
    }
    let named = dir.join(requested).with_added_extension("yaml");
    if !named.try_exists()? && requested.is_file() {
        return Ok(requested.to_owned());
    }
    Ok(named)
}

fn read<T: DeserializeOwned>(path: &Path) -> Result<T> {
    let file =
        fs::File::open(path).with_context(|| format!("opening profile {}", path.display()))?;
    serde_saphyr::from_reader(BufReader::new(file))
        .with_context(|| format!("parsing profile {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_paths_without_accessing_extra_sources_or_opening_the_picker() -> Result<()> {
        let home = tempfile::tempdir()?;
        let file = home.path().join("test.yaml");
        fs::write(
            &file,
            r#"
match_name: '^test$'
expose_layout: true
containers: true
inherit_env: [GOPATH]
ch_dir: ~/work
exec: [bash, -l]
layout:
  auto: {type: bind, root: "~"}
  extra:
    - {type: tmpfs, src: "~"}
    - {type: overlay, user: ~/progs, dst: ~/work}
    - {type: bind, xdg: [fish]}
    - {type: file, src: ~/missing-file}
"#,
        )?;
        let dirs = UserDirs {
            home: Some(home.path().to_owned()),
            xdg_roots: Vec::new(),
        };
        let Resolved {
            file: selected,
            profile,
            ..
        } = resolve("test", Some(&file), &dirs)?.unwrap();
        assert_eq!(selected, file);
        assert!(profile.expose_layout);
        assert!(profile.containers);
        assert_eq!(profile.inherit_env.0, ["GOPATH"]);
        assert_eq!(profile.ch_dir, Some(home.path().join("work")));
        assert_eq!(profile.exec.unwrap().0.into_vec(), ["bash", "-l"]);
        assert_eq!(profile.layout.auto.root, home.path().canonicalize()?);
        let [
            Mount::Tmpfs { dst: tmpfs },
            Mount::Overlay(Sources::User {
                user,
                dst: Some(dst),
            }),
            Mount::Bind(Sources::Xdg { xdg }),
            Mount::File(mappings),
        ] = profile.layout.extra.as_slice()
        else {
            panic!("expected tmpfs, user, XDG and file entries");
        };
        assert_eq!(tmpfs, &[home.path()]);
        assert_eq!(user, &[home.path().join("progs")]);
        assert_eq!(*dst, home.path().join("work"));
        assert_eq!(xdg, &["fish"]);
        assert_eq!(mappings.src, [home.path().join("missing-file")]);
        Ok(())
    }

    /// User directories with a home and a config directory under `home`.
    fn dirs_in(home: &Path) -> UserDirs {
        UserDirs {
            home: Some(home.to_owned()),
            xdg_roots: vec![home.join(".config")],
        }
    }

    #[test]
    fn partials_are_read_from_the_profile_directory_and_never_selected() -> Result<()> {
        let home = tempfile::tempdir()?;
        let dir = home.path().join(".config/sable/profile.d");
        fs::create_dir_all(dir.join("partials"))?;
        fs::write(
            dir.join("dev.yaml"),
            "match_name: '^dev$'\nimport: [fish]\nlayout: {extra: [{type: tmpfs, dst: /own}]}",
        )?;
        fs::write(
            dir.join("partials/fish.yaml"),
            "inherit_env: [FISH_FEATURES]\nlayout: {extra: [{type: tmpfs, dst: ~/.config/fish}]}",
        )?;
        // Only top-level files are candidates, so this one is never selected.
        fs::write(dir.join("partials/any.yaml"), "match_name: '.*'")?;

        let dirs = dirs_in(home.path());
        let profile = resolve("dev", None, &dirs)?.unwrap().profile;
        assert_eq!(profile.inherit_env.0, ["FISH_FEATURES"]);
        let destinations = profile
            .layout
            .extra
            .iter()
            .flat_map(|mount| match mount {
                Mount::Tmpfs { dst } => dst.clone(),
                _ => Vec::new(),
            })
            .collect::<Vec<_>>();
        assert_eq!(
            destinations,
            [home.path().join(".config/fish"), "/own".into()]
        );
        assert!(resolve("other", None, &dirs)?.is_none());

        // A profile given by path still imports from the profile directory.
        let local = home.path().join("local.yaml");
        fs::write(&local, "match_name: x\nimport: [fish]")?;
        let profile = resolve("x", Some(&local), &dirs)?.unwrap().profile;
        assert_eq!(profile.inherit_env.0, ["FISH_FEATURES"]);
        Ok(())
    }

    #[test]
    fn the_sandbox_name_replaces_its_placeholder_in_profiles_and_partials() -> Result<()> {
        let home = tempfile::tempdir()?;
        let dir = home.path().join(".config/sable/profile.d");
        fs::create_dir_all(dir.join("partials"))?;
        fs::write(
            dir.join("dev.yaml"),
            "match_name: '^dev-'\nimport: [cache]\nch_dir: /w/${SANDBOX_NAME}\n\
             layout: {extra: [{type: overlay, src: '~/src/${SANDBOX_NAME}', dst: /src}]}",
        )?;
        fs::write(
            dir.join("partials/cache.yaml"),
            "layout: {extra: [{type: bind, src: '~/c/${SANDBOX_NAME}', dst: ~/.cache}]}",
        )?;
        let resolved = resolve("dev-1", None, &dirs_in(home.path()))?.unwrap();
        let sources = resolved
            .profile
            .layout
            .extra
            .iter()
            .flat_map(|mount| match mount {
                Mount::Bind(Sources::Paths(m)) | Mount::Overlay(Sources::Paths(m)) => m.src.clone(),
                _ => Vec::new(),
            })
            .collect::<Vec<_>>();
        let expected = [home.path().join("c/dev-1"), home.path().join("src/dev-1")];
        assert_eq!(sources, expected);
        assert_eq!(resolved.created_dirs, expected);
        // Only layout.extra is named after the sandbox.
        assert_eq!(resolved.profile.ch_dir, Some("/w/${SANDBOX_NAME}".into()));
        Ok(())
    }

    /// The YAML examples of the guide, each with the `profile.d/` path in its first line.
    fn guide_examples() -> Result<Vec<(&'static str, &'static str)>> {
        GUIDE
            .split("```yaml\n")
            .skip(1)
            .map(|rest| {
                let block = rest.split("```").next().unwrap_or_default();
                let path = block
                    .lines()
                    .next()
                    .and_then(|line| line.strip_prefix("# profile.d/"))
                    .with_context(|| format!("a guide example must name its file:\n{block}"))?;
                Ok((path, block))
            })
            .collect()
    }

    #[test]
    fn every_guide_example_parses_and_the_profile_resolves() -> Result<()> {
        let examples = guide_examples()?;
        assert!(examples.len() >= 2, "the guide lost its examples");
        let home = tempfile::tempdir()?;
        let dir = home.path().join(".config/sable/profile.d");
        fs::create_dir_all(dir.join("partials"))?;
        for (path, yaml) in &examples {
            if path.starts_with("partials/") {
                serde_saphyr::from_str::<import::Partial>(yaml)
                    .with_context(|| format!("parsing guide example {path}"))?;
            } else {
                serde_saphyr::from_str::<Profile>(yaml)
                    .with_context(|| format!("parsing guide example {path}"))?;
            }
            fs::write(dir.join(path), yaml)?;
        }
        // Imports, env conflicts and path rules hold across the example files.
        let resolved = resolve("dev-42", None, &dirs_in(home.path()))?
            .context("the guide's example profile matches dev-42")?;
        assert_eq!(resolved.file, dir.join("10-dev.yaml"));
        Ok(())
    }

    #[test]
    fn inspection_reports_unreadable_candidates_before_the_match() -> Result<()> {
        let home = tempfile::tempdir()?;
        let dir = home.path().join(".config/sable/profile.d");
        fs::create_dir_all(&dir)?;
        fs::write(dir.join("00-malformed.yaml"), "match_name: [")?;
        fs::write(dir.join("01-other.yaml"), "match_name: '^other$'")?;
        fs::write(dir.join("02-dev.yaml"), "match_name: '^dev$'")?;
        fs::write(dir.join("03-after.yaml"), "layout: {}")?;
        let dirs = dirs_in(home.path());

        let inspection = inspect("dev", None, &dirs)?;
        let skipped = inspection.skipped.iter().map(|skipped| &skipped.file);
        assert_eq!(
            skipped.collect::<Vec<_>>(),
            [&dir.join("00-malformed.yaml")]
        );
        let error = format!("{:#}", inspection.skipped[0].error);
        assert!(error.contains("parsing profile"), "{error}");
        assert_eq!(
            inspection.selected.map(|resolved| resolved.file),
            Some(dir.join("02-dev.yaml"))
        );

        // Without a match, every unreadable candidate is reported.
        let inspection = inspect("unmatched", None, &dirs)?;
        assert!(inspection.selected.is_none());
        assert_eq!(inspection.skipped.len(), 2);
        // An explicit profile skips the scan.
        let inspection = inspect("dev", Some(Path::new("01-other")), &dirs)?;
        assert!(inspection.skipped.is_empty());
        Ok(())
    }

    #[test]
    fn partial_errors_name_the_profile_and_the_partial() -> Result<()> {
        let home = tempfile::tempdir()?;
        let dir = home.path().join(".config/sable/profile.d");
        fs::create_dir_all(dir.join("partials"))?;
        fs::write(
            dir.join("partials/relative.yaml"),
            "layout: {extra: [{type: tmpfs, dst: relative}]}",
        )?;
        fs::write(dir.join("partials/isolated.yaml"), "no_net: true")?;
        for (partial, expected) in [
            ("relative", "resolving partial relative: layout.extra[0]"),
            ("isolated", "unknown field"),
            ("missing", "partials/missing.yaml"),
        ] {
            fs::write(
                dir.join("dev.yaml"),
                format!("match_name: '^dev$'\nimport: [{partial}]"),
            )?;
            let error = resolve("dev", None, &dirs_in(home.path()))
                .err()
                .map(|error| format!("{error:#}"))
                .unwrap_or_default();
            assert!(error.contains("resolving profile"), "{error}");
            assert!(error.contains(expected), "{partial}: {error}");
        }
        Ok(())
    }
}
