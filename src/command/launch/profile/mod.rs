//! Select and resolve the launch profile for a new sandbox.

mod auto;
mod env;
mod exec;
mod extra;
mod hide;
mod hooks;
mod import;
mod inherit_env;
mod layout;
mod paths;

use anyhow::{Context, Result};
use regex::Regex;
use serde::{Deserialize, de::DeserializeOwned};
use std::{
    fs,
    io::BufReader,
    path::{Path, PathBuf},
};

use crate::cli::Launch;
pub(super) use auto::{AutoMode, AutoMount};
use env::EnvVariables;
use exec::Exec;
pub(in crate::command) use extra::{Mappings, Mount, Sources};
pub(super) use hooks::Hooks;
use import::ImportName;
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
    pub no_dbus: bool,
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
            no_dbus: false,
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

/// Return the selected profile and its filename for launch-time diagnostics.
pub(super) fn resolve(args: &Launch) -> Result<Option<(PathBuf, Profile)>> {
    let Some(file) = select(args)? else {
        return Ok(None);
    };
    let mut profile: Profile = read(&file)?;
    prepare(
        &mut profile,
        args.dirs.home.as_deref(),
        args.profile_dir().as_deref(),
    )
    .with_context(|| format!("resolving profile {}", file.display()))?;
    Ok(Some((file, profile)))
}

/// Normalize the profile's own paths, then merge its imports and validate the result.
fn prepare(profile: &mut Profile, home: Option<&Path>, profile_dir: Option<&Path>) -> Result<()> {
    profile.layout.normalize(home)?;
    if let Some(dir) = &mut profile.ch_dir {
        paths::resolve_path("ch_dir", dir, home)?;
    }
    import::apply(profile, profile_dir, home)?;
    super::validate_containers(profile.containers, profile.no_net)
}

fn select(args: &Launch) -> Result<Option<PathBuf>> {
    let dir = args.profile_dir();
    if let Some(requested) = &args.profile {
        return explicit_path(requested, dir.as_deref()).map(Some);
    }

    let Some(dir) = dir else {
        return Ok(None);
    };
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Ok(None);
        }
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

    // Only the first matching file needs to deserialize its layout and environment.
    Ok(files.into_iter().find(|file| {
        read::<ProfileForSelect>(file)
            .is_ok_and(|candidate| candidate.match_name.is_match(&args.name))
    }))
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
        let mut args = Launch {
            name: "test".into(),
            profile: Some(file.clone()),
            detach: false,
            shell: Default::default(),
            runtime_dir: None,
            dirs: Default::default(),
            argv: Vec::new(),
        };
        args.dirs.home = Some(home.path().to_owned());
        let (selected, profile) = resolve(&args)?.unwrap();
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

    /// Launch arguments for `name` with a home and a config directory under `home`.
    fn launch_in(home: &Path, name: &str, profile: Option<PathBuf>) -> Launch {
        let mut args = Launch {
            name: name.into(),
            profile,
            detach: false,
            shell: Default::default(),
            runtime_dir: None,
            dirs: Default::default(),
            argv: Vec::new(),
        };
        args.dirs.home = Some(home.to_owned());
        args.dirs.xdg_roots = vec![home.join(".config")];
        args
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

        let (_, profile) = resolve(&launch_in(home.path(), "dev", None))?.unwrap();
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
        assert!(resolve(&launch_in(home.path(), "other", None))?.is_none());

        // A profile given by path still imports from the profile directory.
        let local = home.path().join("local.yaml");
        fs::write(&local, "match_name: x\nimport: [fish]")?;
        let (_, profile) = resolve(&launch_in(home.path(), "x", Some(local)))?.unwrap();
        assert_eq!(profile.inherit_env.0, ["FISH_FEATURES"]);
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
            let error = resolve(&launch_in(home.path(), "dev", None))
                .err()
                .map(|error| format!("{error:#}"))
                .unwrap_or_default();
            assert!(error.contains("resolving profile"), "{error}");
            assert!(error.contains(expected), "{partial}: {error}");
        }
        Ok(())
    }
}
