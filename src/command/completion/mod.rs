//! Install shell completion scripts in the user's completion directories.
//!
//! The scripts are static. They ask `sbl list --plain` for sandbox names and read
//! `profile.d` for profile names each time the user presses Tab, so new
//! sandboxes and profiles complete without reinstalling.

use crate::cli::Shell;
use anyhow::{Context, Result};
use std::{
    env,
    ffi::OsString,
    io::{self, Write},
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;

const BASH: &str = include_str!("sbl.bash");
const FISH: &str = include_str!("sbl.fish");

/// bash-completion's main script, whose presence means it loads the user directory.
const BASH_COMPLETION_SCRIPTS: [&str; 3] = [
    "/usr/share/bash-completion/bash_completion",
    "/usr/local/share/bash-completion/bash_completion",
    "/etc/bash_completion",
];

pub(super) fn run(shell: Shell, print: bool) -> Result<()> {
    let script = script(shell);
    if print {
        return io::stdout()
            .write_all(script.as_bytes())
            .context("writing completion script");
    }
    let path = install_path(shell, |key| env::var_os(key), env::home_dir())?;
    install(&path, script)?;
    println!("Installed {} completion in {}", name(shell), path.display());
    match shell {
        Shell::Fish => println!("Open a new fish session to use it."),
        Shell::Bash if bash_completion_present() => println!("Open a new bash session to use it."),
        Shell::Bash => println!(
            "bash-completion was not found, so bash will not load this file by itself.\n\
             Install bash-completion, or add this line to ~/.bashrc:\n  source '{}'",
            path.display()
        ),
    }
    Ok(())
}

fn script(shell: Shell) -> &'static str {
    match shell {
        Shell::Bash => BASH,
        Shell::Fish => FISH,
    }
}

fn name(shell: Shell) -> &'static str {
    match shell {
        Shell::Bash => "bash",
        Shell::Fish => "fish",
    }
}

/// The per-user directory each shell searches for completions on its own:
/// bash-completion's `$XDG_DATA_HOME/bash-completion/completions` and fish's
/// `$XDG_CONFIG_HOME/fish/completions`.
fn install_path(
    shell: Shell,
    var: impl Fn(&str) -> Option<OsString>,
    home: Option<PathBuf>,
) -> Result<PathBuf> {
    let (key, default, dir, file) = match shell {
        Shell::Bash => (
            "XDG_DATA_HOME",
            ".local/share",
            "bash-completion/completions",
            "sbl",
        ),
        Shell::Fish => ("XDG_CONFIG_HOME", ".config", "fish/completions", "sbl.fish"),
    };
    // The XDG spec says to ignore relative values, as the launch code does.
    let base = match var(key).map(PathBuf::from).filter(|p| p.is_absolute()) {
        Some(base) => base,
        None => home
            .filter(|p| p.is_absolute())
            .with_context(|| format!("cannot determine home directory for ${key}"))?
            .join(default),
    };
    Ok(base.join(dir).join(file))
}

/// Replace the file atomically so a shell starting meanwhile never sources half a script.
fn install(path: &Path, script: &str) -> Result<()> {
    let dir = path
        .parent()
        .expect("install_path always joins a file name");
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let mut file = NamedTempFile::new_in(dir)
        .with_context(|| format!("creating a temporary file in {}", dir.display()))?;
    file.write_all(script.as_bytes())
        .with_context(|| format!("writing {}", file.path().display()))?;
    file.persist(path)
        .with_context(|| format!("installing {}", path.display()))?;
    Ok(())
}

fn bash_completion_present() -> bool {
    BASH_COMPLETION_SCRIPTS
        .iter()
        .any(|script| Path::new(script).is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vars<'a>(pairs: &'a [(&str, &str)]) -> impl Fn(&str) -> Option<OsString> + 'a {
        move |key| pairs.iter().find(|(k, _)| *k == key).map(|(_, v)| v.into())
    }

    #[test]
    fn each_shell_installs_where_it_loads_user_completions() -> Result<()> {
        let home = Some(PathBuf::from("/home/u"));
        assert_eq!(
            install_path(Shell::Bash, vars(&[]), home.clone())?,
            Path::new("/home/u/.local/share/bash-completion/completions/sbl")
        );
        assert_eq!(
            install_path(Shell::Fish, vars(&[]), home)?,
            Path::new("/home/u/.config/fish/completions/sbl.fish")
        );
        Ok(())
    }

    #[test]
    fn absolute_xdg_directories_override_home_and_relative_ones_are_ignored() -> Result<()> {
        let env = [("XDG_DATA_HOME", "/data"), ("XDG_CONFIG_HOME", "config")];
        let home = Some(PathBuf::from("/home/u"));
        assert_eq!(
            install_path(Shell::Bash, vars(&env), home.clone())?,
            Path::new("/data/bash-completion/completions/sbl")
        );
        assert_eq!(
            install_path(Shell::Fish, vars(&env), home)?,
            Path::new("/home/u/.config/fish/completions/sbl.fish")
        );
        Ok(())
    }

    #[test]
    fn a_missing_home_without_xdg_directories_is_an_error() {
        assert!(install_path(Shell::Fish, vars(&[]), None).is_err());
        assert!(install_path(Shell::Bash, vars(&[]), Some("relative".into())).is_err());
    }

    #[test]
    fn installing_replaces_an_existing_script() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("a/b/sbl.fish");
        install(&path, "old")?;
        install(&path, FISH)?;
        assert_eq!(std::fs::read_to_string(&path)?, FISH);
        Ok(())
    }
}
