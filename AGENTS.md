# AGENTS.md

Guidance for agents working on Sable (`sbl`), a Rust CLI that runs a command in a named, persistent Bubblewrap filesystem overlay.

## Always run before finishing

Run these after every change, in this order, and fix everything they report:

```sh
cargo fmt --all
cargo clippy --all --all-features -- -D warnings
cargo test
```

- Never silence a lint with `#[allow(...)]` to get clippy green. Fix the code. If an allow is truly needed, scope it to the smallest item and add a comment explaining why.
- Tests that need unprivileged Bubblewrap and OverlayFS are `#[ignore]`d. When you touch launch, mounts, overlays or the profile/config format, also run `cargo test -- --include-ignored` on a machine that supports it, and say so if you could not.

## Repository map

- `src/cli/types.rs`: clap definitions. `Launch` is the default command. `Cli::parse_as_user` applies `--user` before the arguments read the environment.
- `src/command/launch/`: launching a sandbox.
  - `profile/`: user-facing profile YAML (`$XDG_CONFIG_HOME/sable/profile.d/*.yaml`). Deserialization and normalization only. `import.rs` merges the partials (`profile.d/partials/*.yaml`) a profile imports into one `Profile`. `guide.md` is the LLM guide `sbl profile llm` prints: update it with any profile field or rule change.
  - `launch_plan.rs`: turns a profile into a `LaunchPlan`, or reloads it on reopen.
  - `dry_run.rs`: `sbl profile check`. Resolves and checks a profile like a launch, without the picker or automatic discovery, and owns the YAML report format.
  - `config.rs`: owns the on-disk `config.yaml` format, kept separate from profile types.
  - `inherited_env.rs`: the host variables the sandbox inherits, forwarded through the systemd service and set in an otherwise empty environment.
  - `step.rs`: the `Step` vocabulary of Bubblewrap operations, and `entry_step`, which resolves a saved entry into one.
  - `mount_sequence.rs`: probes the host session and assembles the plan and session into ordered Bubblewrap steps, without touching the host. Mount-order rules and their unit tests live here.
  - `layout_file.rs`: renders the assembled steps as the read-only `$SANDBOX_LAYOUT` file that `expose_layout` adds inside the sandbox.
  - `adapter.rs`: applies steps to a `bwrap` command, the only place a step touches the host. Shared by the sandbox and its Podman service.
  - `run.rs`: starts the Podman service if needed, runs the sandbox's `bwrap` command and fires the launch hooks.
- `src/command/layout/`: `sbl layout` lists all saved mounts and changes only explicit entries in `config.yaml`.
  - `mod.rs`: dispatches each subcommand to `view.rs`, `add.rs` or `remove.rs`.
  - `view/tree.rs`: filters the mounts by view and type into a shared `PathTree`. `view/tui.rs` draws it with Ratatui. `view/editor.rs` handles dialogs, with folder completion in `src/command/tui/folders.rs` and the mount type checklist in `view/filter.rs`.
  - `mount_table.rs`: resolves both saved mount groups with `launch::entry_step` and renders the plain table.
- `src/command/profile.rs`: the `sbl profile` subcommands, printing what `launch` reports.
- `src/command/tui/`: terminal plumbing shared by the browsers (session, suspend, input, tree guides). `tui/tree.rs`: `PathTree`, a path tree with fold state and navigation.
- `src/utils/`: mounts discovery, Bubblewrap argument builder and session discovery. `account.rs` looks up the `--user` account and switches the environment to it.
- `src/store.rs`: the sandbox store. The only module that knows the sandbox directory layout (`upper/`, `work/`, `.lock`, `.created`, `config.yaml`), shared with the Bash version.
- `src/changes.rs`, `src/command/{diff,merge}.rs`: change handling. `merge.rs` owns `Merger` (scan, check, recheck, commit), shared by `merge -f` and the browser. `merge/copy.rs` checks and transfers the browser's selection to another directory.
- `src/command/changes_view/`: the change browser of `diff` and `merge`. `mapping.rs` maps host paths to sandbox paths through the saved overlays, `model.rs` holds the entries and the path filter, `screen.rs` the state and keys, `destination.rs` the editable Host field, `tui.rs` the shared Merge popup, drawing and loop, `pager.rs` the diffs through delta or `$PAGER`.
- `tests/commands.rs`: integration tests driving the real binary.
- `README.md` and `docs/launch.md`: user and design docs.

## Rust practices

### Language and style

- Edition 2024. Use current idioms: let-chains (`if let Some(x) = a && cond`), `let ... else`, `is_some_and`, `Path::with_added_extension`.
- Prefer small, focused functions and modules. Keep one concern per module, matching the existing layout (for example, one file per profile section).
- Prefer borrowing (`&Path`, `&str`, `&[T]`) in parameters, and owned types (`PathBuf`, `String`, `Vec<T>`) in structs that outlive the call.
- Use `OsString`/`PathBuf` for anything that reaches the filesystem or `argv`. Never round-trip paths through `String` with `to_string_lossy` except for display.
- Prefer iterators and `collect` over manual index loops. Avoid needless `clone()`. Move values when they are not needed afterward.
- Make illegal states unrepresentable: enums over boolean flags plus optional fields, newtypes for validated data (see `EnvVariables`).
- Keep visibility minimal: private by default, then `pub(super)`, `pub(crate)`, `pub` only when needed.

### Errors

- Use `anyhow::Result` throughout. Add context at every I/O or parse boundary with `.with_context(|| format!("opening {}", path.display()))`, phrased as the action in progress, lowercase, no trailing period.
- Use `ensure!` and `bail!` for validation failures, naming the offending field (for example `layout.auto.root`).
- No `unwrap()`, `expect()` or `panic!` in non-test code unless the invariant is guaranteed locally. Then use `expect("why this cannot fail")`.
- Fail closed: an invalid profile, unreadable config or missing source stops the launch. Never fall back to a broader set of mounts.

### Serde, profiles and `config.yaml`

- Profile and config structs use `#[serde(deny_unknown_fields)]` so typos are errors.
- Validate during deserialization (`try_from`, `deserialize_with`) or in a `normalize` step, before any sandbox is created. Invalid profiles must leave no sandbox behind.
- Profile values are resolved once at creation and saved to `config.yaml`. Reopening uses only `config.yaml` and ignores profiles.
- `config.yaml` is a persisted format. New fields must use `#[serde(default)]` (and usually `skip_serializing_if = "Option::is_none"`) so existing sandboxes keep loading. Never rename or remove fields without a migration.
- Keep `config.rs` types separate from profile and plan types, with explicit `From` conversions in both directions.

### Safety and process handling

- Sable runs untrusted programs. Treat every mount as security-sensitive: keep the store hidden, keep explicit mounts last, preserve mount order.
- Build commands with `std::process::Command` arguments, never by concatenating a shell string.
- Keep `unsafe` out of the codebase. Use `rustix` for system calls. The one exception is `account::assume`, which changes the environment before any thread starts.

### Comments and docs

- Write doc comments (`///`, `//!`) for modules and public items. Write inline comments to explain *why*, not *what*.
- When behavior or a profile/config field changes, update `README.md` and `docs/launch.md` in the same change, including the CLI help text in `src/cli/types.rs`. A profile field or rule change also updates the LLM guide, `src/command/launch/profile/guide.md`.

### Tests

- Put unit tests in a `#[cfg(test)] mod tests` at the bottom of the file. Test functions return `anyhow::Result<()>` when they use `?`.
- Name tests as behavior statements (`only_a_leading_tilde_component_expands`).
- Integration tests in `tests/commands.rs` use `Fixture` with temporary stores and `XDG_CONFIG_HOME`. Never touch the real `/workspaces` or user config.
- Mark tests that need Bubblewrap or OverlayFS with `#[ignore = "requires ..."]`.
- Every new profile or config field needs a parse/validation unit test and a round trip through `config.yaml`.

## Dependencies

- Add a crate only when the standard library or an existing dependency cannot do the job reasonably. Disable default features you do not need, as with `ratatui` and `serde-saphyr`.
- Commit `Cargo.lock` changes together with `Cargo.toml` changes.
