//! Show what a new sandbox would get from its profile, without creating it.
//!
//! The dry run selects and merges the profile like a launch, then runs the checks
//! a launch runs before creating the sandbox, except two: it never opens the
//! directory picker, and it does not discover the automatic mounts. This module
//! owns the report format, as `config.rs` owns `config.yaml`.

use anyhow::{Context, Result, bail};
use serde::Serialize;
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

use super::{
    extra,
    profile::{self, AutoMode, Composition, Mount, Origin, Profile, Skipped, Sources},
};
use crate::{
    cli::{MountType, UserDirs},
    command::{argv::Argv, hooks},
    utils::mounts::{Entry, EntryKind, Layout},
};

/// The profile a new sandbox would get, and the profile files skipped to find it.
pub(in crate::command) struct DryRun {
    pub report: Report,
    pub skipped: Vec<Skipped>,
}

/// Check the profile a new sandbox called `name` would get: the `requested` one,
/// or else the first whose `match_name` matches.
pub(in crate::command) fn dry_run(
    name: &str,
    requested: Option<&Path>,
    dirs: &UserDirs,
) -> Result<DryRun> {
    let profile::Inspection { selected, skipped } = profile::inspect(name, requested, dirs)?;
    let report = match selected {
        Some(resolved) => {
            let file = resolved.file.clone();
            Report::check(resolved, &dirs.xdg_roots)
                .with_context(|| format!("checking profile {}", file.display()))?
        }
        None => Report::check_defaults(&dirs.xdg_roots)?,
    };
    Ok(DryRun { report, skipped })
}

/// The outcome of checking one profile or partial file.
pub(in crate::command) struct Checked {
    pub file: PathBuf,
    pub result: Result<()>,
}

/// The sandbox name `lint` substitutes, as it checks files without one.
const LINT_NAME: &str = "example";

/// Check every profile, then every partial on its own, so a partial no profile
/// imports yet is checked too. Fails only if the profile directory cannot be listed.
pub(in crate::command) fn lint(dirs: &UserDirs) -> Result<Vec<Checked>> {
    let profile::Catalog {
        profiles, partials, ..
    } = profile::catalog(dirs)?;
    let check =
        |resolved: Result<profile::Resolved>| Report::check(resolved?, &dirs.xdg_roots).map(drop);
    let profiles = profiles.into_iter().map(|file| Checked {
        result: check(profile::resolve_file(file.clone(), LINT_NAME, dirs)),
        file,
    });
    let partials = partials.into_iter().map(|file| Checked {
        result: check(profile::resolve_partial(file.clone(), LINT_NAME, dirs)),
        file,
    });
    Ok(profiles.chain(partials).collect())
}

/// A merged profile with its mounts expanded, printed by `sbl profile check`.
#[derive(Serialize)]
pub(in crate::command) struct Report {
    /// `None` when no profile matches, so the defaults apply.
    profile: Option<PathBuf>,
    /// Partials in the order their fields were applied.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    imports: Vec<String>,
    no_net: bool,
    dbus: DbusReport,
    expose_layout: bool,
    containers: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    ch_dir: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    exec: Option<Vec<String>>,
    env: BTreeMap<String, String>,
    inherit_env: Vec<String>,
    layout: LayoutReport,
    hooks: HooksReport,
}

#[derive(Serialize)]
struct DbusReport {
    enabled: bool,
}

#[derive(Serialize)]
struct LayoutReport {
    auto: AutoReport,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    hide: Vec<PathBuf>,
    extra: Vec<MountReport>,
    /// Per-sandbox source folders that do not exist yet and that a launch creates.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    create: Vec<PathBuf>,
}

#[derive(Serialize)]
struct AutoReport {
    r#type: AutoMode,
    root: PathBuf,
}

/// One mount in launch order, with the file to edit to change it.
#[derive(Serialize)]
struct MountReport {
    r#type: MountTypeName,
    #[serde(skip_serializing_if = "Option::is_none")]
    src: Option<PathBuf>,
    /// The roots a directory picker offers at launch.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    user: Vec<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    dst: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pick: Option<&'static str>,
    /// A partial name, or the profile's file name.
    from: String,
}

/// Serialize a mount type with the name a profile uses.
struct MountTypeName(MountType);

impl Serialize for MountTypeName {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(&self.0)
    }
}

#[derive(Serialize)]
struct HooksReport {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    post_launch: Vec<Vec<String>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    post_stop: Vec<Vec<String>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    post_delete: Vec<Vec<String>>,
}

impl From<hooks::Hooks> for HooksReport {
    fn from(hooks: hooks::Hooks) -> Self {
        let argv = |commands: hooks::Commands| commands.into_iter().map(Argv::into_vec).collect();
        Self {
            post_launch: argv(hooks.post_launch),
            post_stop: argv(hooks.post_stop),
            post_delete: argv(hooks.post_delete),
        }
    }
}

impl Report {
    fn check(resolved: profile::Resolved, xdg_roots: &[PathBuf]) -> Result<Self> {
        let profile::Resolved {
            file,
            profile,
            composition,
            created_dirs,
        } = resolved;
        Self::check_profile(Some(&file), profile, composition, created_dirs, xdg_roots)
    }

    /// Check the defaults a new sandbox gets when no profile matches.
    fn check_defaults(xdg_roots: &[PathBuf]) -> Result<Self> {
        Self::check_profile(
            None,
            Profile::default(),
            Composition::default(),
            Vec::new(),
            xdg_roots,
        )
    }

    fn check_profile(
        file: Option<&Path>,
        profile: Profile,
        composition: Composition,
        mut created_dirs: Vec<PathBuf>,
        xdg_roots: &[PathBuf],
    ) -> Result<Self> {
        let own = file
            .and_then(Path::file_name)
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let Profile {
            no_net,
            dbus,
            expose_layout,
            containers,
            env,
            inherit_env,
            ch_dir,
            exec,
            layout,
            hooks,
            ..
        } = profile;
        let hide = layout.hide.map(|hide| hide.src).unwrap_or_default();
        let extra = check_mounts(
            layout.extra,
            &composition.origins,
            &own,
            hide.clone(),
            &created_dirs,
            xdg_roots,
        )?;
        // A dry run creates nothing: report what the launch would create.
        created_dirs.retain(|dir| !dir.exists());
        Ok(Self {
            profile: file.map(Path::to_owned),
            imports: composition
                .applied
                .iter()
                .map(ToString::to_string)
                .collect(),
            no_net,
            dbus: DbusReport {
                enabled: dbus.enabled,
            },
            expose_layout,
            containers,
            ch_dir,
            exec: exec.map(|exec| exec.0.into_vec()),
            env: env.0,
            inherit_env: inherit_env.0,
            layout: LayoutReport {
                auto: AutoReport {
                    r#type: layout.auto.r#type,
                    root: layout.auto.root,
                },
                hide,
                extra,
                create: created_dirs,
            },
            hooks: hooks::Hooks::from(hooks).into(),
        })
    }

    pub(in crate::command) fn to_yaml(&self) -> Result<String> {
        serde_saphyr::to_string(self).context("formatting the profile report")
    }
}

/// Expand and check the mounts in launch order, tagging each with its origin.
fn check_mounts(
    mounts: Vec<Mount>,
    origins: &[Origin],
    own: &str,
    hidden: Vec<PathBuf>,
    created_dirs: &[PathBuf],
    xdg_roots: &[PathBuf],
) -> Result<Vec<MountReport>> {
    let mut layout = Layout {
        entries: Vec::new(),
        excluded_roots: hidden,
    };
    // A dry run never discovers the automatic mounts that a launch also checks against.
    let no_automatic_mounts = Layout::default();
    let mut reports = Vec::new();
    for (index, (mount, origin)) in mounts.into_iter().zip(origins).enumerate() {
        let from = match origin {
            Origin::Own => own.to_owned(),
            Origin::Partial(name) => name.to_string(),
        };
        let context = || format!("layout.extra[{index}] from {from}");
        if let Some(picker) = picker(&mount) {
            picker.check().with_context(context)?;
            reports.push(picker.report(from.clone()));
            continue;
        }
        let start = layout.entries.len();
        extra::append(&mut layout, mount, xdg_roots).with_context(context)?;
        // Earlier entries already passed, so a failure here belongs to this mount.
        extra::validate(&layout, &no_automatic_mounts, created_dirs).with_context(context)?;
        for entry in &layout.entries[start..] {
            reports.push(MountReport::entry(entry, from.clone())?);
        }
    }
    Ok(reports)
}

/// A mount whose sources the user picks at launch.
struct Picker<'a> {
    r#type: MountType,
    roots: &'a [PathBuf],
    dst: Option<&'a Path>,
}

fn picker(mount: &Mount) -> Option<Picker<'_>> {
    let (r#type, sources) = match mount {
        Mount::Overlay(sources) => (MountType::Overlay, sources),
        Mount::Bind(sources) => (MountType::Bind, sources),
        Mount::RoBind(sources) => (MountType::RoBind, sources),
        Mount::Tmpfs { .. } | Mount::File(_) => return None,
    };
    let Sources::User { user, dst } = sources else {
        return None;
    };
    Some(Picker {
        r#type,
        roots: user,
        dst: dst.as_deref(),
    })
}

impl Picker<'_> {
    /// The picker fails at launch when it cannot list a root.
    fn check(&self) -> Result<()> {
        for root in self.roots {
            fs::read_dir(root).with_context(|| format!("listing {}", root.display()))?;
        }
        Ok(())
    }

    fn report(&self, from: String) -> MountReport {
        MountReport {
            r#type: MountTypeName(self.r#type),
            src: None,
            user: self.roots.to_vec(),
            dst: self.dst.map(Path::to_owned),
            pick: Some("at launch"),
            from,
        }
    }
}

impl MountReport {
    fn entry(Entry { path, kind }: &Entry, from: String) -> Result<Self> {
        let (r#type, src) = match kind {
            EntryKind::Tmpfs { .. } => (MountType::Tmpfs, None),
            EntryKind::Overlay { src } => (MountType::Overlay, Some(src)),
            EntryKind::Bind { src } => (MountType::Bind, Some(src)),
            EntryKind::ReadOnlyBind { src } => (MountType::RoBind, Some(src)),
            EntryKind::CopyFile { src, .. } => (MountType::File, Some(src)),
            _ => bail!("unexpected profile entry at {}", path.display()),
        };
        Ok(Self {
            r#type: MountTypeName(r#type),
            src: src.cloned(),
            user: Vec::new(),
            dst: Some(path.clone()),
            pick: None,
            from,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Check the profile in `yaml`, with `home` as the home and config directory.
    fn check(home: &Path, yaml: &str) -> Result<String> {
        let file = home.join("profile.yaml");
        fs::write(&file, format!("match_name: x\n{yaml}"))?;
        let dirs = UserDirs {
            home: Some(home.to_owned()),
            xdg_roots: vec![home.join(".config")],
        };
        dry_run("x", Some(&file), &dirs)?.report.to_yaml()
    }

    fn check_error(home: &Path, yaml: &str) -> String {
        check(home, yaml)
            .err()
            .map(|error| format!("{error:#}"))
            .unwrap_or_default()
    }

    #[test]
    fn a_picker_is_reported_without_opening_it_but_its_roots_must_exist() -> Result<()> {
        let home = tempfile::tempdir()?;
        fs::create_dir(home.path().join("progs"))?;
        let yaml = check(
            home.path(),
            "layout: {extra: [{type: overlay, user: ~/progs, dst: /work}]}",
        )?;
        assert!(yaml.contains("pick: at launch"), "{yaml}");
        assert!(yaml.contains("dst: /work"), "{yaml}");

        let error = check_error(
            home.path(),
            "layout: {extra: [{type: bind, user: ~/missing}]}",
        );
        assert!(
            error.contains("layout.extra[0] from profile.yaml: listing"),
            "{error}"
        );
        Ok(())
    }

    #[test]
    fn a_missing_source_names_its_mount() -> Result<()> {
        let home = tempfile::tempdir()?;
        let error = check_error(
            home.path(),
            "layout: {extra: [{type: tmpfs, dst: /a}, {type: ro-bind, src: ~/missing}]}",
        );
        assert!(
            error.contains("layout.extra[1] from profile.yaml"),
            "{error}"
        );
        assert!(error.contains("missing"), "{error}");
        let error = check_error(
            home.path(),
            "layout: {extra: [{type: overlay, src: /etc/passwd}]}",
        );
        assert!(error.contains("must be a directory"), "{error}");
        Ok(())
    }

    #[test]
    fn xdg_names_expand_to_the_existing_directories() -> Result<()> {
        let home = tempfile::tempdir()?;
        let fish = home.path().join(".config/fish");
        fs::create_dir_all(&fish)?;
        let yaml = check(
            home.path(),
            "layout: {extra: [{type: overlay, xdg: [fish, missing]}]}",
        )?;
        let report: parsed::Report = serde_saphyr::from_str(&yaml)?;
        let [mount] = report.layout.extra.as_slice() else {
            panic!("expected one mount: {yaml}");
        };
        assert_eq!(mount.src.as_deref(), Some(fish.as_path()));
        assert_eq!(mount.dst.as_deref(), Some(fish.as_path()));
        assert_eq!(mount.from, "profile.yaml");
        Ok(())
    }

    #[test]
    fn per_sandbox_folders_are_reported_but_never_created() -> Result<()> {
        let home = tempfile::tempdir()?;
        fs::create_dir_all(home.path().join("existing/x"))?;
        let yaml = check(
            home.path(),
            "layout: {extra: [{type: bind, src: '~/c/${SANDBOX_NAME}', dst: ~/.cache}, \
             {type: ro-bind, src: '~/existing/${SANDBOX_NAME}'}]}",
        )?;
        let report: parsed::Report = serde_saphyr::from_str(&yaml)?;
        let missing = home.path().join("c/x");
        assert_eq!(
            report.layout.extra[0].src.as_deref(),
            Some(missing.as_path())
        );
        // An existing folder needs no creation.
        assert_eq!(report.layout.create, std::slice::from_ref(&missing));
        assert!(!missing.exists());

        // Other missing sources still fail, even with the placeholder.
        let error = check_error(
            home.path(),
            "layout: {extra: [{type: file, src: '~/f/${SANDBOX_NAME}'}]}",
        );
        assert!(error.contains("opening profile source"), "{error}");
        Ok(())
    }

    #[test]
    fn lint_checks_per_sandbox_folders_with_a_sample_name() -> Result<()> {
        let home = tempfile::tempdir()?;
        let dir = home.path().join(".config/sable/profile.d");
        fs::create_dir_all(&dir)?;
        fs::write(
            dir.join("dev.yaml"),
            "match_name: x\nlayout: {extra: [{type: bind, src: '~/c/${SANDBOX_NAME}'}]}",
        )?;
        let dirs = UserDirs {
            home: Some(home.path().to_owned()),
            xdg_roots: vec![home.path().join(".config")],
        };
        let [checked] = lint(&dirs)?.try_into().ok().context("one checked file")?;
        checked.result?;
        assert!(!home.path().join("c").exists());
        Ok(())
    }

    #[test]
    fn no_match_reports_the_defaults() -> Result<()> {
        let home = tempfile::tempdir()?;
        let dirs = UserDirs {
            home: Some(home.path().to_owned()),
            xdg_roots: vec![home.path().join(".config")],
        };
        let yaml = dry_run("x", None, &dirs)?.report.to_yaml()?;
        assert!(yaml.starts_with("profile: null\n"), "{yaml}");
        assert!(yaml.contains("type: overlay"), "{yaml}");
        Ok(())
    }

    /// Read a report back to check its mounts field by field.
    mod parsed {
        use serde::Deserialize;
        use std::path::PathBuf;

        #[derive(Deserialize)]
        pub(super) struct Report {
            pub(super) layout: Layout,
        }

        #[derive(Deserialize)]
        pub(super) struct Layout {
            pub(super) extra: Vec<Mount>,
            #[serde(default)]
            pub(super) create: Vec<PathBuf>,
        }

        #[derive(Deserialize)]
        pub(super) struct Mount {
            pub(super) src: Option<PathBuf>,
            pub(super) dst: Option<PathBuf>,
            pub(super) from: String,
        }
    }
}
