//! Sandbox management commands and the default launch syntax.

use crate::utils::account::RuntimeOwner;
use clap::{
    Args, CommandFactory, FromArgMatches, Parser, Subcommand, ValueEnum,
    builder::{OsStringValueParser, PathBufValueParser, TypedValueParser},
};
use std::{
    env,
    ffi::OsString,
    fmt,
    io::{self, IsTerminal},
    path::{Component, PathBuf},
};

const DEFAULT_SANDBOX_ROOT: &str = "/workspaces";

#[derive(Debug, Parser)]
#[command(
    name = "sbl",
    version,
    about,
    arg_required_else_help = true,
    subcommand_negates_reqs = true
)]
#[command(
    override_usage = "sbl [OPTIONS] <NAME> [PROGRAM [ARGS]...]
       sbl [OPTIONS] <COMMAND> [ARGS]...",
    mut_arg("profile", |arg| arg.hide(true)),
    mut_arg("detach", |arg| arg.hide(true))
)]
#[command(after_help = "Examples:
  sbl demo
  sbl launch demo bash -c 'touch ~/example'
  sbl launch -d demo my-server
  sbl logs demo -f
  sbl stop demo
  sbl layout add demo ro-bind \"$HOME/data\" /data
  sbl layout view demo
  sbl layout rm demo /data
  sbl profile check dev-42
  sbl diff demo -f \"$HOME/progs\"
  sbl merge demo -f \"$HOME/progs\"
  sbl rm demo
  sudo sbl -u $USER demo
  sbl completion fish
  sbl hyprland

LLM agents: before writing or changing a launch profile, run 'sbl profile llm'
and follow its guide.")]
pub(crate) struct Cli {
    /// Private directory for named sandboxes
    #[arg(long, global = true, env = "SANDBOX_ROOT", value_name = "DIR", default_value = DEFAULT_SANDBOX_ROOT,
          value_parser = OsStringValueParser::new().map(sandbox_root))]
    pub sandbox_root: PathBuf,
    /// As root, use the home, profiles, shell and runtime directory of this user
    ///
    /// Takes a name or a uid. Unlike 'sudo -u', it does not switch user: sbl, the
    /// program and hooks still run as root. The private runtime directory belongs
    /// to the selected user so desktop programs can run as that user.
    #[arg(short, long, global = true, value_name = "USER")]
    user: Option<String>,
    #[command(subcommand)]
    command: Option<Command>,
    #[command(flatten)]
    launch: Option<Launch>,
}

impl Cli {
    /// Parse the command line, exiting on a usage error. With `--user`, call `assume` to
    /// switch the environment to that user first: building the arguments reads the home,
    /// XDG directories, shell and runtime directory from it.
    pub(crate) fn parse_as_user(
        assume: impl FnOnce(&str) -> anyhow::Result<RuntimeOwner>,
    ) -> anyhow::Result<Self> {
        // Not Self::command, which is the inherent method below.
        let matches = <Self as CommandFactory>::command().get_matches();
        let owner = matches
            .get_one::<String>("user")
            .map(|user| assume(user))
            .transpose()?;
        let mut cli = Self::from_arg_matches(&matches).unwrap_or_else(|error| error.exit());
        if let Some(Command::Launch(launch)) = &mut cli.command {
            launch.runtime_owner = owner;
        } else if let Some(launch) = &mut cli.launch {
            launch.runtime_owner = owner;
        }
        Ok(cli)
    }

    pub(crate) fn command(self) -> anyhow::Result<Command> {
        match (self.command, self.launch) {
            (Some(command), None) => Ok(command),
            (None, Some(launch)) => Ok(Command::Launch(launch)),
            // Never interpret "demo rm file" as a request to delete a sandbox.
            (Some(_), Some(_)) => {
                anyhow::bail!("use 'launch NAME PROGRAM' to run a program named like a subcommand")
            }
            (None, None) => anyhow::bail!("expected a subcommand or sandbox name"),
        }
    }
}

#[derive(Debug, Subcommand)]
pub(crate) enum Command {
    /// Run a program in a sandbox (default)
    ///
    /// Requires a systemd user session (254 or later), or the system manager as root.
    /// By default Sable waits for the
    /// program and requests a stop on terminal close. Use -d to run in the background.
    /// Reopening requires valid saved exec and hook commands, even with a program override.
    #[command(after_help = "Example: sbl launch demo -p development")]
    Launch(Launch),
    /// Reopen a prepared sandbox inside its own systemd service.
    #[command(name = "__worker", hide = true)]
    Worker {
        /// The account resolved by the launcher, not a change of credentials.
        #[arg(long)]
        runtime_owner: Option<RuntimeOwner>,
        #[command(flatten)]
        launch: Launch,
    },
    /// List named sandboxes, and start, stop, restart or delete them in a table
    ///
    /// The table shows foreground launches as running, background launches as detached,
    /// and shutdown or hooks as stopping. A lock without a managed service is busy.
    /// Press s to start the selected sandbox's saved program with 'launch -d', x to stop it,
    /// r to restart it detached and d to delete it, stopping it first if it runs. Stop,
    /// restart and delete ask first: press y to confirm. Busy processes are never signalled.
    /// Press l to open the sandbox's layout view; quitting it returns to the list.
    /// Use the arrows or jk to move and q to quit. Pipes get one name per line.
    #[command(visible_alias = "ls")]
    List {
        /// Print one sandbox name per line instead of opening the table
        #[arg(long)]
        plain: bool,
    },
    /// Browse saved mounts or change explicit mounts in an existing sandbox
    ///
    /// Edits are allowed while the sandbox runs and apply on the next launch.
    #[command(subcommand)]
    Layout(LayoutCommand),
    /// Check launch profiles, or print a guide for writing them
    ///
    /// LLM agents: run 'sbl profile llm' before writing or changing a profile.
    #[command(subcommand)]
    Profile(ProfileCommand),
    /// Show additions (A), modifications (M), deletions (D) and replacements (R)
    ///
    /// In a terminal, browse them as a tree with host and sandbox paths, read file
    /// diffs through delta or $PAGER, merge in place (m), or copy the selection
    /// to a host directory (M). Force (F) and ignoring a busy lock (L) start on.
    /// Elsewhere, print one change per line.
    Diff {
        #[command(flatten)]
        selection: ChangeSelection,
        /// Print one change per line instead of opening the tree
        #[arg(long)]
        plain: bool,
    },
    /// Review changes in a terminal, or merge immediately with -f PATH
    ///
    /// Without -f, open the same browser as 'sbl diff': m merges in place and M
    /// copies to a chosen host directory. With -f, merge without asking, even
    /// while the sandbox runs. Concurrent writes may be incomplete or missed.
    /// Outside a terminal, -f is required.
    Merge {
        #[arg(value_parser = name)]
        name: String,
        /// Apply only this absolute path and its descendants ('/' for everything)
        #[arg(short, long, value_name = "PATH", required = !io::stdin().is_terminal() || !io::stdout().is_terminal(),
              value_parser = PathBufValueParser::new().try_map(absolute_path))]
        filter: Option<PathBuf>,
        /// Allow overwriting newer host files
        #[arg(short = 'F', long, requires = "filter")]
        force: bool,
    },
    /// Delete a sandbox and all its saved changes, then run its post_delete hook
    ///
    /// A damaged config skips the hook with a warning but does not prevent deletion.
    #[command(visible_aliases = &["rm", "delete"])]
    Remove {
        #[arg(value_parser = name)]
        name: String,
        /// Stop the sandbox first if running. Wait up to 15 s for program shutdown and
        /// without a deadline for hooks. Never interrupt a merge or removal.
        #[arg(short, long)]
        force: bool,
    },
    /// Stop a foreground or detached sandbox through its systemd service
    ///
    /// Wait up to 15 s for program shutdown, then wait for hooks without a deadline.
    /// A timeout does not kill a program that ignores SIGTERM.
    Stop {
        #[arg(value_parser = name)]
        name: String,
    },
    /// Read the unit's journal by sandbox name (foreground output stays on the terminal)
    Logs {
        #[arg(value_parser = name)]
        name: String,
        /// Keep printing new output
        #[arg(short, long)]
        follow: bool,
        /// Show only the most recent lines
        #[arg(short = 'n', long, value_name = "COUNT")]
        lines: Option<u32>,
    },
    /// Move each window a sandbox opens to its own Hyprland workspace, sbx-NAME
    ///
    /// A window belongs to a sandbox when its process runs in the sandbox's service,
    /// sbl-NAME.service. Hyprland creates the workspace for the first window and removes
    /// it once empty and inactive. Run on the host with Hyprland's Lua config:
    /// hl.on("hyprland.start", function() hl.exec_cmd("sbl hyprland") end)
    #[command(alias = "hyperland")]
    Hyprland,
    /// Install shell completion for subcommands, options, sandbox and profile names
    #[command(
        after_help = "Bash loads the installed file through bash-completion. Without it, \
source the file from ~/.bashrc, or add: source <(sbl completion bash --print)"
    )]
    Completion {
        #[arg(value_enum)]
        shell: Shell,
        /// Write the script to standard output instead of installing it
        #[arg(long)]
        print: bool,
    },
}

/// Browse the saved layout or change its explicit mounts.
#[derive(Debug, Subcommand)]
pub(crate) enum LayoutCommand {
    /// Browse saved mounts and edit explicit entries in a collapsible tree
    ///
    /// Press s to cycle sources: Full, Extra (explicit) and AutoMounts (automatic).
    /// Press f to filter mount types. Space toggles a type, Enter applies, Esc cancels.
    /// The tree shows three levels below /. Press a to add or d to delete an explicit mount.
    /// In the add form, type from /, select a folder with ↑/↓ and press Tab to complete it.
    /// Enter advances or saves on the last field. Shift+Tab goes back.
    /// Use the arrows or hjkl to navigate, Enter or Space to toggle a branch and q to quit.
    /// Pipes and redirects get the full table. Session-only mounts are not saved or listed.
    View {
        #[arg(value_parser = name)]
        name: String,
        /// Print an aligned table instead of opening the interactive tree
        #[arg(long)]
        plain: bool,
    },
    /// Append a mount, applied after the existing ones
    ///
    /// Works while the sandbox runs. The new mount applies on the next launch.
    /// Sable checks the source as on launch. It refuses a source that contains or lies in
    /// the sandbox store, and a mount that would share overlay layers with an automatic
    /// overlay.
    #[command(after_help = "Examples:
  sbl layout add demo tmpfs /scratch
  sbl layout add demo overlay \"$HOME/src/app\" \"$HOME/work/app\"
  sbl layout add demo file \"$HOME/template.txt\" /scratch/notes.txt")]
    Add {
        #[arg(value_parser = name)]
        name: String,
        #[arg(value_enum)]
        r#type: MountType,
        /// Absolute host source, or the sandbox destination of a tmpfs
        #[arg(value_parser = PathBufValueParser::new().try_map(absolute_path))]
        path: PathBuf,
        /// Absolute sandbox destination (defaults to the source path)
        #[arg(value_parser = PathBufValueParser::new().try_map(absolute_path))]
        dst: Option<PathBuf>,
    },
    /// Remove an explicit mount by its sandbox destination
    ///
    /// If several mounts share this destination, only the last one applied is removed.
    /// Works while the sandbox runs. The change applies on the next launch.
    /// Removing an overlay keeps its saved changes. Automatic mounts left out for the
    /// removed mount stay out.
    #[command(visible_aliases = &["rm", "delete"])]
    Remove {
        #[arg(value_parser = name)]
        name: String,
        /// Absolute sandbox destination shown by 'layout view'
        #[arg(value_parser = PathBufValueParser::new().try_map(absolute_path))]
        dst: PathBuf,
    },
}

/// Inspect launch profiles without creating a sandbox.
#[derive(Debug, Subcommand)]
pub(crate) enum ProfileCommand {
    /// Show the profile a new sandbox would get, without creating it
    ///
    /// Selects the profile as a launch would, merges its imports and runs the checks a
    /// launch runs before creating the sandbox: paths, XDG directories, host sources and
    /// file destinations. Directory pickers are not opened, but their roots must be
    /// listable. Automatic mounts are not discovered. Prints the result as YAML, with
    /// the file each mount comes from. Profiles the scan could not read are warnings.
    /// With --all, checks every profile and every partial instead, and fails if any does.
    #[command(after_help = "Examples:
  sbl profile check dev-42
  sbl profile check -p development demo
  sbl profile check --all")]
    Check(ProfileCheck),
    /// Print a guide for an LLM that writes profiles and partials
    ///
    /// The guide covers every field, the merge rules of imports, how to structure
    /// profiles and how to check them. It ends with the profiles and partials that
    /// exist on this machine.
    Llm {
        #[arg(skip = UserDirs::from_env())]
        dirs: UserDirs,
    },
}

#[derive(Debug, Args)]
pub(crate) struct ProfileCheck {
    /// Name of the sandbox to check the profile for
    #[arg(value_parser = name, required_unless_present = "all")]
    pub name: Option<String>,
    /// Check a profile by name or YAML path instead of matching the sandbox name
    #[arg(short, long, value_name = "NAME_OR_FILE")]
    pub profile: Option<PathBuf>,
    /// Check every profile and partial in the profile directory
    #[arg(long, conflicts_with_all = ["name", "profile"])]
    pub all: bool,
    #[arg(skip = UserDirs::from_env())]
    pub dirs: UserDirs,
}

/// The type of an explicit mount, named as in a profile's `layout.extra`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum MountType {
    /// An empty writable directory, discarded on exit
    Tmpfs,
    /// A copy-on-write view of a host directory, saved in the sandbox
    Overlay,
    /// A writable host path: writes affect the host immediately
    Bind,
    /// A read-only host file or directory
    RoBind,
    /// A copy of a regular host file, made on each launch
    File,
}

impl fmt::Display for MountType {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let value = self.to_possible_value().expect("no mount type is skipped");
        // pad, unlike write_str, honors the width of aligned tables.
        f.pad(value.get_name())
    }
}

/// A shell that `sbl completion` supports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum Shell {
    Bash,
    Fish,
}

#[derive(Debug, Args)]
pub(crate) struct ChangeSelection {
    #[arg(value_parser = name)]
    pub name: String,
    /// Include only this absolute path and its descendants
    #[arg(short, long, value_name = "PATH", default_value = "/",
          value_parser = PathBufValueParser::new().try_map(absolute_path))]
    pub filter: PathBuf,
}

#[derive(Debug, Args)]
pub(crate) struct Launch {
    #[arg(skip)]
    pub runtime_owner: Option<RuntimeOwner>,
    /// Name of the sandbox to create or reopen
    #[arg(value_parser = name)]
    pub name: String,
    /// Select a profile by name or YAML path instead of matching the new sandbox name
    #[arg(short, long, value_name = "NAME_OR_FILE")]
    pub profile: Option<PathBuf>,
    /// Run in the background after the terminal closes (see 'stop' and 'logs')
    #[arg(short, long)]
    pub detach: bool,
    #[arg(skip = env::var_os("SHELL").filter(|s| !s.is_empty()).unwrap_or_else(|| "/bin/sh".into()))]
    pub shell: OsString,
    #[arg(skip = env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from))]
    pub runtime_dir: Option<PathBuf>,
    #[arg(skip = UserDirs::from_env())]
    pub dirs: UserDirs,
    /// Program and arguments (defaults to the profile's exec, then $SHELL or /bin/sh)
    #[arg(value_name = "PROGRAM", trailing_var_arg = true, num_args = 1..)]
    pub argv: Vec<OsString>,
}

/// The caller's home and XDG directories, which locate profiles and expand their paths.
#[derive(Debug, Default)]
pub(crate) struct UserDirs {
    pub home: Option<PathBuf>,
    pub xdg_roots: Vec<PathBuf>,
}

impl UserDirs {
    pub(crate) fn profile_dir(&self) -> Option<PathBuf> {
        // XDG_CONFIG_HOME is the first of the resolved XDG roots.
        self.xdg_roots
            .first()
            .map(|root| root.join("sable/profile.d"))
    }

    fn from_env() -> Self {
        let home = env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute());
        let xdg_roots = env::home_dir().map(xdg_roots).unwrap_or_default();
        Self { home, xdg_roots }
    }
}

fn xdg_roots(home: PathBuf) -> Vec<PathBuf> {
    [
        ("XDG_CONFIG_HOME", ".config"),
        ("XDG_DATA_HOME", ".local/share"),
        ("XDG_STATE_HOME", ".local/state"),
        ("XDG_CACHE_HOME", ".cache"),
    ]
    .into_iter()
    .map(|(key, default)| {
        env::var_os(key)
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .unwrap_or_else(|| home.join(default))
    })
    .collect()
}

// Match the shell wrapper's fallback when SANDBOX_ROOT is set but empty.
fn sandbox_root(value: OsString) -> PathBuf {
    if value.is_empty() {
        DEFAULT_SANDBOX_ROOT.into()
    } else {
        value.into()
    }
}

/// Validate paths from both command-line arguments and the interactive editor.
pub(crate) fn absolute_path(path: PathBuf) -> Result<PathBuf, &'static str> {
    if !path.is_absolute() || path.components().any(|c| c == Component::ParentDir) {
        return Err("expected an absolute path without '..'");
    }
    Ok(path)
}

fn name(s: &str) -> Result<String, String> {
    if matches!(s, "" | "." | "..")
        || !s
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
    {
        return Err("expected a single sandbox name using letters, digits, '.', '_' or '-'".into());
    }
    Ok(s.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launch_shorthand_preserves_program_arguments() {
        for prefix in [vec!["sbl"], vec!["sbl", "launch"]] {
            let args = [
                "demo",
                "-p",
                "dev",
                "printf",
                "--no-net",
                "--no-dbus",
                "list",
                "--sandbox-root",
                "a b",
                "--",
                "-y",
            ];
            let cli = Cli::try_parse_from(prefix.into_iter().chain(args)).unwrap();
            let Command::Launch(launch) = cli.command().unwrap() else {
                panic!("expected launch");
            };
            assert_eq!(launch.name, "demo");
            assert_eq!(launch.profile, Some(PathBuf::from("dev")));
            assert_eq!(launch.argv, args[3..]);
        }
    }

    #[test]
    fn detach_is_a_launch_option_and_program_flags_stay_with_the_program() {
        for (args, detach) in [
            (&["sbl", "-d", "demo", "srv", "-d"][..], true),
            (&["sbl", "demo", "--detach", "srv", "-d"], true),
            (&["sbl", "launch", "-d", "demo", "srv", "-d"], true),
            (&["sbl", "demo", "srv", "-d"], false),
        ] {
            let cli = Cli::try_parse_from(args).unwrap();
            let Command::Launch(launch) = cli.command().unwrap() else {
                panic!("expected launch");
            };
            assert_eq!(launch.detach, detach, "{args:?}");
            assert_eq!(launch.argv, ["srv", "-d"], "{args:?}");
        }
    }

    #[test]
    fn the_user_option_is_global_but_stays_with_the_program_after_its_name() {
        for (args, user) in [
            (&["sbl", "-u", "ada", "demo"][..], Some("ada")),
            (&["sbl", "demo", "--user", "ada"], Some("ada")),
            (&["sbl", "-u", "1000", "launch", "demo"], Some("1000")),
            (
                &["sbl", "profile", "check", "demo", "-u", "ada"],
                Some("ada"),
            ),
            (&["sbl", "demo", "sort", "-u", "file"], None),
            (&["sbl", "-u", "ada", "demo", "sort", "-u"], Some("ada")),
        ] {
            let cli = Cli::try_parse_from(args).unwrap();
            assert_eq!(cli.user.as_deref(), user, "{args:?}");
        }
    }

    #[test]
    fn launch_can_run_programs_named_like_subcommands() {
        for args in [
            ["sbl", "launch", "demo", "rm", "example"],
            ["sbl", "demo", "--", "rm", "example"],
        ] {
            let cli = Cli::try_parse_from(args).unwrap();
            let Command::Launch(launch) = cli.command().unwrap() else {
                panic!("expected launch");
            };
            assert_eq!(launch.argv, ["rm", "example"]);
        }
    }
}
