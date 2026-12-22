# How Sable launches a sandbox

`sbl demo bash` and `sbl launch demo bash` take the same path through the [CLI](../src/cli/types.rs) and [command dispatcher](../src/command/mod.rs). The name `demo` identifies persistent state. Each invocation starts a **new Bubblewrap process**.

Two functions divide the work. [`LaunchPlan::prepare_sandbox`](../src/command/launch/launch_plan.rs) returns a locked `Sandbox` and a plan describing what to mount. [`launch::run`](../src/command/launch/run.rs) combines the plan with the current session through the [mount sequence](../src/command/launch/mount_sequence.rs), builds the `bwrap` command and waits for it to exit.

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
    Ready --> Run["Run bwrap"]
    Run --> Exit["Exit and release lock"]
```

**First launch.** Profile validation and interactive selection happen before creating the sandbox directory. Cancelling the picker leaves no sandbox behind. The [store](../src/store.rs) then creates the sandbox and its layer directories. Sable saves the plan before starting Bubblewrap, so a failure to start the program can leave a saved sandbox.

**Reopen.** Sable skips profile selection, the picker and automatic mount discovery. It ignores `-p` with a notice. A busy lock, unreadable config or missing required source stops the launch. Sable never falls back to a newly discovered layout for an existing name.

**Change the saved mounts.** [`sbl layout`](../src/command/layout/mod.rs) lists both `mounts` and `extra` from the saved plan but edits only `extra`. `view` reads the file through `Store::inspect_config` without taking the lock: a config is only ever published by renaming a complete file, so a running sandbox never exposes a partial one. It uses the launcher's `entry_step` to resolve automatic entries relative to `plan.root` and explicit entries relative to `/`, then sorts destinations with parents first and ties in mount order. With interactive stdin and stdout, the [Ratatui browser](../src/command/layout/view/tui.rs) shows a [collapsible tree](../src/command/layout/view/tree.rs) with three levels initially visible below `/`. Pressing `s` cycles through Full, Extra (explicit entries) and AutoMounts (automatic entries). The [`f` checklist](../src/command/layout/view/filter.rs) filters resolved mount types across all three sources. Applying it rebuilds the trees from the same snapshot without reading or writing the config. Each tree adds missing parents for navigation after filtering, so a hidden mount can still appear as an untyped parent of a matching entry. A saved `ParentDirectory` has a `dir` label, unlike these implicit parents. `--plain` or redirected input or output selects the [numbered table](../src/command/layout/mount_table.rs) instead.

The [editor](../src/command/layout/view/editor.rs) waits for input without a lock. The `a` dialog [suggests folders](../src/command/layout/view/editor/folders.rs) under `/` for host sources and under `plan.root` for sandbox destinations. It reads only the current directory and filters its cached names as the prefix changes. Suggestions do not model live mounts or require destinations to exist. The initial `/` is a prompt, not a request to mount over the sandbox root. Submission uses the same validation as `layout add`. `d` asks for confirmation before removing the exact selected explicit entry, using its original index rather than the sorted display position. Under the lock, removal checks that the saved explicit entries still match the snapshot. If they changed, it refuses the stale selection. Each successful edit reloads the tree.

`add` and `remove` hold a separate config lock from reading the plan through replacing it. They lock the sandbox directory because replacing `config.yaml` changes its inode. Sandbox deletion takes both the runtime and config locks. A running sandbox holds only the runtime lock and keeps its current mounts. A concurrent launch reads either the old or the new plan.

`add` turns the command line into a `layout.extra` entry, expands it with `extra::append` and validates the whole explicit layout as a launch would. It then refuses a source around the store, and any mount for which `Layout::left_to_explicit_mounts` names a path an automatic overlay still covers: discovery would have split that overlay, and the saved automatic mounts are never rediscovered. `config::replace` then renames the new config over the old one. The CLI command `layout remove` searches the saved entries in reverse mount order for the exact sandbox destination. It drops only the last matching entry and replaces the config without checking sources, which the next launch rechecks anyway. Removal only shrinks the set of discovery exclusions, so it needs no overlay check.

## 2. Turn a profile into a plan

```mermaid
flowchart TD
    Choice["Selected profile file"] --> Parse["Parse and normalize"]
    Parse --> Profile["Profile"]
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
    Profile -->|root, env, no_net, no_dbus, expose_layout, containers, ch_dir, exec, hooks| Plan
    Argv["Program given at creation"] -->|replaces exec| Plan
```

- [`profile::resolve`](../src/command/launch/profile/mod.rs) selects an explicit profile or scans `$XDG_CONFIG_HOME/sable/profile.d/*.yaml` in filename order. The scan reads only `match_name` into `ProfileForSelect` and skips unreadable or invalid candidates. Sable fully parses the selected file, expands supported `~` prefixes and canonicalizes `layout.auto.root`. With no match, the default is an overlay policy rooted at `/`.
- [`extra::expand`](../src/command/launch/extra.rs) resolves explicit entries in profile order. XDG program names and [picker](../src/command/launch/picker.rs) selections become concrete paths. The plan excludes hidden paths, picker roots and the sandbox store from automatic discovery.
- [`Mounts::discover`](../src/utils/mounts.rs) combines directory listings with `/proc/self/mountinfo`. It descends around nested mounts and exclusions so a parent mount cannot accidentally include a hidden child. The automatic policy changes only overlay-eligible directories. Other ordinary directories use read-only binds.

The [config serializer](../src/command/launch/config.rs) writes its own YAML format. The input profile describes choices. The saved config records their results.

Profiles accept a program string or an argument list. Saved `exec` and hook commands always use argument lists. Both parsers construct a checked [Argv](../src/command/argv.rs) before dispatch: the program must be nonempty and no argument may contain a NUL byte. Invalid saved commands stop a reopen even if the caller supplies a program override. Removal treats them like any other damaged config: warn and skip the hook.

| Lifetime | Data | Used for |
| --- | --- | --- |
| Saved in `config.yaml` | `root`, `mounts`, `profile` (the plan's `extra`), `no_net`, `no_dbus`, `env`, `hooks`, and `expose_layout`, `containers`, `ch_dir` and `exec` when set. `exec` holds the program given at creation, or else the profile's | Rebuild the same ordered mounts and settings on reopen |
| Stored under the sandbox directory | `upper/` and `work/`, and `containers/` with `containers: true` | Keep overlay changes, OverlayFS working directories, and the Podman service's images, volumes and socket |
| Recomputed each run | Command-line program, translated working directory, inherited environment, runtime sockets and available devices | Connect the saved plan to the current session |

## 3. Build and execute the Bubblewrap command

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
    Note over Cmd,Child: Stop signals sent to sbl go to the program
    Child-->>Cmd: Exit status
    Cmd-->>Run: Return status once the sandbox is gone
```

When Sable finds the program's PID on the status pipe, it starts the `post_launch` commands on their own thread. After Bubblewrap returns, [`launch::run`](../src/command/launch/run.rs) releases the sandbox lock, waits for `post_launch`, then runs `post_stop` with the exit status. [`hooks`](../src/command/hooks.rs) runs each hook's commands in order on the host, and only warns when one fails. `sbl rm` reads `post_delete` from `config.yaml` before deleting the sandbox and runs it afterwards. `sbl rm -f` first stops a running sandbox with [`stop`](../src/command/stop.rs), shared with the list table: it stops a detached sandbox's service or sends SIGTERM to the lock holders, then waits up to 15 s for the lock. Since a launch releases the lock before `post_stop`, `stop` keeps the pidfds of the processes it signalled and then polls them, without a time limit, until they exit, so removal never races the hook. A sandbox the hook deleted counts as stopped, and `sbl rm -f` then succeeds without deleting anything. A missing config means no hook, and a damaged one is reported without blocking removal.

Sable sets up `/proc` and `/dev`, then mounts tmpfs at `/tmp` and `/run` before adding session sockets. With `expose_layout`, [`layout_file::render`](../src/command/launch/layout_file.rs) describes every other assembled step, the hidden paths and the network, and Sable inserts that text right after the `/run` tmpfs as a read-only in-memory file at `/run/sable/layout`, named by `SANDBOX_LAYOUT`. Placing it there means no later mount can make its parent read-only and fail the launch. With `no_dbus`, it limits runtime sharing to Wayland and audio. It copies host SSH client drop-ins only when the root is `/`. Explicit mounts come last so a profile can cover a directory and then expose selected children.

Sable applies saved environment overrides, then sets `SANDBOX` to the sandbox directory on the host and `SANDBOX_NAME` to the name from the command line. `no_net` requests a private network namespace. A saved `ch_dir` becomes `--chdir` as written. Otherwise, for a working directory inside the selected root, Sable translates the path relative to that root. If an explicit mount or exclusion covers the working directory, Sable omits `--chdir` so Bubblewrap can choose a fallback. A working directory outside the selected root maps to `/`. With no program on the command line, Sable runs the saved `exec`, then `$SHELL` or `/bin/sh`. A program given on reopen is not saved.

### Podman service

With `containers: true`, [`podman_service::start`](../src/command/launch/podman_service.rs) runs before the sandbox's Bubblewrap, and [`launch::run`](../src/command/launch/run.rs) drops the returned `Service` after the program exits, before it releases the lock and runs `post_stop`. The service is a second Bubblewrap sandbox, built from the same `Step`s and [`run::apply`](../src/command/launch/run.rs), but from an empty root, with an empty environment, and as root of a new user namespace (`--unshare-user --uid 0 --gid 0 --cap-add ALL`).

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

### Stop signals

Bubblewrap does not forward signals, and the PID namespace init it creates ignores them. Without help, a SIGTERM sent to `sbl` alone would kill it, and `--die-with-parent` would then SIGKILL the sandbox. [`stop_signals`](../src/utils/stop_signals.rs) catches SIGTERM, SIGINT, SIGHUP and SIGQUIT before Bubblewrap starts. Bubblewrap writes the init's host PID and the namespace inode to `--json-status-fd`. Sable opens pidfds for the init and for its first child, the program, and checks that each process is in the sandbox's PID namespace so a recycled PID is never signalled. Each caught signal goes to the program. `sbl` keeps waiting, exits with the program's status, and releases the lock only once the init, and so every sandboxed process, has exited.

Ctrl-C at a terminal goes to the whole foreground process group, which includes the `bwrap` process itself. Bubblewrap dies of it, so a program that shares the group is still killed without cleaning up. Shells and other programs that run their own process group are not affected.

### Detached launches

With `--detach`, [`detach::run`](../src/command/launch/detach.rs) prepares the sandbox as in step 1, checks that there is a program to run, and releases the lock. [`systemd_service::start`](../src/command/systemd_service.rs) then runs `systemd-run --user` with the unit `sbl-NAME.service`. The service runs `sbl --sandbox-root ROOT launch NAME [-- PROGRAM...]`, which reopens the saved config and follows steps 1 to 3 under its own lock. The unit keeps the caller's working directory (`--same-dir`) and environment (`--setenv=NAME` for each variable), and turns off systemd's `$VARIABLE` expansion so arguments arrive unchanged. `KillMode=mixed` sends the stop signal to `sbl` alone, which forwards it to the program (see [Stop signals](#stop-signals)). The stop timeout still kills every process in the unit.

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
