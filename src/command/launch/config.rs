//! Own the config.yaml format so discovery and profile types can evolve independently.

use super::launch_plan::LaunchPlan;
use crate::{
    command::{argv::Argv, hooks::Hooks},
    store::Sandbox,
    utils::mounts,
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize, Serializer};
use std::{
    collections::BTreeMap,
    fs::File,
    io::{BufReader, Write},
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ConfigFile {
    #[serde(default = "default_root")]
    root: PathBuf,
    mounts: MountList,
    profile: MountList,
    no_net: bool,
    dbus: SavedDbus,
    env: BTreeMap<String, String>,
    // Absent in configs saved before these settings existed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    inherit_env: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    expose_layout: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    containers: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ch_dir: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    exec: Option<SavedCommand>,
    #[serde(default)]
    hooks: HookList,
}

/// Same shape as in a profile, so the saved setting reads the same.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SavedDbus {
    enabled: bool,
}

// Unlike profiles, saved commands are always argument lists, never scalars.
#[derive(Deserialize)]
#[serde(try_from = "Vec<String>")]
struct SavedCommand(Argv);

impl TryFrom<Vec<String>> for SavedCommand {
    type Error = anyhow::Error;

    fn try_from(argv: Vec<String>) -> Result<Self> {
        Argv::new("saved command", argv).map(Self)
    }
}

impl Serialize for SavedCommand {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        self.0.as_slice().serialize(serializer)
    }
}

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct HookList {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    post_launch: Vec<SavedCommand>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    post_stop: Vec<SavedCommand>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    post_delete: Vec<SavedCommand>,
}

impl From<&Hooks> for HookList {
    fn from(hooks: &Hooks) -> Self {
        let save = |commands: &[Argv]| commands.iter().cloned().map(SavedCommand).collect();
        Self {
            post_launch: save(&hooks.post_launch),
            post_stop: save(&hooks.post_stop),
            post_delete: save(&hooks.post_delete),
        }
    }
}

impl From<HookList> for Hooks {
    fn from(list: HookList) -> Self {
        let load = |commands: Vec<SavedCommand>| commands.into_iter().map(|cmd| cmd.0).collect();
        Self {
            post_launch: load(list.post_launch),
            post_stop: load(list.post_stop),
            post_delete: load(list.post_delete),
        }
    }
}

fn default_root() -> PathBuf {
    "/".into()
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct MountList {
    entries: Vec<Entry>,
    excluded_roots: Vec<PathBuf>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    path: PathBuf,
    kind: EntryKind,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
enum EntryKind {
    Symlink { target: PathBuf },
    File { size: u64 },
    Bind { src: PathBuf },
    Overlay { src: PathBuf },
    Tmpfs { mode: Option<u32> },
    CopyFile { src: PathBuf, mode: Option<u32> },
    ReadOnlyBind { src: PathBuf },
    OptionalReadOnlyBind,
    ParentDirectory,
    Directory { overlayable: bool },
}

impl From<&LaunchPlan> for ConfigFile {
    fn from(plan: &LaunchPlan) -> Self {
        Self {
            root: plan.root.clone(),
            mounts: (&plan.mounts).into(),
            profile: (&plan.extra).into(),
            no_net: plan.no_net,
            dbus: SavedDbus { enabled: plan.dbus },
            expose_layout: plan.expose_layout,
            containers: plan.containers,
            env: plan.env.clone(),
            inherit_env: plan.inherit_env.clone(),
            ch_dir: plan.ch_dir.clone(),
            exec: plan.exec.clone().map(SavedCommand),
            hooks: (&plan.hooks).into(),
        }
    }
}

impl From<ConfigFile> for LaunchPlan {
    fn from(config: ConfigFile) -> Self {
        Self {
            root: config.root,
            mounts: config.mounts.into(),
            extra: config.profile.into(),
            no_net: config.no_net,
            dbus: config.dbus.enabled,
            expose_layout: config.expose_layout,
            containers: config.containers,
            env: config.env,
            inherit_env: config.inherit_env,
            ch_dir: config.ch_dir,
            exec: config.exec.map(|cmd| cmd.0),
            hooks: config.hooks.into(),
        }
    }
}

impl From<&mounts::Layout> for MountList {
    fn from(layout: &mounts::Layout) -> Self {
        Self {
            entries: layout.entries.iter().map(Into::into).collect(),
            excluded_roots: layout.excluded_roots.clone(),
        }
    }
}

impl From<MountList> for mounts::Layout {
    fn from(list: MountList) -> Self {
        Self {
            entries: list.entries.into_iter().map(Into::into).collect(),
            excluded_roots: list.excluded_roots,
        }
    }
}

impl From<&mounts::Entry> for Entry {
    fn from(entry: &mounts::Entry) -> Self {
        use mounts::EntryKind as Kind;
        let kind = match &entry.kind {
            Kind::Symlink { target } => EntryKind::Symlink {
                target: target.clone(),
            },
            Kind::File { size } => EntryKind::File { size: *size },
            Kind::Bind { src } => EntryKind::Bind { src: src.clone() },
            Kind::Overlay { src } => EntryKind::Overlay { src: src.clone() },
            Kind::Tmpfs { mode } => EntryKind::Tmpfs { mode: *mode },
            Kind::CopyFile { src, mode } => EntryKind::CopyFile {
                src: src.clone(),
                mode: *mode,
            },
            Kind::ReadOnlyBind { src } => EntryKind::ReadOnlyBind { src: src.clone() },
            Kind::OptionalReadOnlyBind => EntryKind::OptionalReadOnlyBind,
            Kind::ParentDirectory => EntryKind::ParentDirectory,
            Kind::Directory { overlayable } => EntryKind::Directory {
                overlayable: *overlayable,
            },
        };
        Self {
            path: entry.path.clone(),
            kind,
        }
    }
}

impl From<Entry> for mounts::Entry {
    fn from(entry: Entry) -> Self {
        use mounts::EntryKind as Kind;
        let kind = match entry.kind {
            EntryKind::Symlink { target } => Kind::Symlink { target },
            EntryKind::File { size } => Kind::File { size },
            EntryKind::Bind { src } => Kind::Bind { src },
            EntryKind::Overlay { src } => Kind::Overlay { src },
            EntryKind::Tmpfs { mode } => Kind::Tmpfs { mode },
            EntryKind::CopyFile { src, mode } => Kind::CopyFile { src, mode },
            EntryKind::ReadOnlyBind { src } => Kind::ReadOnlyBind { src },
            EntryKind::OptionalReadOnlyBind => Kind::OptionalReadOnlyBind,
            EntryKind::ParentDirectory => Kind::ParentDirectory,
            EntryKind::Directory { overlayable } => Kind::Directory { overlayable },
        };
        Self {
            path: entry.path,
            kind,
        }
    }
}

/// Read the launch plan saved for an open sandbox.
pub(in crate::command) fn load(sandbox: &Sandbox) -> Result<LaunchPlan> {
    load_file(&sandbox.config_file())
}

/// Read a config without holding its sandbox's lock, see `Store::inspect_config`.
pub(in crate::command) fn load_file(path: &Path) -> Result<LaunchPlan> {
    let file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    ensure!(
        file.metadata()?.is_file(),
        "invalid sandbox config {}",
        path.display()
    );
    let saved: ConfigFile = serde_saphyr::from_reader(BufReader::new(file))
        .with_context(|| format!("reading sandbox config {}", path.display()))?;
    Ok(saved.into())
}

/// Hooks saved for the sandbox. A sandbox whose creation stopped before saving its
/// config has none.
pub(super) fn load_hooks(sandbox: &Sandbox) -> Result<Hooks> {
    if !sandbox.config_file().try_exists()? {
        return Ok(Hooks::default());
    }
    Ok(load(sandbox)?.hooks)
}

pub(super) fn save(sandbox: &Sandbox, plan: &LaunchPlan) -> Result<()> {
    // Publish the complete config under the sandbox lock, never replace an existing one.
    write_complete(sandbox, plan)?.persist_noclobber(sandbox.config_file())?;
    Ok(())
}

/// Replace the config under the config lock. The atomic rename lets a concurrent
/// launch or listing read either complete version without taking that lock.
pub(in crate::command) fn replace(sandbox: &Sandbox, plan: &LaunchPlan) -> Result<()> {
    write_complete(sandbox, plan)?.persist(sandbox.config_file())?;
    Ok(())
}

fn write_complete(sandbox: &Sandbox, plan: &LaunchPlan) -> Result<NamedTempFile> {
    let mut file = NamedTempFile::new_in(sandbox.path())?;
    let yaml = serde_saphyr::to_string(&ConfigFile::from(plan))?;
    file.write_all(yaml.as_bytes())?;
    file.as_file().sync_all()?;
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn yaml_round_trips_through_the_launch_plan() -> Result<()> {
        let saved: ConfigFile = serde_saphyr::from_str(
            r#"
root: /images/linux
mounts:
  entries:
    - path: /bin
      kind: {Symlink: {target: usr/bin}}
    - path: /etc
      kind: {Directory: {overlayable: true}}
    - path: /etc/hosts
      kind: {File: {size: 123}}
    - path: /root
      kind: OptionalReadOnlyBind
    - path: /home
      kind: ParentDirectory
  excluded_roots: []
profile:
  entries:
    - path: /private
      kind: {Tmpfs: {mode: null}}
    - path: /data
      kind: {Bind: {src: /shared}}
    - path: /ro
      kind: {ReadOnlyBind: {src: /read}}
    - path: /copy
      kind: {CopyFile: {src: /original, mode: 384}}
    - path: /work/café
      kind: {Overlay: {src: /projects/café}}
  excluded_roots: [/projects]
no_net: true
dbus: {enabled: true}
expose_layout: true
containers: true
env:
  EDITOR: nvim
  LITERAL: "value: # text"
inherit_env: [GOPATH, EDITOR]
ch_dir: /work/café
exec: [bash, -c, 'echo "$0"']
hooks:
  post_launch: [[notify-send, started], [touch, /tmp/launched]]
  post_delete: [[rm, -rf, /cache/café]]
"#,
        )?;
        let yaml = serde_saphyr::to_string(&saved)?;
        let plan = LaunchPlan::from(serde_saphyr::from_str::<ConfigFile>(&yaml)?);
        assert!(plan.expose_layout && plan.containers);
        assert_eq!(plan.env["LITERAL"], "value: # text");
        assert_eq!(plan.inherit_env, ["GOPATH", "EDITOR"]);
        assert_eq!(plan.ch_dir.as_deref(), Some(Path::new("/work/café")));
        assert_eq!(
            plan.exec.as_ref().map(Argv::as_slice),
            Some(&["bash", "-c", r#"echo "$0""#].map(String::from)[..])
        );
        assert_eq!(
            plan.hooks.post_launch[0].as_slice(),
            ["notify-send", "started"]
        );
        assert_eq!(
            plan.hooks.post_launch[1].as_slice(),
            ["touch", "/tmp/launched"]
        );
        assert!(plan.hooks.post_stop.is_empty());
        assert_eq!(
            plan.hooks.post_delete[0].as_slice(),
            ["rm", "-rf", "/cache/café"]
        );
        let overlay = &plan.extra.entries[4];
        assert_eq!(overlay.path, PathBuf::from("/work/café"));
        assert_eq!(
            overlay.kind,
            mounts::EntryKind::Overlay {
                src: "/projects/café".into()
            }
        );
        assert_eq!(serde_saphyr::to_string(&ConfigFile::from(&plan))?, yaml);
        Ok(())
    }

    #[test]
    fn saved_commands_require_a_program_but_allow_empty_arguments() -> Result<()> {
        let saved: SavedCommand = serde_saphyr::from_str("['my program', '']")?;
        assert_eq!(saved.0.as_slice(), ["my program", ""]);
        for invalid in ["sh", "[]", "['', x]", r#"["sh\0"]"#, r#"[sh, "a\0b"]"#] {
            assert!(
                serde_saphyr::from_str::<SavedCommand>(invalid).is_err(),
                "{invalid}"
            );
        }
        Ok(())
    }

    #[test]
    fn empty_hooks_are_valid_but_empty_commands_are_not() -> Result<()> {
        for event in ["post_launch", "post_stop", "post_delete"] {
            serde_saphyr::from_str::<HookList>(&format!("{event}: []"))?;
            for invalid in ["[[]]", "[['']]", r#"[[sh, "a\0b"]]"#] {
                let yaml = format!("{event}: {invalid}");
                assert!(serde_saphyr::from_str::<HookList>(&yaml).is_err(), "{yaml}");
            }
        }
        Ok(())
    }

    #[test]
    fn configs_saved_before_later_settings_still_load() -> Result<()> {
        let empty = "{entries: [], excluded_roots: []}";
        let yaml = format!(
            "mounts: {empty}\nprofile: {empty}\nno_net: false\ndbus: {{enabled: false}}\nenv: {{}}\n"
        );
        let plan = LaunchPlan::from(serde_saphyr::from_str::<ConfigFile>(&yaml)?);
        assert!(plan.ch_dir.is_none() && plan.exec.is_none() && !plan.expose_layout);
        assert!(!plan.containers && plan.inherit_env.is_empty());
        let saved = serde_saphyr::to_string(&ConfigFile::from(&plan))?;
        assert!(!saved.contains("ch_dir") && !saved.contains("exec"));
        assert!(!saved.contains("expose_layout") && !saved.contains("containers"));
        assert!(!saved.contains("inherit_env"));
        Ok(())
    }
}
