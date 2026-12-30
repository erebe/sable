# sable

The `sbl` command runs a program on Linux in a named sandbox. By default, Bubblewrap mounts OverlayFS over eligible directories. Reuse the sandbox name to reopen the saved overlay, review changes and apply them to the host later.

This Rust implementation shares the Bash script's disk layout. It uses [linuxutils-mount](https://crates.io/crates/linuxutils-mount) to parse `/proc/self/mountinfo` when creating a sandbox and reads OverlayFS metadata directly.

## Build and try it

Use a recent stable Rust compiler, Linux with unprivileged user namespaces and OverlayFS, and a `bwrap` build with `--overlay` support. Merging also requires `rsync`.

Every launch, including a foreground shell, requires systemd 254 or later with a running user manager, `systemd-run` and `systemctl`. Root, for example under `sudo`, uses the system manager instead, and `-u` also requires `getent`. There is no direct-launch fallback. Filesystem operations such as `sbl list --plain`, `sbl diff`, `sbl merge` and `sbl rm` without `-f` don't need the manager.

**Before upgrading**, exit foreground sandboxes and stop detached ones with the old Sable. The new version won't stop launches it can't identify.

```sh
cargo build --release --locked
bin="$PWD/target/release/sbl"
"$bin" --help
```

To try it, pick an unused sandbox name and a path in your home directory.

```sh
"$bin" launch experiment sh -c 'echo hello > "$HOME/sandbox-example.txt"'
"$bin" experiment cat "$HOME/sandbox-example.txt"
"$bin" list
"$bin" diff experiment
```

Review the changes before deciding whether to merge. In a terminal, `sbl diff NAME` and `sbl merge NAME` open the [change browser](#browse-and-merge-changes). `sbl merge NAME -f PATH` applies a path without asking. Removing the sandbox discards its saved overlay and leaves any previously merged changes on the host.

```sh
"$bin" merge experiment
"$bin" rm experiment
```

## Commands

Use `sbl NAME` or `sbl launch NAME` to create or reopen a sandbox. Without a program, Sable runs the [saved program](#starting-program-and-directory) or, in the foreground only, `$SHELL` (default `/bin/sh`). To run a specific program, put it after the name and optional profile. Arguments after the program go directly to it. To run a program whose name matches a subcommand, use `sbl launch demo rm example.txt` or `sbl demo -- rm example.txt`. The command `sbl rm NAME` deletes a saved sandbox.

| Invocation | Effect |
| --- | --- |
| `sbl [launch] NAME [-p NAME_OR_FILE] PROGRAM [ARGS...]` | Create a sandbox or run a command with its saved mount layout. |
| `sbl [launch] NAME [-p NAME_OR_FILE]` | Create or reopen a sandbox and run its saved program or a shell. |
| `sbl [launch] -d NAME [PROGRAM [ARGS...]]` | [Run in the background](#run-in-the-background) and return once the service starts. |
| `sudo sbl -u USER COMMAND` | Run any `sbl` command as root with the home and profiles of `USER`. See [Launch as root with your own setup](#launch-as-root-with-your-own-setup). |
| `sbl stop NAME` | [Stop a foreground or detached sandbox](#stop-a-sandbox). |
| `sbl logs NAME [-f] [-n COUNT]` | Read the user journal (the system journal as root) for this unit name. `-f` follows new entries, `-n` limits the number of lines. |
| `sbl list [--plain]` or `sbl ls` | Show the sandboxes of the current store in a table to start, stop or delete them, or print their names. See [Manage sandboxes from the list](#manage-sandboxes-from-the-list). |
| `sbl layout view NAME [--plain]` | Browse and edit saved mounts in a tree or print a table. See [Change the mounts of a sandbox](#change-the-mounts-of-a-sandbox). |
| `sbl layout add NAME TYPE PATH [DST]` | Append an explicit mount to an existing sandbox, applied from its next launch. |
| `sbl layout remove NAME DST` or `sbl layout rm NAME DST` | Remove an explicit mount by its sandbox destination, effective on the next launch. |
| `sbl diff NAME [-f PATH] [--plain]` | Browse added (A), modified (M), deleted (D) and replaced (R) paths under an absolute path (default `/`) in the [change browser](#browse-and-merge-changes). With `--plain` or redirected stdin or stdout, print one change per line. A running sandbox can change during inspection. The browser can also merge, with `-F` and the lock bypass on by default. |
| `sbl merge NAME` | Open the [change browser](#browse-and-merge-changes) in a terminal to merge in place (`m`) or copy to a host directory (`M`). |
| `sbl merge NAME -f PATH [-F]` | Apply changes under an absolute path without asking; `-f /` applies everything. Outside a terminal, `-f` is required. `-F` or `--force` overrides timestamp conflicts. A busy sandbox is merged anyway, with a warning (see [Merge behavior](#merge-behavior)). |
| `sbl completion bash` or `sbl completion fish` | Install Tab completion for the shell. See [Shell completion](#shell-completion). |
| `sbl hyprland` | Move each window a sandbox opens to its own Hyprland workspace. See [Sandbox windows in Hyprland](#sandbox-windows-in-hyprland). |
| `sbl remove NAME` or `sbl rm NAME` | Delete the saved sandbox unless it is locked. `-f` (`--force`) first [stops the launch](#stop-a-sandbox). |

Both `diff` and `merge` accept `-f PATH` as shorthand for `--filter PATH`. Update any scripts that used `-f` for `--force` to use `-F` instead.

Only `launch` can be omitted. Use subcommands for management operations, for example `sbl list` or `sbl merge demo -f /`.

Every launch runs as a transient systemd user service, `sbl-NAME.service`. As root, it is a system service: root has no user manager under `sudo`. Sable handles profile selection, any [directory picker](#pick-directories-on-first-launch) and validation locally before starting the service. In the foreground, `sbl` waits and returns the program's exit status. It uses a pseudo-terminal if stdin, stdout and stderr are all terminals; otherwise it passes the streams through for pipes and redirection. Closing the terminal requests a stop.

### Run in the background

Use `-d` (`--detach`) to keep running after the terminal closes. There is no terminal or default shell: supply a program or use a saved one, including a profile's `exec`. Logging out can still stop the service if your user manager exits.

```sh
sbl launch -d demo my-server --port 8080
sbl logs demo -f
sbl stop demo
```

Detached output goes to the user journal; foreground output goes to the caller. Unit names are shared across stores for the same user, so two stores can't run the same name at once. Root's launches live in the system manager, so `sudo sbl stop`, `sudo sbl logs` and `sudo sbl list` only see sandboxes started as root, and your own `sbl` only sees yours. Sable won't control another store's service, but `sbl logs` reads by name alone and can show history from other stores and earlier versions.

### Launch as root with your own setup

Under `sudo`, Sable uses root's setup: profiles come from `/root/.config/sable/profile.d`, `~` means `/root` and the program gets `HOME=/root`. Name a user with `-u` (`--user`) to use that user's setup instead:

```sh
sudo sbl -u "$USER" demo
sudo sbl -u "$USER" profile check demo   # the profile that launch would get
```

`-u` takes a name or a uid and works with every subcommand. Arguments after the program still go to the program. Sable reads the account with `getent passwd` and sets:

| Variable | Value |
| --- | --- |
| `HOME`, `USER`, `LOGNAME`, `SHELL` | From the account |
| `XDG_RUNTIME_DIR` | `/run/user/UID`, or unset if the user has no such directory |
| `XDG_CONFIG_HOME` and the other XDG directories | Unchanged. If unset, as is usual under `sudo`, they default to directories in the user's home |

If the user has a runtime directory, Sable creates `/run/user` inside the sandbox as `root:root` with mode `0711`. The private `/run/user/UID` belongs to the selected user and their primary group, with mode `0700`. A program you start as that user inside the sandbox can reach the Wayland socket without a manual `chmod` or `chown`. With `dbus.enabled: true`, Sable binds the existing host runtime directory instead and leaves its permissions alone.

Every other variable, including `PATH`, stays as `sudo` passed it. `sudo` usually drops `SANDBOX_ROOT`, `WAYLAND_DISPLAY` and `SSH_AUTH_SOCK`: use `--sandbox-root`, or keep them with `sudo --preserve-env=SANDBOX_ROOT,WAYLAND_DISPLAY`.

Unlike `sudo -u`, `sbl -u` does not switch user, so it needs root and everything still runs as root:

- **The user's profiles decide what runs as root**, including hooks. Use `-u` only with a user you trust with root.
- New store entries, folders created for a profile, files written through `bind` mounts or `dbus.enabled`, and installed completion scripts belong to root. Use `sudo` for later commands on the sandbox too.
- Pass `-u` on every launch. Reopening keeps the saved mounts but takes the environment from the current command, so without `-u` the program gets `HOME=/root` again.
- `containers: true` uses root's subordinate ID ranges, so `/etc/subuid` and `/etc/subgid` must list some for root.

### Stop a sandbox

`sbl stop`, `sbl rm -f` and the list's stop, restart and delete actions request SIGTERM for the sandboxed program. If shutdown is already underway, they wait rather than signal again. They never signal a process just because it holds the sandbox lock.

- The caller waits up to 15 seconds for program shutdown. A timeout does **not** kill the service: a program that ignores SIGTERM can stay `stopping`. Sable won't delete or restart if the wait times out, service control fails or another launch replaces the original.
- Once shutdown reaches the [hooks](#hooks), the caller waits without a deadline, even if a hook takes the lock again. A hung hook can block the command or list indefinitely. `sbl rm -f` still requires the exclusive lock to delete, but succeeds if the hook already deleted the sandbox.

### Manage sandboxes from the list

In a terminal, `sbl list` shows the sandboxes in the current store. With `--plain` or redirected stdin or stdout, it prints one name per line without querying systemd.

| State | Meaning |
| --- | --- |
| `running` | Foreground launch. |
| `detached` | Background launch (`-d`). |
| `stopping` | Shutting down or finishing hooks, even if the lock is free. |
| `stopped` | No launch and the lock is free. |
| `busy` | The lock is held without a managed launch, for example by a merge or removal. |

Move with `↑`/`↓` or `j`/`k`. Press `q`, `Esc` or `Ctrl-C` to quit.

- `s` starts the saved program in the background. Without a saved program, the status line shows an error.
- `x` stops the launch, like `sbl stop NAME`.
- `r` stops the launch and starts the saved program **detached**, even after a foreground launch. Without a saved program, it leaves the launch running.
- `d` deletes the sandbox, like `sbl rm -f NAME`.
- `l` opens the [layout view](#change-the-mounts-of-a-sandbox) in any state. Quitting it returns to the list.
- `D` opens the [change browser](#browse-and-merge-changes) of `sbl diff` in any state. Quitting it returns to the list.

For stop, restart and delete, press `y` to confirm or any other key to cancel. The table reloads and the status line shows the result.

### Shell completion

`sbl completion bash` or `sbl completion fish` installs a completion script for the current user, and `--print` writes it to standard output instead. Run it again after upgrading Sable to update the script.

| Shell | Installed file | Loaded by |
| --- | --- | --- |
| bash | `$XDG_DATA_HOME/bash-completion/completions/sbl` (default `~/.local/share/...`) | bash-completion, on first use of `sbl` |
| fish | `$XDG_CONFIG_HOME/fish/completions/sbl.fish` (default `~/.config/...`) | fish, on first use of `sbl` |

Without bash-completion, bash does not read that directory. The command says so, and you can add `source <(sbl completion bash --print)` to `~/.bashrc` instead.

Tab then completes:

- subcommands and their options, and existing sandbox names wherever a `NAME` goes, including the short form `sbl NAME`. Names come from `sbl list --plain` at each Tab, using the store given by `--sandbox-root` on the command line or `SANDBOX_ROOT`.
- profile names from `$XDG_CONFIG_HOME/sable/profile.d` after `-p`, along with file paths.
- the program after the sandbox name, then its arguments using that program's own completion (in bash, this needs bash-completion).
- directories after `--sandbox-root` and `-f`/`--filter`, and user names after `-u`/`--user`.

A sandbox named `completion` must now be opened with `sbl launch completion`, as with any name that matches a subcommand.

### Sandbox windows in Hyprland

A sandbox that mounts the host's Wayland socket opens its windows next to the host's, and Hyprland cannot tell them apart. `sbl hyprland` (or `sbl hyperland`) watches Hyprland's event socket and moves each new window whose process runs in `sbl-NAME.service` to the workspace `sbx-NAME`, without switching to it. By default Hyprland creates the workspace for the first window and removes it when empty and inactive.

Start one router on the host from `~/.config/hypr/hyprland.lua`. For the current session, run `sbl hyprland` in a terminal: reloading the config does not fire the startup event.

```lua
hl.on("hyprland.start", function()
    hl.exec_cmd("sbl hyprland")
end)

-- Optional: pin one sandbox's workspace to a particular monitor.
-- hl.workspace_rule({ workspace = "name:sbx-demo", monitor = "DP-2" })
```

To **switch to the workspace at launch** instead of waiting for a window, add this optional host hook to the sandbox profile. It creates the workspace if missing, including on subsequent launches. `-i 0` selects the first Hyprland instance; adjust it if you run several sessions.

```yaml
hooks:
  post_launch:
    - - sh
      - -c
      - |
        hyprctl -i 0 dispatch "hl.dsp.focus({ workspace = 'name:sbx-$SANDBOX_NAME' })"
```

It finds the sandbox from the process's cgroup, not its environment, so a sandboxed program cannot avoid the move by changing its variables. A window that cannot be moved prints a warning and the router goes on. Run it on the host: inside a sandbox, Hyprland's sockets and other processes' cgroups are usually out of reach.

## Launch profiles

Sable looks for profiles in `$XDG_CONFIG_HOME/sable/profile.d/`, normally `~/.config/sable/profile.d/`. Sable selects a profile when it creates a sandbox. Every profile must include a valid `match_name` regular expression, even when selected with `-p`.

- `sbl demo -p development` selects `development.yaml` in that directory regardless of its `match_name`.
- `sbl demo -p ./profile.yaml bash` reads a specific file. A relative or absolute path works with both `-p` and `--profile`.
- `sbl dev-42 bash` scans `*.yaml` files in ascending filename order. The first `match_name` regular expression that matches `dev-42` wins. Sable checks only `match_name` during the scan and validates the remaining fields of the first matching profile. A missing directory or no match leaves the default mounts in place.

Automatic selection skips unreadable files, malformed YAML and missing or invalid `match_name` values. Errors in the selected profile still stop launch, including when you select it with `-p`.

A profile can build on reusable pieces with `import`. See [Compose profiles from partials](#compose-profiles-from-partials).

For example, save this as `10-development.yaml` in the profile directory to select it for names like `dev-42`. Use `^` and `$` to match the whole name. A later `99-default.yaml` with `match_name: '.*'` can provide a fallback.

```yaml
match_name: '^dev-[0-9]+$'
no_net: true
env:
  EDITOR: nvim
  RUST_LOG: info
  BUILD_LABEL: "dev build"
layout:
  extra:
    - type: tmpfs
      dst: /workspace
```

Two optional settings control isolation. A profile can omit `layout` if it only configures isolation or environment variables.

- `no_net: true` creates a private network namespace.
- `dbus.enabled: true` binds the host's whole `$XDG_RUNTIME_DIR` writable: the D-Bus session bus and the sockets of systemd, gpg-agent and the compositor, among others. By default, only Wayland and audio are shared.

```yaml
dbus:
  enabled: true
```

**Enable it only for programs you trust.** Through the session bus, a program can ask the host's systemd to run commands outside the sandbox, even with `no_net: true`. It can also replace or delete any host socket in the runtime directory. Without it, desktop notifications, portals (including screen sharing) and the keyring are unavailable. So is gpg-agent, which signs commits and may serve your SSH keys. To share only gpg-agent, mount its sockets instead:

```yaml
layout:
  extra:
    - type: ro-bind
      src: /run/user/1000/gnupg
```

See [Describe the sandbox to its program](#describe-the-sandbox-to-its-program) for `expose_layout` and [Run containers](#run-containers) for `containers`, two top-level booleans.

Both settings default to `false` and are saved with the sandbox. Without a profile, Sable uses the same defaults. The environment variables `SANDBOX_NO_NET` and `SANDBOX_NO_DBUS` have no effect.

The optional `env` mapping sets environment variables for the sandboxed program. Values are literal, so `$HOME` stays unexpanded. Use `KEY: ""` for an empty value. Sable always sets `SANDBOX` to the host path and `SANDBOX_NAME` to the sandbox name, overriding any profile values for these keys.

The sandboxed program starts from an empty environment. On each launch it inherits only these variables from the caller, when they are set:

- identity and shell: `HOME`, `USER`, `LOGNAME`, `SHELL`, `PATH`
- terminal and locale: `TERM`, `COLORTERM`, `LANG`, `LANGUAGE` and every `LC_*` variable
- session sockets: `XDG_RUNTIME_DIR`, `DBUS_SESSION_BUS_ADDRESS`, `SSH_AUTH_SOCK`
- Wayland desktop: `WAYLAND_DISPLAY`, `XDG_SESSION_TYPE`, `XDG_CURRENT_DESKTOP`, `MOZ_ENABLE_WAYLAND`, `LIBVA_DRIVER_NAME`

X11 is not shared, so `DISPLAY` and `XAUTHORITY` are not inherited.

The optional `inherit_env` list adds host variables to these, for example `inherit_env: [GOPATH, EDITOR]`. Names must be valid shell names. Variables that systemd sets for each service, such as `NOTIFY_SOCKET`, are refused.

Saved `env` assignments override inherited values, and `SANDBOX` and `SANDBOX_NAME` override both. Sable skips an inherited variable whose value is not UTF-8, with a warning, and passes names, not values, on the `systemd-run` command line. **Avoid secrets in `env`** because Sable stores these values in plain text in `config.yaml` and passes them as Bubblewrap arguments.

### Describe the sandbox to its program

With `expose_layout: true`, each launch writes a description of the sandbox's mounts to the read-only file `/run/sable/layout` and sets `SANDBOX_LAYOUT` to that path. A program inside, such as a coding agent, can read it to tell which paths are copy-on-write, shared with the host, read-only or temporary, instead of relying on a hand-written list.

```console
$ sbl dev-42 sh -c 'grep -v "^#" "$SANDBOX_LAYOUT"'
network   shared
hidden    /workspaces
tmpfs     /
proc      /proc
...
overlay   /home/erebe/work/sable  /home/erebe/progs/sable
bind      /home/erebe/.cargo      /home/erebe/.cargo
```

The file starts with a legend. Each line gives a type, the sandbox path and, where there is one, the host source, in the order Sable applies them, so a later line at or above a path replaces earlier ones. `hidden` lines list host paths left out of the sandbox, including the store, and `network` says whether the sandbox shares the host's network. Session mounts such as `/tmp`, runtime sockets and GPU devices are included. `ro-data` lines are read-only files whose content Sable supplies, such as the empty `/etc/subuid` and `/etc/subgid`.

The setting defaults to `false` and is saved with the sandbox. The file reveals host paths, such as overlay sources and the store, to the sandboxed program.

### Run containers

With `containers: true`, each launch starts a private Podman service for the sandbox, so its tests can start services such as Postgres. The sandbox gets the service's API socket at `/run/sable/containers/podman.sock`, and `CONTAINER_HOST` and `DOCKER_HOST` point to it, so `podman`, the Docker CLI and testcontainers use it without configuration.

```yaml
match_name: '^dev-[0-9]+$'
containers: true
```

```sh
sbl dev-42 sh -c 'podman run -d -p 127.0.0.1:5432:5432 -e POSTGRES_PASSWORD=test postgres:17-alpine && cargo test'
```

The service runs outside the sandbox, in its own Bubblewrap sandbox, as root of a user namespace that Sable maps with your subordinate ID ranges. Sable writes the maps from the host with `newuidmap` and `newgidmap`, which `no_new_privs` disables inside a sandbox. Container users such as Postgres's UID 70 therefore exist, and appear on the host in your range, for example UID 100069. Podman running inside the sandbox itself only gets your own ID, so images that switch users fail there.

The service starts from an empty root that holds only `/usr`, `/etc` and `/sys` read-only, private `/proc`, `/dev`, `/tmp` and `/run`, the DNS resolver directory, `/dev/net/tun` and the sandbox's own container storage. **Containers cannot bind-mount host paths**: your home, the store and the sandbox's files do not exist for the service, so `-v ~/data:/data` fails. Use named volumes, or copy files in with `podman cp`. The service has its own PID, IPC and hostname namespaces, and its capabilities only count inside namespaces it owns, so options such as `--privileged` or `--pid=host` reach only the service.

The service shares the host's network, like a sandbox without `no_net`, so pulls work and published ports are reachable from the sandbox at `127.0.0.1`. Publish with `-p 127.0.0.1:PORT:PORT`: a bare `-p PORT:PORT` listens on every interface of the host. A container started with `--network=host` shares the host's network. Containers get no CPU or memory limits. `containers` together with `no_net` is rejected.

Images and volumes persist in `$SANDBOX_ROOT/NAME/containers/` between launches and are deleted with the sandbox. When the program exits, Sable stops the containers (`podman stop --all`, 10 seconds each), then the service, which ends every process left in its namespace. The service's output goes to `containers/service.log`. It needs `podman`, and `newuidmap`, `newgidmap` and `getsubids` from shadow, on the host, and ranges for your user in `/etc/subuid` and `/etc/subgid`. A missing tool or range stops the launch. Like the other settings, `containers` is saved with the sandbox and defaults to `false`.

### Starting program and directory

Two optional top-level fields choose where and what the sandbox starts. Both are saved with the sandbox and reused on reopen.

```yaml
match_name: '^dev-[0-9]+$'
ch_dir: ~/work
exec: [nvim, .]
```

- `ch_dir` is the directory to start in, as an absolute sandbox path. A leading `~` expands to your home directory. It replaces the usual translation of the current host directory, so the directory must exist inside the sandbox or Bubblewrap fails to start.
- `exec` is the program to run when the command line names none. A string names a single program and is never split. Use a list to pass arguments, for example `exec: [bash, -l]`.

When you create a sandbox with a program on the command line, Sable saves it in `config.yaml` in place of the profile's `exec`. Reopening without a program runs the saved one again, so `sbl demo herdr server` followed later by `sbl demo` starts `herdr server` both times. A program given on reopen runs once and leaves the saved one unchanged. Non-UTF-8 arguments reach the program unchanged but cannot be saved; Sable prints a notice. A program on the command line still starts in `ch_dir`.

### Hooks

The optional `hooks` mapping runs commands on the host after a sandbox event. Each hook is a list of commands. Like `exec`, a command is a program, or a list holding a program and its arguments, so a hook with one command still needs the outer list. Strings are never split or passed to a shell, so use `[sh, -c, '...']` for shell syntax.

```yaml
match_name: '^dev-[0-9]+$'
hooks:
  post_launch:
    - [notify-send, 'sandbox started']
  post_stop:
    - [sh, -c, 'sbl diff "$SANDBOX_NAME" > ~/"$SANDBOX_NAME".diff']
    - [notify-send, 'sandbox stopped']
  post_delete:
    - [sh, -c, 'rm -rf ~/.cache/sandboxes/"$SANDBOX_NAME"']
```

Sable runs a hook's commands in order, each one after the previous has exited. A failing command does not stop the next ones.

- `post_launch` runs once the sandbox is set up and its program has started. Its commands run alongside the program without delaying it, and `sbl` waits for them before exiting. It runs on every launch, not only the first. A program that exits within a few milliseconds can finish before Sable sees it start, and then `post_launch` does not run.
- `post_stop` runs after the program and every other sandboxed process have exited, for any reason: a normal exit, a crash, Ctrl-C or `sbl stop`. Sable releases the sandbox lock first, so the hook can run `sbl diff`, `sbl merge` or `sbl rm` on the sandbox. `sbl stop`, `sbl rm -f` and the list's stop, restart and delete wait for the hook to finish before going on.
- `post_delete` runs after `sbl rm` has deleted the sandbox.

Hooks run outside the sandbox, as you, in the directory where you ran `sbl`. `post_delete` runs with the environment of `sbl rm`. `post_launch` and `post_stop` run in the launch service, with the systemd service manager's environment plus the variables the sandbox inherits. Sable adds `SABLE_HOOK` (the hook's name), `SANDBOX_NAME`, `SANDBOX` (the sandbox's host directory, already deleted for `post_delete`) and `SANDBOX_ROOT` (the store). `post_launch` also gets `SANDBOX_PID`, the host PID of the sandboxed program. `post_stop` also gets `SANDBOX_EXIT_STATUS`, the status `sbl` exits with. A hook cannot undo its event: when a command fails, Sable prints a warning and keeps its own exit status. `post_launch` and `post_stop` run in the launch service, so their output follows the program's. `post_delete` runs with the removal command.

Like the other settings, hooks are saved in `config.yaml` when the sandbox is created and reused on reopen. Editing the profile later does not change existing sandboxes.

`exec` and each hook command must name a nonempty program. Arguments may be empty, but neither the program nor its arguments may contain a NUL byte. An empty hook list (`[]`) runs nothing. An empty command inside it (`[[]]`) is invalid. If a saved command is invalid, Sable refuses to reopen the sandbox. `sbl rm` warns and skips `post_delete` but still removes the sandbox.

The `layout` mapping has three optional fields. Sable excludes paths in `hide.src` during discovery, applies `auto` to eligible directories, then applies the mounts in `extra` in the order listed. This example makes automatic mounts read-only and exposes selected paths inside a temporary home directory.

```yaml
match_name: '^demo$'
layout:
  auto:
    type: ro-bind
    root: /
  hide:
    src: [/boot, /mnt, /srv]
  extra:
    - type: tmpfs
      dst: "~"
    - type: overlay
      src: [~/toto, ~/tools]
      dst: [~/current/toto, ~/current/tools]
    - type: bind
      src:
        - ~/shared
        - ~/.cargo
    - type: ro-bind
      src: ~/.config
    - type: file
      src: ~/template.txt
      dst: ~/notes.txt
```

Save the profile as `profile.yaml` and adjust the paths for your machine. The launcher reads each `src` on the host even when an earlier mount hides it inside the sandbox.

In `layout.extra`, each `src`, `dst` and `user` path must resolve to an absolute path without `..`. Sable expands a leading `~/` using the host's `HOME` when creating the sandbox. Quote `"~"` for the home directory itself because YAML treats a bare `~` as null. Shell variables and `~username` are unsupported.

`${SANDBOX_NAME}` in a `layout.extra` path is replaced with the sandbox name, so a profile shared by many sandboxes can give each one its own host folder. It works anywhere in `src`, `dst` and `user`, such as `~/cache-${SANDBOX_NAME}`. Other `${...}` and a bare `$SANDBOX_NAME` stay literal, and the other path fields, such as `ch_dir` and `hide.src`, don't support it. When Sable creates a sandbox, it creates each missing `overlay`, `bind` or `ro-bind` source that contains the placeholder, with its parents. A `file` source or a `user` root must already exist. The saved config records the resulting paths, so a reopen uses the same folder and fails like any other launch if it was deleted. If a later check stops the creation, the empty folder stays. `sbl profile check NAME` lists the folders a launch would create under `layout.create`, and creates none.

```yaml
match_name: '^dev-'
layout:
  extra:
    - type: bind
      src: ~/.cache/sandboxes/${SANDBOX_NAME}
      dst: ~/.cache
hooks:
  post_delete:
    - [sh, -c, 'rm -rf ~/.cache/sandboxes/"$SANDBOX_NAME"']
```

`layout.auto.root` selects the host directory that appears as `/` in the sandbox. It defaults to `/`. Use an existing absolute directory or a path starting with `~/`. For example, with `root: /home`, the host path `/home/example` appears at `/example`. A working directory inside the root is translated the same way. Outside it, commands start at `/`.

An alternate root must supply the program and its libraries, either in the directory itself or through `layout.extra`. Sable still sets up runtime filesystems and session mounts. Paths in `hide.src`, `extra.src`, `diff` and `merge` refer to the host. An explicit `dst` refers to the sandbox.

`layout.auto.type` affects only automatically discovered directories on filesystems that Sable considers overlayable. Other filesystems stay read-only. If you specify `layout.auto`, it must be a mapping with a `type` field. Omitting `auto` entirely selects `overlay` with root `/`. Sable saves the root and resolved mounts when it creates a sandbox.

| `layout.auto.type` | Effect |
|---|---|
| `overlay` (default) | Writes go to the sandbox and can be reviewed with `diff` and applied with `merge`. |
| `ro-bind` | The sandbox can read host files. Writes through these mounts fail. |
| `bind` | **Writes and deletions affect the host immediately.** They bypass `diff` and `merge`. |

Both `src` and `dst` accept a single path or a nonempty list. The launcher pairs paths in order, so the two fields must contain the same number of paths when both are given. Omit `dst` to keep each source at its original path.

`layout.hide.src` accepts a single absolute path such as `/srv` or a nonempty list. Each exclusion covers the path and its descendants. Missing paths are harmless. Explicit mounts can still expose a hidden path.

The following mount types are available under `layout.extra`.

- `tmpfs` mounts an empty writable directory at each `dst` (`src` is an alias). Its contents disappear on exit.
- `overlay` gives the sandbox a copy-on-write view of an existing host directory. Changes are saved under the original source path. Use that path with `diff -f` and `merge -f`.
- **`bind` shares a writable host path.** Writes and deletions affect the host immediately. Only use profiles you trust.
- `ro-bind` shares a host file or directory read-only.
- `file` copies a regular host file to `dst` on each launch. Place the copy under `tmpfs` for a disposable copy. In an overlay, it becomes a saved change. Under a writable `bind`, the copy writes to the host and the launcher rejects copying a file onto itself.

```sh
sbl demo -p profile.yaml bash
sbl demo
sbl demo ls /home/erebe/current
sbl diff demo -f /home/erebe/toto
```

### Reopen a sandbox

The first launch saves the discovered filesystem layout and the resolved profile in `$SANDBOX_ROOT/NAME/config.yaml`. This includes the mount order, XDG paths, picker selections and their destinations. Later launches reuse those mounts and overlay changes even if the original profile changes or disappears. Passing `-p` again prints a notice and leaves the saved layout unchanged. To change the explicit mounts, use [`sbl layout`](#change-the-mounts-of-a-sandbox). Use a new name for a different automatic layout.

Each launch starts a new process. Temporary filesystems start empty. The launcher refreshes desktop sockets, GPU access, DNS and OpenSSH configuration for the current session. It also covers `/etc/subuid` and `/etc/subgid`, when the sandbox root has them, with empty read-only files: Bubblewrap's `no_new_privs` stops the setuid `newuidmap` and `newgidmap` from working, and with no ranges listed, tools such as rootless Podman map only your own ID instead of failing. An explicit mount of either file in `layout.extra` restores it, and `layout.hide.src` leaves it out. If a mount hides your working directory, Bubblewrap chooses a fallback directory. A missing required source or unreadable layout stops the launch.

During development, the `config.yaml` format may change. If a saved layout is incompatible, use a new sandbox name.

### Change the mounts of a sandbox

`sbl layout view NAME` opens the saved sandbox layout as a tree. It shows three levels below `/` by default: `/a/b/c` is visible, but its children are collapsed. The right columns show each entry's origin (`auto` or `explicit`) and type. Select a row to see its sandbox destination and host source or symlink target. `dir` means Sable creates a directory, `ro-bind?` is an optional read-only bind, and rows without a type only group children.

- **s** cycles the source: **Full** (both groups), **Extra** (explicit entries from `layout.extra` and later additions) and **AutoMounts** (automatic entries saved at creation). Each source remembers its selection and collapsed branches.
- **f** opens the mount type filter. Move with **↑/↓** or **k/j**, use **Space** to toggle individual types, and press **Enter** to apply or **Esc** to cancel. Inside the filter, **a** selects all types or clears them if all are selected. The selection applies across sources until you quit.
- **a** adds an explicit mount. Choose the type with **←/→** and press **Enter** to advance. Each path starts at `/`. Type to narrow the folder suggestions, move with **↑/↓**, and press **Tab** or **→** to complete a folder and see its children. Type `.` to include hidden folders. You can also type a file name or a new destination directly. **Shift+Tab** goes back; **Enter** on the last field saves. For `tmpfs`, enter only the destination. Otherwise, leave the destination untouched to reuse the source path.
- **d** asks to delete the selected explicit mount. Press **y** to confirm. Even if several mounts share a destination, only the selected entry is removed. **Esc** cancels either dialog.
- **↑/↓** or **k/j** move between visible rows. **PgUp/PgDn** move a page; **g/G** jump to the first or last row.
- **←/→** or **h/l** collapse or expand a directory, then move to its parent or first child. **Enter** or **Space** toggles a branch.
- **q** or **Esc** quits.

The tree reads the saved config without locking the sandbox and refreshes after each edit. Edits apply on the next launch, even if the sandbox is running now. It shows saved entries, not live mounts: session-only mounts are omitted, and entries covered by later mounts still appear. Sorting by destination only affects the display: Sable still applies mounts in their saved order.

Use `--plain` to print both groups in a numbered table. Sable also uses this format when stdin or stdout is redirected. Tabs and newlines in paths are escaped (`\t`, `\n`).

```console
$ sbl layout view demo --plain
1  auto      symlink  /bin                      usr/bin
2  auto      overlay  /etc                      /etc
3  auto      dir      /home
4  explicit  tmpfs    /home/erebe
5  explicit  ro-bind  /home/erebe/.config       /home/erebe/.config
6  explicit  overlay  /home/erebe/current/toto  /home/erebe/toto
```

`sbl layout add NAME TYPE PATH [DST]` appends a mount after the existing ones, like a new last entry of `layout.extra`. `TYPE` is one of the `layout.extra` types: `tmpfs`, `overlay`, `bind`, `ro-bind` or `file`. `PATH` is the host source, or the sandbox destination for `tmpfs`, and `DST` defaults to the source path. Both must be absolute paths without `..`. The `user` picker and `xdg` lists are only available in profiles.

```sh
sbl layout add demo tmpfs /scratch
sbl layout add demo ro-bind "$HOME/data" /data
sbl layout add demo file "$HOME/template.txt" /scratch/notes.txt
```

`sbl layout remove NAME DST` (or `rm`, `delete`) takes the absolute sandbox destination shown by `sbl layout view`, not the row number or host source. Only explicit mounts can be removed. If several share that destination, Sable removes only the last one applied. Mounts below that path and all other entries keep their saved order. It does not check the remaining sources, so it also removes a mount whose source has disappeared. The next launch checks them as usual. Removing an `overlay` keeps the changes saved under its source path, and `diff` and `merge` still see them. Automatic mounts that Sable left out for the removed mount at creation stay out, so its destination can become an empty directory.

```sh
sbl layout rm demo /data
```

You can `add` or `remove` mounts while the sandbox runs. The saved list changes immediately, but the running sandbox keeps its mounts until it exits. The next launch uses the new layout. If another edit or sandbox deletion holds the config lock, the command reports the config as busy. The automatic mounts discovered at creation stay as saved. Sable checks the new mount as it would on launch, and also refuses:

- a source that contains or lies inside the sandbox store, which would let the sandbox read or edit its own config.
- a mount that an automatic overlay already shares overlay layers with. At creation, Sable splits the automatic overlays around an explicit mount that covers an overlay source, such as an `overlay` mounted at its own path. With the default `overlay` policy, such a path already has the same copy-on-write behavior. Otherwise, put the mount in a profile for a new sandbox.

### Pick directories on first launch

Use `user` in place of `src` or `xdg` on an `overlay`, `bind` or `ro-bind` entry. Supply one directory such as `~/progs` or a nonempty list. Each entry opens one Ratatui picker for the immediate subdirectories of all its roots. Files and symlinks are skipped.

```yaml
match_name: '^demo$'
layout:
  extra:
    - type: tmpfs
      dst: /home/erebe
    - type: overlay
      user: [/home/erebe/progs, /home/erebe/projects]
      dst: /home/erebe/work
    - type: ro-bind
      user: /home/erebe/Documents
```

Type to fuzzy search, move with **↑/↓**, and mark multiple folders with **Space** or **Tab**. Marks survive filtering. **Ctrl-U** clears the filter. **Enter** accepts the marked folders or the highlighted folder if none are marked. **Ctrl-D** skips the entry. **Esc** or **Ctrl-C** cancels the launch before opening the sandbox. Selection requires a terminal on stdin and stderr. An empty set of candidates is skipped.

A single `dst` applies to every selection. Selecting `/home/erebe/progs/sable` above mounts it at `/home/erebe/work/sable`. Two selections in one picker cannot share a destination. Without `dst`, selected folders keep their original paths.

The launcher omits the source roots from automatic mounts. Other explicit mounts can still expose those paths. Reopening skips the picker. Saved overlay changes stay associated with the original host paths.

### XDG program directories

For `overlay`, `bind` and `ro-bind`, use an `xdg` list of program names in place of `src` and `dst`.

```yaml
match_name: '^demo$'
layout:
  extra:
    - type: tmpfs
      dst: /home/erebe
    - type: overlay
      xdg: [fish, nvim]
    - type: ro-bind
      xdg: [fontconfig]
```

For each name, the launcher mounts the existing configuration, data, state and cache directories at their original paths. For Fish the defaults are `~/.config/fish`, `~/.local/share/fish`, `~/.local/state/fish` and `~/.cache/fish`. Absolute values of `XDG_CONFIG_HOME`, `XDG_DATA_HOME`, `XDG_STATE_HOME` and `XDG_CACHE_HOME` override these roots.

Expansion happens in place, in program order. Missing directories are skipped. To expose only one directory, use an explicit `src`.

### Compose profiles from partials

A partial describes one reusable piece of a sandbox, such as everything fish needs, in `profile.d/partials/NAME.yaml`. A profile lists the partials it wants in `import`, so it can stay a short, high-level description:

```yaml
# profile.d/10-development.yaml
match_name: '^dev-[0-9]+$'
expose_layout: true
import: [empty-home, fish, nvim]
layout:
  extra:
    - {type: overlay, user: ~/progs, dst: ~/work}
```

```yaml
# profile.d/partials/empty-home.yaml
layout:
  extra:
    - {type: tmpfs, dst: "~"}
```

```yaml
# profile.d/partials/fish.yaml
env: {SHELL: /usr/bin/fish}
layout:
  extra:
    - {type: overlay, xdg: [fish]}
```

A partial may set `import`, `env`, `inherit_env`, `layout.hide`, `layout.extra` and `hooks`, with the same syntax as in a profile. Settings a sandbox has only once, `match_name`, `no_net`, `dbus`, `expose_layout`, `containers`, `ch_dir`, `exec` and `layout.auto`, belong in the profile and are rejected in a partial. Partials can import other partials. Their names are file names without `.yaml`, made of letters, digits, `_`, `-` and `.`. Sable reads partials from the profile directory, even for a profile given with `-p ./profile.yaml`, and never selects a file in `partials/` as a profile.

Sable merges the imports when it creates the sandbox, in this order: each import in the order listed, after its own imports, then the importing file itself. A partial imported several times is applied once, at its first place.

- `layout.extra` mounts and `hooks` commands are appended in that order, so the profile's own mounts come last and can cover or expose paths that a partial mounted.
- `layout.hide.src` and `inherit_env` are appended, keeping only the first occurrence of each entry.
- `env` keys set by a file override those of the partials it imports. Partials imported side by side must agree on a key that the importer leaves unset: for example, if `fish` and `nvim` set `EDITOR` to different values, set `EDITOR` in the profile that imports both.

A missing partial, an import cycle or an invalid partial stops the launch before the sandbox exists, and the error lists the chain of imports. The merged result is saved in `config.yaml` like any profile, so later changes to a partial only affect new sandboxes.

### Check a profile and help an LLM write one

`sbl profile check NAME` shows the profile a new sandbox called `NAME` would get, without creating it. Add `-p` to check a given profile, as with a launch. Sable selects and merges the profile as a launch would, then runs the checks a launch runs before creating the sandbox: path rules, XDG directories, host sources and their types, and `file` destinations. It prints the result as YAML on standard output, with each import in the order applied, the expanded mounts in launch order and, for each mount, `from`: the partial or profile file to edit. Profiles the scan could not read are printed as warnings, since a launch skips them silently.

```console
$ sbl profile check dev-42
profile: /home/ada/.config/sable/profile.d/10-development.yaml
imports:
- empty-home
- fish
...
layout:
  extra:
  - type: tmpfs
    dst: /home/ada
    from: empty-home
  - type: overlay
    src: /home/ada/.config/fish
    dst: /home/ada/.config/fish
    from: fish
  - type: overlay
    user:
    - /home/ada/progs
    dst: /home/ada/work
    pick: at launch
    from: 10-development.yaml
```

The check never opens a [directory picker](#pick-directories-on-first-launch): it only checks that each root can be listed. It does not discover the automatic mounts either, so a source that only fails against them, such as a `file` copied through an automatic `bind`, still fails at launch. With no matching profile, it prints `profile: null` and the defaults. Since `profile` is a subcommand, use `sbl launch profile` for a sandbox called `profile`.

`sbl profile check --all` checks every file instead: each profile in the profile directory, whatever its `match_name`, then each partial on its own, including partials that no profile imports yet. It prints `ok` or `error` with the reason for each file, and fails if any file does.

```console
$ sbl profile check --all
ok     /home/ada/.config/sable/profile.d/10-development.yaml
ok     /home/ada/.config/sable/profile.d/partials/empty-home.yaml
error  /home/ada/.config/sable/profile.d/partials/fish.yaml: layout.extra[1] from fish: opening profile source /home/ada/.config/fishy: No such file or directory (os error 2)
Error: 1 of 3 files failed
```

To have an LLM, such as a coding agent, write or change profiles, point it at `sbl profile llm`. The command prints a guide meant for an LLM, with the same content a skill file would hold: every field and which ones a partial may set, the path rules, the mount types, the merge rules of imports, how to structure profiles and partials, safety rules, an example, and the workflow of editing, then running `sbl profile check NAME` and `sbl profile check --all`. It ends with a section about this machine: the profile directory, each profile with its `match_name` or why the scan skips it, and the partials available to import. For example, ask the agent to run `sbl profile llm` and follow it to add a profile for `dev-*` sandboxes that imports your existing partials. `sbl --help` and `sbl profile --help` end with a hint for LLM agents that points to this command, so an agent that starts from the help finds it.

## Storage and visibility

The store defaults to `/workspaces`. Set `SANDBOX_ROOT` to change it, for example to `/var/tmp/sandboxes-$UID`. Pass `--sandbox-root DIR` to override it for one invocation. Use a dedicated private directory owned by your user (mode 0700). Root may also use another user's store, so `sudo sbl` reaches that user's sandboxes; it then runs their `config.yaml` hooks and merges their upper layer as root, and launches them as system services. The launcher creates missing directories when starting a named sandbox. The backing filesystem must support OverlayFS upper layers. The store should be outside your working tree and any shared runtime directories.

With the default store, `sbl demo` sets `SANDBOX=/workspaces/demo` and `SANDBOX_NAME=demo`. Under the host path, `upper/` mirrors saved changes and deletion markers. The kernel manages `work/`. With `containers: true`, `containers/` holds the Podman service's images, volumes and socket. `sbl rm` deletes its files from a mapped namespace, because they belong to your subordinate IDs. The `.created` timestamp records creation or the last successful full merge. Both implementations use `.lock` for coordination.

- Sable automatically adds the active store (`/workspaces` by default) to the sandbox's hidden paths. Use `layout.hide.src` for additional paths such as `/boot`, `/mnt` or `/srv`.
- The launcher splits directories around nested mounts and the store. Entries created directly in reconstructed directories such as `/` are temporary. Small standalone files there are copied into RAM. Large ones and unsupported filesystems are mounted read-only.
- `/tmp` and `/run` are temporary, with selected runtime mounts for desktop applications. OpenSSH configuration drop-ins under `/etc/ssh/ssh_config.d` are temporary copies. `/etc/subuid` and `/etc/subgid` appear empty and read-only.
- By default, each run gets a private, writable `$XDG_RUNTIME_DIR` (mode `0700`). At startup, the launcher mounts the host's `wayland-*`, `pipewire-0` and `pulse` entries read-only. New top-level entries stay local to the session that creates them. With `dbus.enabled: true`, the launcher binds the host's directory instead, so the sandbox and the host share every entry, including dconf settings and the sockets that applications such as JetBrains IDEs create. If a hidden path, such as the store, lies inside it, the launch fails rather than expose it.

**Use this for filesystem experiments with trusted commands.** Programs can still read your home directory, including SSH keys, and inherit the environment variables listed in [Launch profiles](#launch-profiles), such as `SSH_AUTH_SOCK`. Host sockets, the network and GPU devices may be available. A read-only socket mount still permits communication.

## Browse and merge changes

With interactive stdin and stdout, `sbl diff NAME` and `sbl merge NAME` open the same change browser. It shows the changed paths under the filter (default `/`) as a tree with three levels open below `/`. Each change shows its letter on the right; implicit parent directories have none. The details under the tree show the change's host path and where it appears in the sandbox, with the overlay that maps it. `sbl diff` takes no lock to browse, so it works on a running sandbox, and opens the sandbox only for each merge.

Move with `↑`/`↓`, `j`/`k`, `PgUp`/`PgDn`, `g`/`G`. `←`/`→` (or `h`/`l`) fold, open and move between levels, and `Enter` or `Space` toggles a directory. Press `q` or `Ctrl-C` to quit. `Esc` clears an active filter, then quits.

- `/` filters by path as you type: a substring of the displayed path, case-insensitive unless it has an uppercase letter. Matches keep their parent directories and every branch opens. `Enter` keeps the filter, `Esc` clears it.
- `p` switches the tree between host paths and sandbox paths, staying on the same change. Changes are saved under their host path, so a change that no saved overlay shows, for example after `sbl layout remove`, is hidden in sandbox paths and counted as `not mounted`.
- `o` lists the overlay mounts, `sandbox → host`, with the number of changes under each source. `Enter` jumps to it in the tree.
- `d`, or `Enter` on a file, shows the content of every change under the cursor as one unified diff, host side first. It goes through [delta](https://github.com/dandavison/delta) with your delta settings when `delta` is on `PATH`, otherwise through `$PAGER` (default `less -R`). Directories, links and special files get a one-line description. Quitting the pager returns to the tree.
- `r` scans the sandbox again.
- `m` merges the subtree under the cursor in place, like `-f PATH`. A directory above the filter merges only the filter. In sandbox paths, `m` needs one host directory that holds all the changes under the cursor; otherwise press `p`. Each merge first shows how many changes it applies, the host path it writes, where the sandbox shows that path (or `not under one overlay`), and the force and lock settings: press `y` to merge or any other key to cancel. When force is off and host paths changed since the baseline, it lists them instead: press `F` to merge anyway.
- `M` (**Merge to…**) copies the selected file or the changed files under the selected directory to a host directory. The same Merge popup opens with **Host** editable and **Sandbox** fixed. Host defaults to the sandbox path, even in host view. For a file, it starts at the parent and keeps the filename. If there is no sandbox mapping, it starts at the host path. Type or paste an absolute directory, use ↑/↓ and Tab to complete it, ← for the parent or Home to clear. Press Enter to preview files and overwrites in the popup, then `e` to edit Host again, `y` to copy or Esc to cancel. With force off, overwriting existing files requires `F` instead of `y`.
- `F` toggles force, like `sbl merge -F`: merges overwrite host paths changed since the baseline. It starts on; the title shows `force` while it is on.
- `L` toggles the lock bypass, which `sbl merge NAME -f PATH` always uses. It starts on, so a merge copies from a running sandbox, with the risks described in [Merge behavior](#merge-behavior); the title shows `no lock`. Off, a merge fails with `sandbox NAME is busy` while another process holds the lock. Either way, the browser takes a free lock only for the scan and the copy of each merge. Merged changes show `✓`: the saved overlay keeps them, so a later scan still lists them. On quit, `sbl merge` prints how many paths it merged.

For example, if the host's `/home/erebe/src/app` appears as `/work/app` in the sandbox, `M` on that directory suggests `/work/app`. Choosing `/tmp/review` copies a changed `src/main.rs` to `/tmp/review/src/main.rs`. Folded files are included; paths filtered out of the tree are not. `M` copies files and symlinks, skips deletions, and never advances the merge baseline. It creates missing directories only after confirmation and refuses symlink destinations and paths inside the sandbox store.

In-place merges (`m`) follow the same rules as `sbl merge NAME -f PATH`, described below.

## Merge behavior

Use `sbl diff demo --filter "$HOME/progs"` to review changes to that path and its descendants. Apply the same selection with `sbl merge demo --filter "$HOME/progs"`. A filter can also select a single file. Matching respects path boundaries, so `/src` excludes `/src-old`. A partial merge leaves the sandbox-wide conflict timestamp unchanged to protect edits outside the filter.

The lower filesystem stays live. A diff shows upper-layer entries relative to the current host, so host changes can affect the result. The merge checks write permissions and uses modification times to detect newer host files, including descendants of deleted or replaced directories. Preserved timestamps and host-side deletions can escape detection. Directory metadata changes alone are omitted, and so are added directories with nothing to merge below them, such as mount points Bubblewrap created: merging never creates an empty directory on the host. A replaced directory stays even when empty, since merging it removes the host's content. Overlay redirects and metadata-only copies prevent merging.

Merges are **non-atomic**. Replacements are removed before copying, and ordinary deletions run after a successful copy. A failure can leave partial changes. The copy uses a NUL-delimited rsync file list and skips extended attributes and ACLs. The saved overlay remains available after merging. Review `diff` before merging again.

`sbl merge NAME -f PATH` takes the sandbox lock when it is free. When the sandbox is running, merging, or being removed, it warns and merges anyway, as the browser does unless `L` turns the bypass off. **This is unsafe.** The lock holder can change `upper/` while the merge runs. A file still being written can reach the host half-written, changes made after the scan are skipped, and a concurrent `sbl rm` can delete files while rsync reads them. After a full merge, the conflict timestamp also covers sandbox writes that were not merged. Prefer stopping the sandbox first, or merge a running one only when its writes under the merged paths have finished.

## Development

See [How Sable launches a sandbox](docs/launch.md) for diagrams of sandbox creation, reopening, and Bubblewrap execution. [`docs/architecture.html`](docs/architecture.html) shows how the commands, the sandbox store and the host filesystem fit together; open it in a browser.

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo test -- --include-ignored --test-threads=1
```

The last command also runs real Bubblewrap sessions. These tests require a systemd user manager and a checkout on an overlay-compatible filesystem outside `/tmp` and other hidden or temporary locations. Run them serially because unit names are shared across stores. The tests use a temporary sandbox store and exercise merges only on test fixtures.
