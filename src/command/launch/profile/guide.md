# Writing Sable launch profiles

Sable (`sbl`) runs programs in named, persistent Bubblewrap sandboxes. A
launch profile is a YAML file that decides what a new sandbox sees: which host
paths it mounts and how, its environment, its isolation and the program it
starts. Follow this guide to write or change profiles. The last section,
"This machine", lists the profiles and partials that already exist here.

## Where profiles live and how one is chosen

- Profiles are `$XDG_CONFIG_HOME/sable/profile.d/*.yaml`, normally
  `~/.config/sable/profile.d/`. Only files directly in that directory are
  profiles.
- When a sandbox is **created**, Sable tries the profiles in ascending file
  name order and takes the first whose `match_name` regular expression matches
  the sandbox name. Use numeric prefixes (`10-dev.yaml`, `90-default.yaml`) to
  set the order, and `^...$` to match the whole name: `dev` alone also matches
  `mydevbox`. A last profile with `match_name: '.*'` can serve as a fallback.
  With no match, the sandbox gets an overlay of the whole host filesystem.
- `sbl NAME -p PROFILE` picks a profile by name (`dev` for `profile.d/dev.yaml`)
  or by path, whatever its `match_name`.
- Partials are reusable pieces in `profile.d/partials/NAME.yaml`. They are never
  selected on their own: a profile pulls them in with `import`.
- The scan skips files it cannot parse without saying so. `sbl profile check`
  prints them as warnings.
- The profile is read **once, when the sandbox is created**, and the result is
  saved with the sandbox. Editing a profile later never changes an existing
  sandbox: only new sandbox names get the change.

## Profile fields

Every field is optional except `match_name`, which every profile needs, even
one picked with `-p`. Unknown fields are errors.

| Field | Type | Meaning |
| --- | --- | --- |
| `match_name` | regex string | Sandbox names this profile applies to. Profiles only. |
| `import` | list of partial names | Partials merged into this file, see below. |
| `no_net` | bool | Private network namespace: no network at all. |
| `dbus.enabled` | bool | Share the session bus and the other host entries of the user runtime directory. Off by default: only Wayland and audio are shared. |
| `expose_layout` | bool | Describe the mounts in the read-only file `$SANDBOX_LAYOUT` inside the sandbox. |
| `containers` | bool | Private Podman service; `podman` and `docker` work inside. Not with `no_net`. |
| `env` | map of string to string | Variables set in the sandbox. Values are literal: `$HOME` is not expanded. |
| `inherit_env` | list of names | Host variables passed through, besides the default ones. |
| `ch_dir` | path | Directory the program starts in, inside the sandbox. |
| `exec` | program or list | Program run when the command line names none, such as `fish` or `[bash, -l]`. |
| `layout.auto` | `{type, root}` | What happens to the host filesystem as a whole. |
| `layout.hide` | `{src: paths}` | Host paths left out of the sandbox. |
| `layout.extra` | list of mounts | Explicit mounts, applied in order after everything else. |
| `hooks` | map of lists of commands | Host commands run at `post_launch`, `post_stop` and `post_delete`. |

Profiles only: `match_name`, `no_net`, `dbus`, `expose_layout`,
`containers`, `ch_dir`, `exec` and `layout.auto`. A partial may set only
`import`, `env`, `inherit_env`, `layout.hide`, `layout.extra` and `hooks`.

The sandbox starts from an empty environment. It inherits only `HOME`, `USER`,
`LOGNAME`, `SHELL`, `PATH`, `TERM`, `COLORTERM`, `LANG`, `LANGUAGE`, `LC_*`,
`XDG_RUNTIME_DIR`, `DBUS_SESSION_BUS_ADDRESS`, `SSH_AUTH_SOCK`,
`WAYLAND_DISPLAY`, `XDG_SESSION_TYPE`, `XDG_CURRENT_DESKTOP`,
`MOZ_ENABLE_WAYLAND` and `LIBVA_DRIVER_NAME`, plus `inherit_env`. `env` overrides
inherited values. Sable always sets `SANDBOX` and `SANDBOX_NAME` itself.

A command in `exec` or a hook is a string naming one program, never split on
spaces, or a list holding the program and its arguments. Each hook is a
**list** of commands, so even one command needs the outer list:
`post_stop: [[notify-send, done]]`. Use `[sh, -c, '...']` for shell syntax.

## Paths

- Every path is absolute or starts with `~/`, which expands to the home
  directory. `..`, relative paths and `~user` are rejected. Shell variables
  are not expanded.
- In `layout.extra` paths only, `${SANDBOX_NAME}` becomes the sandbox name:
  `src: ~/.cache/sandboxes/${SANDBOX_NAME}` gives each sandbox its own folder.
  A new sandbox creates a missing `overlay`, `bind` or `ro-bind` source that
  holds it; `file` sources and `user` roots must exist. `sbl profile check NAME`
  lists those folders under `layout.create`.
- A bare `~` is YAML for null: write `"~"` for the home directory itself.
- `src`, `dst`, `user` and `hide.src` accept one path or a list.
- `src` paths are host paths. `dst` paths are sandbox paths.

## The filesystem

`layout.auto.type` applies to the whole host filesystem under `root` (default
`/`):

- `overlay` (default): the sandbox sees the host copy-on-write. Its writes are
  kept in the sandbox, where `sbl diff` and `sbl merge` review and apply them.
- `ro-bind`: read-only view of the host.
- `bind`: **writes go to the host immediately**, with no review.

Omit `layout.auto` for the default. If present, it needs `type`:
`auto: {type: ro-bind}`.

`layout.hide.src` leaves paths out. The sandbox store, `/workspaces` by
default, is always hidden.

`layout.extra` mounts come last, in the order listed, so a later mount covers an
earlier one at or above its destination. The usual pattern hides something,
then exposes chosen parts of it: a `tmpfs` over `"~"`, then the few home
directories the sandbox needs.

| `type` | Sources | Effect |
| --- | --- | --- |
| `tmpfs` | `dst` | Empty writable directory, lost when the sandbox stops. |
| `overlay` | `src`, `xdg` or `user` | Copy-on-write view of a host directory; changes are reviewable. |
| `ro-bind` | `src`, `xdg` or `user` | Read-only host file or directory. |
| `bind` | `src`, `xdg` or `user` | Writable host path: **writes change the host at once**. |
| `file` | `src` | Copy of a regular host file, made on each launch. Put it under a `tmpfs` to keep it disposable. |

- `src` with an optional `dst`: both lists must have the same length. Without
  `dst`, each source keeps its path.
- `xdg: [fish, nvim]` mounts each program's existing `~/.config/NAME`,
  `~/.local/share/NAME`, `~/.local/state/NAME` and `~/.cache/NAME` at the same
  paths. Missing ones are skipped.
- `user: ~/progs` with an optional single `dst` asks the user, at creation, to
  pick subdirectories of `~/progs` in a terminal menu, and mounts each one under
  `dst`.

## Composing with partials

`import: [a, b]` merges partials before the importing file's own fields.
Partials can import partials. The merge order is depth-first: each import in the
order listed, after its own imports, then the importing file. A partial
imported several times is applied once, at its first place.

- `layout.extra` and each hook's commands are appended in that order, so the
  profile's own mounts come last and can cover what a partial mounted.
- `layout.hide.src` and `inherit_env` are appended without repeats.
- `env`: a file's own keys override those of its imports. Partials imported side
  by side must agree on any key the importer does not set itself. If `fish` and
  `nvim` both set `EDITOR` differently, set `EDITOR` in the profile that imports
  both.
- A missing partial, an import cycle or an invalid partial is an error.

## How to structure profiles

- Write one partial per tool or concern: `fish`, `nvim`, `git`, `rust`, and a
  base such as `empty-home` that covers the home directory with a `tmpfs`.
- Import the base first, then the tools, so their mounts land on top of it.
- Keep each profile short: `match_name`, the settings that apply once, `import`,
  and the mounts specific to that profile, such as the project directory.
- Prefer `overlay` for anything the sandbox may change, and `ro-bind` for
  configuration and credentials it only reads. Use `bind` only for paths that
  must be shared live, such as build caches, and say so to the user.
- **Never put secrets in `env`**: values are saved in plain text with the
  sandbox. Use `inherit_env` to pass a host variable instead.
- Do not mount the sandbox store or its parent with `bind`.
- Leave `dbus.enabled` off unless the user asks for it: through the session bus, a
  program can run commands on the host. If only one host socket is needed, mount
  it with `ro-bind` instead, such as `/run/user/1000/gnupg` for gpg-agent.

## Workflow

1. Read the existing files listed under "This machine" before writing new ones,
   and reuse their partials.
2. Write or edit the partials, then the profile.
3. Run `sbl profile check NAME` for a sandbox name the profile should match.
   It creates nothing. It runs the checks a launch runs before creating a
   sandbox and prints the merged profile as YAML: `profile` shows which file
   matched, `imports` the order partials applied, and `layout.extra` every
   mount in launch order with `from`, the partial or profile file to edit.
   Errors name the mount (`layout.extra[2] from fish`) and the import chain.
   Fix them and check again.
4. Check the names that should *not* match: they must show another profile, or
   `profile: null`.
5. Run `sbl profile check --all`: it must report `ok` for every profile and
   partial.
6. Do not create, launch or delete sandboxes to test a profile unless the user
   asks: `sbl rm` deletes a sandbox's unmerged changes. A profile only applies
   to new sandbox names. Inside a sandbox created with `expose_layout: true`,
   `$SANDBOX_LAYOUT` lists the mounts it actually got.

## Example

```yaml
# profile.d/10-dev.yaml
match_name: '^dev-[0-9]+$'
expose_layout: true
containers: true
ch_dir: ~/work
exec: fish
import: [empty-home, fish, git]
env:
  EDITOR: nvim
layout:
  hide:
    src: [/boot, /mnt, /srv]
  extra:
    - {type: overlay, user: ~/progs, dst: ~/work}
    - {type: bind, src: [~/.cargo, ~/.rustup]}
    - {type: bind, src: "~/.cache/sandboxes/${SANDBOX_NAME}", dst: ~/.cache}
hooks:
  post_stop:
    - [notify-send, 'sandbox stopped']
```

```yaml
# profile.d/partials/empty-home.yaml
layout:
  extra:
    - {type: tmpfs, dst: "~"}
```

```yaml
# profile.d/partials/fish.yaml
env:
  SHELL: /usr/bin/fish
layout:
  extra:
    - {type: overlay, xdg: [fish]}
```

```yaml
# profile.d/partials/git.yaml
inherit_env: [GIT_AUTHOR_NAME, GIT_AUTHOR_EMAIL]
layout:
  extra:
    - {type: ro-bind, src: [~/.gitconfig, ~/.ssh/known_hosts]}
    - {type: overlay, xdg: [git]}
```
