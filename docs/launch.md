# How Sable launches a sandbox

`sbl demo bash` and `sbl launch demo bash` take the same path through the [CLI](../src/cli/types.rs) and [command dispatcher](../src/command/mod.rs). The name `demo` identifies persistent state. Each invocation starts a **new Bubblewrap process**.

The caller prepares the sandbox with [`LaunchPlan::prepare_sandbox`](../src/command/launch/launch_plan.rs). A transient systemd user service reopens it and runs [`launch::run`](../src/command/launch/run.rs). Both foreground and detached launches require a running user manager and systemd 254 or later; there is no direct fallback. Root has no user manager under `sudo`, so [`Scope`](../src/command/systemd_service/scope.rs) sends root's launches, lookups, stops and logs to the system manager (`--system` instead of `--user`). Each manager has its own units, so neither side sees the other's launches.

With `-u USER`, [`Cli::parse_as_user`](../src/cli/types.rs) parses the arguments, then has [`account::assume`](../src/utils/account.rs) replace `HOME`, `USER`, `LOGNAME`, `SHELL` and `XDG_RUNTIME_DIR` in the process environment with the values of that account. Only then does it build `Cli`, because the launch arguments read the environment. The launcher passes the account's numeric UID and primary GID to `__worker` as `--runtime-owner=UID:GID` on each launch. The worker needs neither a second lookup nor a saved account in `config.yaml`. The uid stays 0, and `Scope` and the store checks keep using it. Changing the environment is the only `unsafe` code in Sable: it is sound because it runs before any thread starts.

## 1. Create or reopen

```mermaid
flowchart TD
    CLI["Launch arguments + Store"] --> Check{"Sandbox exists?"}
    Check -->|No| Resolve["Profile or defaults"]
    Resolve --> Discover["Build and validate plan"]
    Discover --> Create["Create and lock sandbox"]
    Create --> Save["Save config.yaml"]
    Check -->|Yes| Open["Open and lock sandbox"]
    Open --> Load["Load config.yaml"]
    Load --> Validate["Validate sources"]
    Save --> Ready["Sandbox + LaunchPlan"]
    Validate --> Ready
    Ready --> Start["Release lock and start user service"]
    Start --> Worker["__worker: verify unit, reopen and lock sandbox"]
    Worker --> Run["Run bwrap"]
    Run --> Exit["Report hook phase and release lock"]
    Exit --> Hooks["Finish launch hooks and exit"]
```

**First launch.** Profile validation and interactive selection happen before creating the sandbox directory. Cancelling the picker leaves no sandbox behind. The [store](../src/store.rs) then creates the sandbox and its layer directories. Sable saves the plan before starting Bubblewrap, so a failure to start the program can leave a saved sandbox.

**Reopen.** Sable skips profile selection, the picker and automatic mount discovery. It ignores `-p` with a notice. A busy lock, unreadable config or missing required source stops the launch. Sable never falls back to a newly discovered layout for an existing name.

**Change the saved mounts.** [`sbl layout`](../src/command/layout/mod.rs) lists both `mounts` and `extra` from the saved plan but edits only `extra`. `view` reads the file through `Store::inspect_config` without taking the lock: a config is only ever published by renaming a complete file, so a running sandbox never exposes a partial one. It uses the launcher's `entry_step` to resolve automatic entries relative to `plan.root` and explicit entries relative to `/`, then sorts destinations with parents first and ties in mount order. With interactive stdin and stdout, the [Ratatui browser](../src/command/layout/view/tui.rs) shows a [collapsible tree](../src/command/layout/view/tree.rs) with three levels initially visible below `/`. Pressing `s` cycles through Full, Extra (explicit entries) and AutoMounts (automatic entries). The [`f` checklist](../src/command/layout/view/filter.rs) filters resolved mount types across all three sources. Applying it rebuilds the trees from the same snapshot without reading or writing the config. Each tree adds missing parents for navigation after filtering, so a hidden mount can still appear as an untyped parent of a matching entry. A saved `ParentDirectory` has a `dir` label, unlike these implicit parents. `--plain` or redirected input or output selects the [numbered table](../src/command/layout/mount_table.rs) instead.

The [editor](../src/command/layout/view/editor.rs) waits for input without a lock. The `a` dialog [suggests folders](../src/command/tui/folders.rs) under `/` for host sources and under `plan.root` for sandbox destinations. It reads only the current directory and filters its cached names as the prefix changes. Suggestions do not model live mounts or require destinations to exist. The initial `/` is a prompt, not a request to mount over the sandbox root. Submission uses the same validation as `layout add`. `d` asks for confirmation before removing the exact selected explicit entry, using its original index rather than the sorted display position. Under the lock, removal checks that the saved explicit entries still match the snapshot. If they changed, it refuses the stale selection. Each successful edit reloads the tree.

`add` and `remove` hold a separate config lock from reading the plan through replacing it. They lock the sandbox directory because replacing `config.yaml` changes its inode. Sandbox deletion takes both the runtime and config locks. A running sandbox holds only the runtime lock and keeps its current mounts. A concurrent launch reads either the old or the new plan.

`add` turns the command line into a `layout.extra` entry, expands it with `extra::append` and validates the whole explicit layout as a launch would. It then refuses a source around the store, and any mount for which `Layout::left_to_explicit_mounts` names a path an automatic overlay still covers: discovery would have split that overlay, and the saved automatic mounts are never rediscovered. `config::replace` then renames the new config over the old one. The CLI command `layout remove` searches the saved entries in reverse mount order for the exact sandbox destination. It drops only the last matching entry and replaces the config without checking sources, which the next launch rechecks anyway. Removal only shrinks the set of discovery exclusions, so it needs no overlay check.

## 2. Turn a profile into a plan

```mermaid
flowchart TD
    Choice["Selected profile file"] --> Parse["Parse and normalize"]
    Partials["profile.d/partials/*.yaml"] -->|import| Compose["Merge imported partials"]
    Parse --> Compose
    Compose --> Profile["Profile"]
    Default["No automatic match"] --> Profile
    Profile -->|hide + extra| Expand["Expand paths, XDG and picker choices"]
    Expand --> Extra["extra"]
    Extra -->|exclusions| Discover["Discover host layout"]
    Host["Host filesystem"] --> Discover
    Profile -->|auto.root| Discover
    Discover --> Policy["Apply mount policy"]
    Profile -->|auto.type| Policy
    Policy -->|mounts| Plan["LaunchPlan"]
    Extra -->|ordered mounts and exclusions| Plan
    Profile -->|root, env, no_net, dbus, expose_layout, containers, ch_dir, exec, hooks| Plan
    Argv["Program given at creation"] -->|replaces exec| Plan
```

- [`profile::resolve`](../src/command/launch/profile/mod.rs) selects an explicit profile or scans `$XDG_CONFIG_HOME/sable/profile.d/*.yaml` in filename order. The scan reads only `match_name` into `ProfileForSelect` and skips unreadable or invalid candidates. Sable fully parses the selected file, expands supported `~` prefixes and canonicalizes `layout.auto.root`. With no match, the default is an overlay policy rooted at `/`.
- [`import::apply`](../src/command/launch/profile/import.rs) then merges the partials the profile imports, read from `profile.d/partials/NAME.yaml` even for a profile given by path. The scan never sees that subdirectory. A `Partial` has only the fields that combine: `import`, `env`, `inherit_env`, `layout.hide`, `layout.extra` and `hooks`, so serde rejects any other field. Each partial is read and normalized once, and its errors name the chain of imports that reached it. A cycle or a missing partial stops the launch. Partials apply in depth-first post-order, each once at its first occurrence, then the profile's own fields: `extra` and `hooks` append, `hide` and `inherit_env` append without repeats. For `env`, an importer's own keys override its imports, and imports side by side must agree on the keys the importer leaves unset. The result is one `Profile`, so the rest of the plan and `config.yaml` never see imports.
- `resolve_file` then replaces `${SANDBOX_NAME}` in every `layout.extra` path of the merged profile ([`sandbox_name`](../src/command/launch/profile/sandbox_name.rs)), after normalization: sandbox names have no `/` and are never `.` or `..`, so the validated paths stay absolute and free of `..`. It returns the `overlay`, `bind` and `ro-bind` sources that held the placeholder as `Resolved::created_dirs`. `LaunchPlan::discover` creates them with `create_dir_all` once the picker has run, before discovery and `extra::validate`. `config.yaml` stores the substituted paths, so a reopen never sees the placeholder.
- [`extra::expand`](../src/command/launch/extra.rs) resolves explicit entries in profile order. XDG program names and [picker](../src/command/launch/picker.rs) selections become concrete paths. The plan excludes hidden paths, picker roots and the sandbox store from automatic discovery.
- [`Mounts::discover`](../src/utils/mounts.rs) combines directory listings with `/proc/self/mountinfo`. It descends around nested mounts and exclusions so a parent mount cannot accidentally include a hidden child. The automatic policy changes only overlay-eligible directories. Other ordinary directories use read-only binds.

The [config serializer](../src/command/launch/config.rs) writes its own YAML format. The input profile describes choices. The saved config records their results.

`sbl profile check` runs this stage up to the plan, without a sandbox. [`dry_run`](../src/command/launch/dry_run.rs) calls `profile::inspect`, which wraps the same selection and merge as `resolve` but also returns the candidates the scan skipped, the order partials were applied and the origin of each `extra` mount. It then appends the mounts one by one with `extra::append` and validates the growing layout with `extra::validate` after each one, so an error names the mount and file that caused it. Three steps differ from a launch: a `user` entry only lists its roots instead of opening the picker, automatic discovery never runs, so `extra::validate` sees no automatic mounts, and per-sandbox folders are not created: `extra::validate` accepts them as missing (`pending`), and the report lists them under `layout.create`. `lint` has no sandbox name and substitutes `example`. The dry run owns its YAML report, which is separate from `config.yaml`. With `--all`, `lint` runs the same checks on every file that `profile::catalog` lists: each profile through `resolve_file`, ignoring `match_name`, and each partial through `resolve_partial`, which wraps it in a default profile that imports only it. `sbl profile llm` prints [`guide.md`](../src/command/launch/profile/guide.md), embedded at build time, followed by the same catalog with each profile's `match_name`. A unit test parses each YAML example of the guide and resolves the example profile with its partials, so the guide fails the build's tests when the format changes under it.

Profiles accept a program string or an argument list. Saved `exec` and hook commands always use argument lists. Both parsers construct a checked [Argv](../src/command/argv.rs) before dispatch: the program must be nonempty and no argument may contain a NUL byte. Invalid saved commands stop a reopen even if the caller supplies a program override. Removal treats them like any other damaged config: warn and skip the hook.

| Lifetime | Data | Used for |
| --- | --- | --- |
| Saved in `config.yaml` | `root`, `mounts`, `profile` (the plan's `extra`), `no_net`, `dbus`, `env`, `hooks`, and `expose_layout`, `containers`, `ch_dir` and `exec` when set. `exec` holds the program given at creation, or else the profile's | Rebuild the same ordered mounts and settings on reopen |
| Stored under the sandbox directory | `upper/` and `work/`, and `containers/` with `containers: true` | Keep overlay changes, OverlayFS working directories, and the Podman service's images, volumes and socket |
| Recomputed each run | Command-line program, translated working directory, values of the inherited variables, runtime sockets and available devices | Connect the saved plan to the current session |

## 3. Start the user service

After local preparation, the caller releases the lock and starts `sbl-NAME.service` with [`systemd-run --user`, or `--system` as root,](../src/command/systemd_service.rs). The hidden `sbl __worker` checks that it is the expected unit's main process. It calls `LaunchPlan::load_existing_sandbox`, not `prepare_sandbox`: it locks and reloads the saved plan, never recreating a sandbox removed during the handoff. The worker holds the runtime lock throughout Bubblewrap execution.

Both modes preserve the working directory (`--same-dir`) and argument boundaries. Sable disables systemd's `$VARIABLE` expansion and transports non-UTF-8 arguments losslessly. [`inherited_env`](../src/command/launch/inherited_env.rs) owns the variables the sandbox inherits: a fixed allowlist plus the profile's saved `inherit_env`. Only those are forwarded, with `--setenv=NAME`, which keeps values off the command line. Values travel over D-Bus, so a non-UTF-8 value is skipped with a warning. `inherit_env` accepts only valid shell names and refuses variables that systemd sets for each service, such as `NOTIFY_SOCKET`, which would replace the worker's own.

- **Foreground** adds `--wait --pty --pipe`. With three terminal streams, systemd allocates a PTY; otherwise it passes the descriptors through, preserving pipes and separate stdout and stderr. The client returns the worker's exit status. On terminal closure, SIGHUP or external cancellation, the client requests a stop of this launch only, even during startup. Keyboard input such as Ctrl-C goes through the PTY.
- **Detached** (`-d`) requires an explicit or saved program. The caller returns once the service starts. Output goes to the user journal, or the system journal as root. Closing the terminal leaves the service running. Logging out can stop it if the user manager exits.

## 4. Build and execute the Bubblewrap command

[`HostSession::probe`](../src/command/launch/mount_sequence.rs) first reads everything the launch needs from the current session: runtime sockets, SSH drop-ins, GPU and DNS directories, the [subordinate ID files](../src/utils/subids.rs) present in the sandbox root and the working directory. Sable masks those files with empty read-only data, before the explicit mounts so one can restore them, because `no_new_privs` disables the setuid `newuidmap` and `newgidmap` that read them. [`mount_sequence::assemble`](../src/command/launch/mount_sequence.rs) then turns the plan and that session into an ordered list of steps without touching the host, so unit tests check the whole order. [`launch::run`](../src/command/launch/run.rs) applies each step to [`Bwrap`](../src/utils/bwrap.rs), which appends arguments in call order. Applying a step is the only point that prepares overlay layers or opens files. `Bwrap` keeps files used by `--file` and `--ro-bind-data` open until the child inherits their file descriptors (FDs).

```mermaid
sequenceDiagram
    participant Run as launch::run
    participant Seq as mount_sequence
    participant Cmd as Bwrap
    participant Child as bwrap process
    Run->>Seq: Probe the host session
    Run->>Seq: Assemble plan and session
    Note over Seq: Env and base mounts<br/>/sys if visible<br/>Automatic mounts under root<br/>Runtime and SSH entries<br/>Optional GPU and DNS mounts<br/>Empty /etc/subuid and /etc/subgid<br/>Explicit mounts in profile order<br/>Network and working directory
    Seq-->>Run: Ordered steps
    Run->>Cmd: Apply each step, preparing overlay layers
    Run->>Cmd: Run program or shell
    Cmd->>Child: Spawn with argv, FDs and status pipe
    Child-->>Cmd: Status: init PID and PID namespace
    Note over Cmd,Child: Stop signals sent to the worker go to the program
    Child-->>Cmd: Exit status
    Cmd-->>Run: Return status once the sandbox is gone
```

When the worker finds the program's PID on the status pipe, it starts `post_launch` on its own thread. After Bubblewrap exits, the worker reports the hook phase to systemd (`STATUS=`, `NotifyAccess=main`) just before releasing the runtime lock. It waits for `post_launch`, then runs `post_stop` with the exit status. [`hooks`](../src/command/hooks.rs) runs each hook's commands in order on the host and only warns on failure. Ordinary `sbl diff`, `sbl merge` and `sbl rm` don't wait on the service, so `post_stop` can use them. Removal reads `post_delete` before deletion and runs it afterwards. A missing config means no hook; a damaged one is reported without blocking removal.

Sable sets up `/proc` and `/dev`, then mounts tmpfs at `/tmp` and `/run` before adding session sockets. With `expose_layout`, [`layout_file::render`](../src/command/launch/layout_file.rs) describes every other assembled step, the hidden paths and the network, and Sable inserts that text right after the `/run` tmpfs as a read-only in-memory file at `/run/sable/layout`, named by `SANDBOX_LAYOUT`. Placing it there means no later mount can make its parent read-only and fail the launch. It shares only Wayland and audio from the runtime directory, unless `dbus.enabled` binds the host's whole runtime directory writable. A hidden path below a session mount fails the launch, since the mount would expose it. It copies host SSH client drop-ins only when the root is `/`. Explicit mounts come last so a profile can cover a directory and then expose selected children.

With `-u`, a visible session mount at `/run/user/UID` gets a root-owned parent (`--perms 0711 --dir /run/user`) so the selected user can traverse it. Bubblewrap's `--tmpfs` cannot choose an owner. For a private session, [`Bwrap::private_runtime`](../src/utils/bwrap.rs) creates a fresh `0700` directory inside a root-only temporary parent under the system's `/run`, assigns the selected UID and primary GID by file descriptor, and binds only the child before adding desktop sockets. The layout reports `private` without a host path. The worker keeps the temporary parent until Bubblewrap exits and removes it on setup errors too. The whole-directory bind for `dbus.enabled` skips this staging step; Sable never changes the ownership or permissions of the live session directory.

The sandbox's Bubblewrap starts with `--clearenv`. Sable sets the inherited variables found in the worker's environment, applies saved environment overrides, then sets `SANDBOX` to the sandbox directory on the host and `SANDBOX_NAME` to the name from the command line. `no_net` requests a private network namespace. A saved `ch_dir` becomes `--chdir` as written. Otherwise, for a working directory inside the selected root, Sable translates the path relative to that root. If an explicit mount or exclusion covers the working directory, Sable omits `--chdir` so Bubblewrap can choose a fallback. A working directory outside the selected root maps to `/`. With no program on the command line, Sable runs the saved `exec`. Only foreground launches fall back to `$SHELL` or `/bin/sh`. A program given on reopen is not saved.

### Podman service

With `containers: true`, [`podman_service::start`](../src/command/launch/podman_service.rs) runs before the sandbox's Bubblewrap, and [`launch::run`](../src/command/launch/run.rs) drops the returned `Service` after the program exits, before it releases the lock and runs `post_stop`. The service is a second Bubblewrap sandbox, built from the same `Step`s and [`adapter::apply_steps`](../src/command/launch/adapter.rs), but from an empty root, with an empty environment, and as root of a new user namespace (`--unshare-user --uid 0 --gid 0 --cap-add ALL`).

```mermaid
sequenceDiagram
    participant Run as launch::run
    participant Svc as podman_service
    participant Bw as bwrap (service)
    participant Map as newuidmap/newgidmap
    participant Sb as bwrap (sandbox)
    Run->>Svc: start
    Svc->>Svc: Check tools, read ranges with getsubids
    Svc->>Bw: Spawn with --info-fd and --userns-block-fd
    Bw-->>Svc: Child PID, then wait
    Svc->>Map: Map 0 to your ID, then your ranges
    Svc->>Bw: Unblock
    Bw->>Bw: Mount the root, run podman system service
    Svc->>Svc: Wait until the socket accepts connections
    Run->>Sb: Launch with the socket directory and CONTAINER_HOST
    Sb-->>Run: Program exits
    Run->>Svc: Drop the service
    Svc->>Bw: podman stop --all, then SIGTERM, SIGKILL after 5 s
```

[`id_ranges::discover`](../src/utils/id_ranges.rs) reads the user's subordinate ranges with `getsubids`. [`Bwrap::spawn_with_id_maps`](../src/utils/bwrap.rs) passes `--userns-block-fd`, so Bubblewrap writes no ID map itself: it reports its child's PID on `--info-fd` and waits. Sable, on the host and without `no_new_privs`, runs `newuidmap` and `newgidmap`, which accept only the ranges listed in `/etc/subuid` and `/etc/subgid`, then writes the byte that lets Bubblewrap continue. Bubblewrap also continues at end of file, so Sable kills it instead when a map fails. The service runs in its own process group, so Ctrl-C at the terminal reaches only the sandbox.

Podman reads `_CONTAINERS_USERNS_CONFIGURED` and `_CONTAINERS_ROOTLESS_UID/GID` and uses the namespace as is. A generated `storage.conf` keeps its images in the bound `containers/storage`. The sandbox gets the `containers/api` directory read-only at `/run/sable/containers`, right after the private `/run`, and the client variables. The stop command runs `podman --remote` on the host with its own `HOME` and `XDG_RUNTIME_DIR` under `containers/client`, so it never creates `$XDG_RUNTIME_DIR/libpod`, which later sandboxes would see read-only. Killing the outer `bwrap` makes `--die-with-parent` kill the namespace's init, and the kernel then kills every container. `sbl rm` first runs `rm -rf` on the storage in another mapped namespace, because its files belong to subordinate IDs.

## 5. Identify and stop a launch

The unit name is shared across stores. Its description records the store directory's device and inode, launch mode and a per-launch identifier. `systemctl --user show` (`--system` as root) supplies the description, main PID, active state, invocation ID and status text. Foreground cancellation checks the launch identifier, so a failed start cannot stop an existing unit. Sable distinguishes an absent or collected unit from a failed lookup and refuses to control unknown units or another store's launch. Stop old launches before upgrading. `sbl logs` still reads journal history by unit name, not store.

The list tracks the service from startup (`running` for foreground, `detached` for background) through shutdown and hooks (`stopping`). Without an owned launch, a held runtime lock means `busy`, not a process to signal; a free lock means `stopped`. `list --plain` reads only the store.

[`stop`](../src/command/stop.rs) handles `sbl stop`, `sbl rm -f` and list actions `x`, `r` and `d`:

1. Request `systemctl --user --no-block stop` for the verified unit unless already stopping or running hooks. `KillMode=mixed` directs SIGTERM to the worker, which forwards it to the program. Track the same `InvocationID` until exit or collection.
2. Wait up to 15 seconds for program shutdown. This is a caller deadline, not a kill timer: `TimeoutStopSec=infinity` lets a program ignoring SIGTERM remain `stopping`. A timeout, control failure or replacement invocation prevents deletion or restart.
3. Once the worker reports the hook phase, wait without a deadline, even if a hook takes the lock again. A hung hook can block the caller or list indefinitely. Deletion still requires the exclusive lock. `rm -f` succeeds if a hook deleted the sandbox, but not if it was missing initially.

### Stop signals

Bubblewrap does not forward signals, and its PID namespace init ignores them. If the worker simply exited, `--die-with-parent` would kill the sandbox. Instead, [`stop_signals`](../src/utils/bwrap/stop_signals.rs) catches SIGTERM, SIGINT, SIGHUP and SIGQUIT before Bubblewrap starts. Bubblewrap reports the init's host PID and namespace inode on `--json-status-fd`. The worker opens pidfds for the init and its first child (the program), checks their PID namespace to avoid signalling recycled PIDs and forwards caught signals to the program. It keeps the lock until the init and all sandboxed processes exit.

Ctrl-C on the PTY targets its foreground process group. If that includes `bwrap`, the signal can kill Bubblewrap before the program cleans up.

### Route windows in Hyprland

The unit also identifies a launch's processes from outside. [`sbl hyprland`](../src/command/hyprland/mod.rs) reads `openwindow` events from Hyprland's event socket, asks the request socket for `j/clients` to get the window's PID, and looks for an `sbl-NAME.service` component in `/proc/PID/cgroup`. For a match, the router sends `dispatch hl.dsp.window.move({ window = 'address:0x…', workspace = 'name:sbx-NAME', follow = false })` to the Lua compositor. It accepts only hexadecimal addresses and workspace names made of sandbox name characters. It skips windows that have already closed and warns if a move fails.

## Follow one write through an overlay

Suppose `HOME=/home/ada` and the [launch profile](../README.md#launch-profiles) contains the following entries.

```yaml
match_name: '^demo$'
layout:
  extra:
    - {type: tmpfs, dst: "~"}
    - {type: overlay, src: ~/src/app, dst: ~/work/app}
```

When you run `sbl demo -p ./profile.yaml` with a new sandbox name, the first entry covers the home directory with temporary storage. The next reads its source from the host and mounts it inside that temporary home. With the default store, [`Sandbox::prepare_layers`](../src/store.rs) prepares the two backing directories. Sable passes these arguments to `bwrap`.

```sh
--tmpfs /home/ada \
--overlay-src /home/ada/src/app \
--overlay /workspaces/demo/upper/home/ada/src/app \
          /workspaces/demo/work/home/ada/src/app \
          /home/ada/work/app
```

Editing `~/work/app/main.rs` writes to `upper/home/ada/src/app/main.rs` under the sandbox directory. Sable keys the layers by **host source**, so `diff` and `merge` refer to `/home/ada/src/app/main.rs`. Reopening `demo` reuses that change over the live host directory. A file written directly to `~/notes.txt` disappears with the tmpfs. A writable `bind` would write directly to the host.

The [change browser](../src/command/changes_view/mod.rs) of `sbl diff NAME` and `sbl merge NAME` maps that path back for display. [`Mapping`](../src/command/changes_view/mapping.rs) resolves the saved entries with `entry_step`, like `sbl layout view`, and keeps the overlays in launch order. A host path takes the destination of the overlay with the most specific source, so `/home/ada/src/app/main.rs` shows as `~/work/app/main.rs`. The reverse lookup, used to merge a sandbox directory, takes the deepest destination and, at one destination, the last overlay applied. Overlays of nested sources share their layers, so one change can appear at several destinations; the browser shows one. [`changes::scan`](../src/changes.rs) stays the only reader of `upper/`, and the browser keeps both paths of each change. The tree is a [`PathTree`](../src/command/tui/tree.rs), shared with the layout view and rebuilt from the scanned entries for each key; only its folds and cursor persist. Merging from it goes through [`Merger`](../src/command/merge.rs), which `sbl merge` uses as well; the browser opens the sandbox and builds one for each scan and each commit, so it holds the lock (unless it bypasses a busy one) only while it merges: `pending` scans and checks one filter, `recheck` scans again after the confirmation and refuses if the changes moved, and `commit` applies them and moves the conflict baseline only for a full merge. For `m`, the browser scans the selected subtree again rather than reusing the rows it shows, because a filtered scan compares with the live host.

`M` uses the same [Merge popup](../src/command/changes_view/tui.rs) as `m`, but its [Host field](../src/command/changes_view/destination.rs) is editable. It defaults to the sandbox directory. The Sandbox row stays fixed while the Host field changes, including when returning from the inline preview with `e`. For example, choosing `/tmp/review` on `~/work/app` copies the edit to `/tmp/review/main.rs`. The [copy operation](../src/command/merge/copy.rs) retains the upper path and the displayed relative name of each selected file. It checks the source selection and destination before previewing and again after confirmation, then groups the files into relative rsync manifests. This also handles a sandbox subtree spanning multiple overlay sources. Unlike `m`, it neither removes host paths for whiteouts nor updates the merge baseline.
