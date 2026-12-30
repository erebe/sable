//! Compose a profile from the partials it imports.
//!
//! A partial is a reusable unit of profile fields, such as everything a sandbox
//! needs to run fish. It lives in `profile.d/partials/NAME.yaml` and can import
//! other partials. Imports are merged depth-first, in the order listed, before the
//! importer's own fields, so the importer has the last word.

use anyhow::{Result, bail, ensure};
use serde::Deserialize;
use std::{
    collections::{BTreeMap, HashMap, HashSet, btree_map::Entry},
    fmt,
    hash::Hash,
    mem::take,
    path::{Path, PathBuf},
};

use super::{
    Profile, env::EnvVariables, extra::Mount, hide::Hide, hooks::Hooks, inherit_env::InheritEnv,
    layout,
};

/// Subdirectory of the profile directory holding partials. The profile scan reads
/// only files directly in the profile directory, so a partial is never selected.
const DIR: &str = "partials";

type Env = BTreeMap<String, String>;

/// The directory holding the partials of `profile_dir`.
pub(super) fn dir(profile_dir: &Path) -> PathBuf {
    profile_dir.join(DIR)
}

/// The file a merged `layout.extra` mount comes from, so a report can show which
/// partial to edit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::command::launch) enum Origin {
    /// The profile itself.
    Own,
    Partial(ImportName),
}

/// What merging the imports did, beyond the merged profile.
#[derive(Debug, Default)]
pub(in crate::command::launch) struct Composition {
    /// Partials in the order their fields were applied.
    pub applied: Vec<ImportName>,
    /// The origin of each `layout.extra` mount, in mount order.
    pub origins: Vec<Origin>,
}

/// Name of a partial: its file name in the partials directory, without `.yaml`.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Deserialize)]
#[serde(try_from = "String")]
pub(in crate::command::launch) struct ImportName(String);

impl TryFrom<String> for ImportName {
    type Error = anyhow::Error;

    fn try_from(name: String) -> Result<Self> {
        // A plain file name keeps imports inside the partials directory.
        ensure!(
            !name.is_empty()
                && !name.starts_with('.')
                && name
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.')),
            "import: invalid partial name {name:?}: use letters, digits, '_', '-' and '.', \
             not starting with '.'"
        );
        Ok(Self(name))
    }
}

impl fmt::Display for ImportName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// The profile fields that combine across files. Settings that a sandbox has only
/// once, such as `match_name`, `no_net` or `layout.auto`, are absent so that a
/// partial setting them fails to parse.
#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Partial {
    #[serde(default)]
    import: Vec<ImportName>,
    #[serde(default)]
    env: EnvVariables,
    #[serde(default)]
    inherit_env: InheritEnv,
    #[serde(default)]
    layout: PartialLayout,
    #[serde(default)]
    hooks: Hooks,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct PartialLayout {
    hide: Option<Hide>,
    #[serde(default)]
    extra: Vec<Mount>,
}

/// Merge the partials `profile` imports into it, reading them from the `partials`
/// subdirectory of `profile_dir`. Expects the profile's own paths to be normalized.
pub(super) fn apply(
    profile: &mut Profile,
    profile_dir: Option<&Path>,
    home: Option<&Path>,
) -> Result<Composition> {
    if profile.import.is_empty() {
        return Ok(Composition {
            applied: Vec::new(),
            origins: vec![Origin::Own; profile.layout.extra.len()],
        });
    }
    let Some(dir) = profile_dir.map(dir) else {
        bail!("import: no profile directory to read partials from");
    };
    compose(profile, |name| {
        let mut partial: Partial = super::read(&dir.join(&name.0).with_added_extension("yaml"))?;
        let layout = &mut partial.layout;
        layout::normalize_explicit(layout.hide.as_mut(), &mut layout.extra, home)?;
        Ok(partial)
    })
}

/// Merge the partials returned by `load` into `profile`. Kept apart from the
/// filesystem so the merge rules can be tested on their own.
fn compose(
    profile: &mut Profile,
    load: impl FnMut(&ImportName) -> Result<Partial>,
) -> Result<Composition> {
    let imports = take(&mut profile.import);
    let mut graph = Graph::new(load);
    for name in &imports {
        graph.visit(name)?;
    }
    profile.env.0 = graph.env_over_imports(&imports, take(&mut profile.env.0))?;

    let mut merged = Merged::default();
    for name in &graph.order {
        let partial = graph
            .partials
            .remove(name)
            .expect("every partial in the order was loaded once");
        let origin = Origin::Partial(name.clone());
        merged.add(origin, partial.inherit_env, partial.layout, partial.hooks);
    }
    let own_layout = PartialLayout {
        hide: profile.layout.hide.take(),
        extra: take(&mut profile.layout.extra),
    };
    merged.add(
        Origin::Own,
        take(&mut profile.inherit_env),
        own_layout,
        take(&mut profile.hooks),
    );
    let origins = merged.write_to(profile);
    Ok(Composition {
        applied: graph.order,
        origins,
    })
}

/// The partials reachable from a profile, each loaded once.
struct Graph<L> {
    load: L,
    partials: HashMap<ImportName, Partial>,
    /// Each loaded partial's env, including what it imports.
    envs: HashMap<ImportName, Env>,
    /// Loaded partials in the order their fields apply: depth-first post-order.
    order: Vec<ImportName>,
    /// Partials being loaded, to report import cycles.
    stack: Vec<ImportName>,
}

impl<L: FnMut(&ImportName) -> Result<Partial>> Graph<L> {
    fn new(load: L) -> Self {
        Self {
            load,
            partials: HashMap::new(),
            envs: HashMap::new(),
            order: Vec::new(),
            stack: Vec::new(),
        }
    }

    fn visit(&mut self, name: &ImportName) -> Result<()> {
        if self.envs.contains_key(name) {
            return Ok(());
        }
        if self.stack.contains(name) {
            let chain = self
                .stack
                .iter()
                .skip_while(|entered| *entered != name)
                .chain([name])
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(" -> ");
            bail!("import cycle: {chain}");
        }
        self.stack.push(name.clone());
        let loaded = self.load_one(name);
        self.stack.pop();
        loaded.map_err(|error| error.context(format!("resolving partial {name}")))
    }

    fn load_one(&mut self, name: &ImportName) -> Result<()> {
        let mut partial = (self.load)(name)?;
        for import in &partial.import {
            self.visit(import)?;
        }
        let env = self.env_over_imports(&partial.import, take(&mut partial.env.0))?;
        self.envs.insert(name.clone(), env);
        self.partials.insert(name.clone(), partial);
        self.order.push(name.clone());
        Ok(())
    }

    /// Return the env of `imports`, already loaded, overridden by `own`.
    fn env_over_imports(&self, imports: &[ImportName], mut own: Env) -> Result<Env> {
        let siblings = imports.iter().map(|name| (name, &self.envs[name]));
        let mut env = merge_sibling_envs(siblings, &own)?;
        env.append(&mut own);
        Ok(env)
    }
}

/// Merge the env of partials imported side by side, except the keys the importer
/// sets itself. Two partials often share an import, so equal values agree.
/// Different values have no natural winner unless the importer picks one.
fn merge_sibling_envs<'a>(
    siblings: impl IntoIterator<Item = (&'a ImportName, &'a Env)>,
    own: &Env,
) -> Result<Env> {
    let mut merged = BTreeMap::<&String, (&String, &ImportName)>::new();
    for (name, env) in siblings {
        for (key, value) in env.iter().filter(|(key, _)| !own.contains_key(*key)) {
            match merged.entry(key) {
                Entry::Vacant(entry) => {
                    entry.insert((value, name));
                }
                Entry::Occupied(entry) => {
                    let (first, by) = entry.get();
                    ensure!(
                        *first == value,
                        "env.{key} is set to different values by partials \"{by}\" and \"{name}\""
                    );
                }
            }
        }
    }
    Ok(merged
        .into_iter()
        .map(|(key, (value, _))| (key.clone(), value.clone()))
        .collect())
}

/// The ordered fields of a profile and its partials, appended one file at a time.
#[derive(Default)]
struct Merged {
    inherit_env: Vec<String>,
    hide: Vec<PathBuf>,
    extra: Vec<Mount>,
    origins: Vec<Origin>,
    hooks: Hooks,
}

impl Merged {
    fn add(
        &mut self,
        origin: Origin,
        inherit_env: InheritEnv,
        layout: PartialLayout,
        hooks: Hooks,
    ) {
        self.origins
            .extend(std::iter::repeat_n(origin, layout.extra.len()));
        self.inherit_env.extend(inherit_env.0);
        self.hide
            .extend(layout.hide.into_iter().flat_map(|hide| hide.src));
        self.extra.extend(layout.extra);
        self.hooks.extend(hooks);
    }

    /// Store the merged fields in `profile` and return the origin of each mount.
    fn write_to(self, profile: &mut Profile) -> Vec<Origin> {
        profile.inherit_env = InheritEnv(first_occurrences(self.inherit_env));
        let hide = first_occurrences(self.hide);
        profile.layout.hide = (!hide.is_empty()).then_some(Hide { src: hide });
        profile.layout.extra = self.extra;
        profile.hooks = self.hooks;
        self.origins
    }
}

fn first_occurrences<T: Clone + Eq + Hash>(mut items: Vec<T>) -> Vec<T> {
    let mut seen = HashSet::new();
    items.retain(|item| seen.insert(item.clone()));
    items
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::command::hooks;
    use anyhow::Context;

    /// Load partials from in-memory YAML, keyed by name.
    fn partials<'a>(files: &'a [(&str, &str)]) -> impl FnMut(&ImportName) -> Result<Partial> + 'a {
        |name| {
            let (_, yaml) = files
                .iter()
                .find(|(file, _)| *file == name.0)
                .with_context(|| format!("no partial {name}"))?;
            Ok(serde_saphyr::from_str(yaml)?)
        }
    }

    fn composed(profile: &str, files: &[(&str, &str)]) -> Result<Profile> {
        let mut profile: Profile = serde_saphyr::from_str(&format!("match_name: x\n{profile}"))?;
        compose(&mut profile, partials(files))?;
        Ok(profile)
    }

    fn compose_error(profile: &str, files: &[(&str, &str)]) -> String {
        composed(profile, files)
            .err()
            .map(|error| format!("{error:#}"))
            .unwrap_or_default()
    }

    fn tmpfs_destinations(profile: &Profile) -> Vec<&str> {
        profile
            .layout
            .extra
            .iter()
            .flat_map(|mount| match mount {
                Mount::Tmpfs { dst } => dst.iter().filter_map(|path| path.to_str()).collect(),
                _ => Vec::new(),
            })
            .collect()
    }

    fn env(profile: &Profile) -> Vec<(&str, &str)> {
        profile
            .env
            .0
            .iter()
            .map(|(key, value)| (key.as_str(), value.as_str()))
            .collect()
    }

    #[test]
    fn import_names_are_plain_file_names() {
        for valid in ["fish", "nvim-0.10", "dev_tools", "a.b"] {
            assert!(ImportName::try_from(valid.to_owned()).is_ok(), "{valid}");
        }
        for invalid in ["", ".hidden", "..", "a/b", "../fish", "fish yaml", "~"] {
            assert!(
                ImportName::try_from(invalid.to_owned()).is_err(),
                "{invalid}"
            );
        }
    }

    #[test]
    fn partials_reject_final_only_fields() {
        for field in [
            "match_name: x",
            "no_net: true",
            "dbus: {enabled: true}",
            "expose_layout: true",
            "containers: true",
            "ch_dir: /work",
            "exec: bash",
            "layout: {auto: {type: bind}}",
        ] {
            let error = serde_saphyr::from_str::<Partial>(field)
                .err()
                .map(|error| error.to_string())
                .unwrap_or_default();
            assert!(error.contains("unknown field"), "{field}: {error}");
        }
    }

    #[test]
    fn imported_mounts_come_before_the_importers_own() -> Result<()> {
        let profile = composed(
            "import: [a, b]\nlayout: {extra: [{type: tmpfs, dst: /own}]}",
            &[
                (
                    "a",
                    "import: [base]\nlayout: {extra: [{type: tmpfs, dst: /a}]}",
                ),
                ("b", "layout: {extra: [{type: tmpfs, dst: /b}]}"),
                ("base", "layout: {extra: [{type: tmpfs, dst: /base}]}"),
            ],
        )?;
        assert_eq!(tmpfs_destinations(&profile), ["/base", "/a", "/b", "/own"]);
        assert!(profile.import.is_empty());
        Ok(())
    }

    #[test]
    fn origins_follow_the_merged_mounts_through_nested_imports() -> Result<()> {
        let mut profile: Profile = serde_saphyr::from_str(
            "match_name: x\nimport: [a, b]\nlayout: {extra: [{type: tmpfs, dst: /own}]}",
        )?;
        let composition = compose(
            &mut profile,
            partials(&[
                (
                    "a",
                    "import: [base]\nlayout: {extra: [{type: tmpfs, dst: [/a1, /a2]}]}",
                ),
                ("b", "env: {B: b}"),
                ("base", "layout: {extra: [{type: tmpfs, dst: /base}]}"),
            ]),
        )?;
        let partial = |name: &str| Origin::Partial(ImportName(name.into()));
        assert_eq!(
            composition.origins,
            [partial("base"), partial("a"), Origin::Own]
        );
        assert_eq!(composition.origins.len(), profile.layout.extra.len());
        let applied = composition.applied.iter().map(ToString::to_string);
        assert_eq!(applied.collect::<Vec<_>>(), ["base", "a", "b"]);
        Ok(())
    }

    #[test]
    fn a_profile_without_imports_owns_every_mount() -> Result<()> {
        let mut profile: Profile = serde_saphyr::from_str(
            "match_name: x\nlayout: {extra: [{type: tmpfs, dst: [/a, /b]}]}",
        )?;
        let composition = apply(&mut profile, None, None)?;
        assert_eq!(composition.origins, [Origin::Own]);
        assert!(composition.applied.is_empty());
        Ok(())
    }

    #[test]
    fn a_partial_imported_twice_is_applied_once() -> Result<()> {
        let profile = composed(
            "import: [a, b, base]",
            &[
                (
                    "a",
                    "import: [base]\nlayout: {extra: [{type: tmpfs, dst: /a}]}",
                ),
                (
                    "b",
                    "import: [base]\nlayout: {extra: [{type: tmpfs, dst: /b}]}",
                ),
                (
                    "base",
                    "env: {EDITOR: nvim}\nlayout: {extra: [{type: tmpfs, dst: /base}]}",
                ),
            ],
        )?;
        assert_eq!(tmpfs_destinations(&profile), ["/base", "/a", "/b"]);
        assert_eq!(env(&profile), [("EDITOR", "nvim")]);
        Ok(())
    }

    #[test]
    fn list_fields_append_in_order_without_repeating_names_or_hidden_paths() -> Result<()> {
        let mut profile = composed(
            "import: [a]
inherit_env: [GOPATH, EDITOR]
layout: {hide: {src: [/mnt, /srv]}}
hooks: {post_launch: [own]}",
            &[(
                "a",
                "inherit_env: [EDITOR, PAGER]
layout: {hide: {src: /mnt}}
hooks: {post_launch: [imported], post_stop: [stop]}",
            )],
        )?;
        assert_eq!(profile.inherit_env.0, ["EDITOR", "PAGER", "GOPATH"]);
        let hide = profile.layout.hide.as_ref().map(|hide| hide.src.clone());
        assert_eq!(hide, Some(vec!["/mnt".into(), "/srv".into()]));
        let hooks: hooks::Hooks = take(&mut profile.hooks).into();
        let programs = |commands: &hooks::Commands| {
            commands
                .iter()
                .map(|argv| argv.program().to_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(programs(&hooks.post_launch), ["imported", "own"]);
        assert_eq!(programs(&hooks.post_stop), ["stop"]);
        Ok(())
    }

    #[test]
    fn a_profile_without_hidden_paths_keeps_none() -> Result<()> {
        let profile = composed("import: [a]", &[("a", "env: {A: a}")])?;
        assert!(profile.layout.hide.is_none());
        Ok(())
    }

    #[test]
    fn the_importer_overrides_imported_env() -> Result<()> {
        let profile = composed(
            "import: [a]\nenv: {EDITOR: vim}",
            &[
                ("a", "import: [base]\nenv: {EDITOR: nano, PAGER: less}"),
                ("base", "env: {PAGER: more, LANG: C}"),
            ],
        )?;
        assert_eq!(
            env(&profile),
            [("EDITOR", "vim"), ("LANG", "C"), ("PAGER", "less")]
        );
        Ok(())
    }

    #[test]
    fn sibling_imports_with_different_env_values_conflict() {
        let error = compose_error(
            "import: [fish, nvim]",
            &[
                ("fish", "env: {EDITOR: vi}"),
                ("nvim", "env: {EDITOR: nvim}"),
            ],
        );
        assert!(
            error
                .contains(r#"env.EDITOR is set to different values by partials "fish" and "nvim""#),
            "{error}"
        );
        // A conflict inside a partial is reported with the partial that imports both.
        let error = compose_error(
            "import: [a]",
            &[
                ("a", "import: [fish, nvim]"),
                ("fish", "env: {EDITOR: vi}"),
                ("nvim", "env: {EDITOR: nvim}"),
            ],
        );
        assert!(error.contains("resolving partial a: env.EDITOR"), "{error}");
    }

    #[test]
    fn the_importer_settles_a_conflict_between_its_imports() -> Result<()> {
        let profile = composed(
            "import: [fish, nvim]\nenv: {EDITOR: ed}",
            &[
                ("fish", "env: {EDITOR: vi}"),
                ("nvim", "env: {EDITOR: nvim}"),
            ],
        )?;
        assert_eq!(env(&profile), [("EDITOR", "ed")]);
        Ok(())
    }

    #[test]
    fn an_import_cycle_names_the_chain() {
        let error = compose_error(
            "import: [a]",
            &[
                ("a", "import: [b]"),
                ("b", "import: [c]"),
                ("c", "import: [b]"),
            ],
        );
        assert!(error.contains("import cycle: b -> c -> b"), "{error}");
        let error = compose_error("import: [self]", &[("self", "import: [self]")]);
        assert!(error.contains("import cycle: self -> self"), "{error}");
    }

    #[test]
    fn a_missing_partial_names_the_import_chain() {
        let error = compose_error("import: [a]", &[("a", "import: [gone]")]);
        assert!(
            error.contains("resolving partial a: resolving partial gone: no partial gone"),
            "{error}"
        );
    }

    #[test]
    fn import_without_a_profile_dir_fails() -> Result<()> {
        let mut profile: Profile = serde_saphyr::from_str("{match_name: x, import: [fish]}")?;
        let error = apply(&mut profile, None, None).unwrap_err();
        assert!(error.to_string().contains("import"), "{error}");
        let mut profile = Profile::default();
        apply(&mut profile, None, None)?;
        Ok(())
    }
}
