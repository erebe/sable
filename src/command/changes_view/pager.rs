//! Show the content of changes as unified diffs, host side first, through delta.
//!
//! Every change goes into one stream, so a directory's changes read as one diff.
//! `delta` highlights it with the user's own settings and pages it. Without
//! delta, `$PAGER` shows the colored output of `diff`.

use crate::changes::{Change, Op};
use anyhow::{Context, Result, bail};
use rustix::fs::{Access, access};
use std::{
    env,
    ffi::{OsStr, OsString},
    fs::{File, Metadata},
    io::{ErrorKind, Write},
    os::fd::OwnedFd,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
};

/// The program that reads the diffs on its standard input.
#[derive(Debug, PartialEq, Eq)]
enum Viewer {
    /// delta, which starts its own pager.
    Delta,
    /// A pager command split on whitespace, reading colored `diff` output.
    Pager(Vec<OsString>),
}

impl Viewer {
    /// Prefer delta from `PATH`, then `PAGER`, then `less -R`.
    fn detect(path: Option<&OsStr>, pager: Option<&OsStr>) -> Self {
        if path.is_some_and(|path| on_path(path, "delta")) {
            return Self::Delta;
        }
        let words: Vec<OsString> = pager
            .and_then(OsStr::to_str)
            .map(|pager| pager.split_whitespace().map(OsString::from).collect())
            .unwrap_or_default();
        if words.is_empty() {
            Self::Pager(vec!["less".into(), "-R".into()])
        } else {
            Self::Pager(words)
        }
    }

    fn command(&self) -> Command {
        match self {
            Self::Delta => {
                let mut delta = Command::new("delta");
                delta.arg("--paging=always");
                delta
            }
            Self::Pager(words) => {
                let mut pager = Command::new(&words[0]);
                pager.args(&words[1..]);
                pager
            }
        }
    }
}

fn on_path(path: &OsStr, program: &str) -> bool {
    env::split_paths(path).any(|dir| {
        let candidate = dir.join(program);
        candidate.is_file() && access(&candidate, Access::EXEC_OK).is_ok()
    })
}

/// Stream the diffs of `changes` into the viewer and wait until the user quits it.
pub(super) fn show(upper: &Path, changes: &[Change]) -> Result<()> {
    let viewer = Viewer::detect(
        env::var_os("PATH").as_deref(),
        env::var_os("PAGER").as_deref(),
    );
    let color = viewer != Viewer::Delta;
    let mut child = viewer
        .command()
        .stdin(Stdio::piped())
        .spawn()
        .with_context(|| format!("starting {viewer:?}"))?;
    let input = OwnedFd::from(child.stdin.take().context("missing viewer stdin")?);
    let fed = feed(File::from(input), upper, changes, color);
    let status = child.wait().context("waiting for the viewer")?;
    fed?;
    if !status.success() {
        bail!("{viewer:?} exited with {status}");
    }
    Ok(())
}

// The viewer closing its input early only means the user quit it.
fn feed(mut out: File, upper: &Path, changes: &[Change], color: bool) -> Result<()> {
    let mut failures = Vec::new();
    for change in changes {
        let sides = Sides::of(change, upper)?;
        let result = match sides.diff_args(change, color) {
            Some(args) => run_diff(args, &out),
            None => writeln!(out, "{}", sides.header(change))
                .map(|()| Fed::Done)
                .map_err(Into::into),
        };
        match result {
            Ok(Fed::Done) => (),
            Ok(Fed::Closed) => return Ok(()),
            Err(error) => match error.downcast_ref::<std::io::Error>() {
                Some(io) if io.kind() == ErrorKind::BrokenPipe => return Ok(()),
                _ => {
                    let message = format!("{}: {error:#}", change.path.display());
                    // A closed pipe here also means the user quit.
                    if writeln!(out, "sbl: cannot compare {message}").is_err() {
                        return Ok(());
                    }
                    failures.push(message);
                }
            },
        }
    }
    match failures.first() {
        Some(first) => bail!("cannot compare {first}"),
        None => Ok(()),
    }
}

enum Fed {
    Done,
    /// The viewer stopped reading.
    Closed,
}

fn run_diff(args: Vec<OsString>, out: &File) -> Result<Fed> {
    let child: Child = Command::new("diff")
        .args(args)
        .stdout(Stdio::from(out.try_clone()?))
        .stderr(Stdio::piped())
        .spawn()
        .context("starting diff")?;
    let output = child.wait_with_output().context("waiting for diff")?;
    match output.status.code() {
        Some(0 | 1) => Ok(Fed::Done),
        // Killed by SIGPIPE: the viewer is gone.
        None => Ok(Fed::Closed),
        Some(_) => bail!("{}", String::from_utf8_lossy(&output.stderr).trim()),
    }
}

/// The host and sandbox versions of a change. Only regular files are compared;
/// any other side is described in a header.
struct Sides {
    host: Option<Metadata>,
    sandbox: Option<Metadata>,
    sandbox_path: PathBuf,
}

impl Sides {
    fn of(change: &Change, upper: &Path) -> Result<Self> {
        let sandbox_path = upper.join(change.path.strip_prefix("/")?);
        // A deletion is only a whiteout in the sandbox, never read.
        let sandbox = match change.op {
            Op::Delete => None,
            _ => crate::changes::metadata(&sandbox_path)?,
        };
        let host = match change.op {
            Op::Add => None,
            _ => crate::changes::metadata(&change.path)?,
        };
        Ok(Self {
            host,
            sandbox,
            sandbox_path,
        })
    }

    /// Arguments comparing the regular-file sides, the other one read as empty.
    fn diff_args(&self, change: &Change, color: bool) -> Option<Vec<OsString>> {
        let file = |meta: &Option<Metadata>| meta.as_ref().is_some_and(Metadata::is_file);
        let (host, sandbox) = (file(&self.host), file(&self.sandbox));
        if !host && !sandbox {
            return None;
        }
        let mut args: Vec<OsString> = vec!["-u".into(), "--no-dereference".into()];
        if color {
            args.push("--color=always".into());
        }
        args.extend([
            "--label".into(),
            labeled("host:", &change.path),
            "--label".into(),
            labeled("sandbox:", &change.path),
            "--".into(),
            if host {
                change.path.clone().into()
            } else {
                "/dev/null".into()
            },
            if sandbox {
                self.sandbox_path.clone().into()
            } else {
                "/dev/null".into()
            },
        ]);
        Some(args)
    }

    /// One line for a change without a regular file on either side.
    fn header(&self, change: &Change) -> String {
        format!(
            "{} {}: host {}, sandbox {}",
            change.op.letter(),
            change.path.display(),
            describe(self.host.as_ref(), &change.path),
            describe(self.sandbox.as_ref(), &self.sandbox_path),
        )
    }
}

fn describe(meta: Option<&Metadata>, path: &Path) -> String {
    match meta {
        None => "absent".into(),
        Some(meta) if meta.is_dir() => "directory".into(),
        Some(meta) if meta.is_symlink() => match path.read_link() {
            Ok(target) => format!("symlink → {}", target.display()),
            Err(_) => "symlink".into(),
        },
        Some(meta) if meta.is_file() => "file".into(),
        Some(_) => "special file".into(),
    }
}

fn labeled(side: &str, path: &Path) -> OsString {
    let mut label = OsString::from(side);
    label.push(path);
    label
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::symlink};

    fn change(op: Op, path: &Path) -> Change {
        Change {
            op,
            path: path.to_owned(),
            directory: false,
        }
    }

    #[test]
    fn delta_wins_over_the_pager_which_defaults_to_less() -> Result<()> {
        let bin = tempfile::tempdir()?;
        let delta = bin.path().join("delta");
        fs::write(&delta, "")?;
        fs::set_permissions(&delta, std::os::unix::fs::PermissionsExt::from_mode(0o755))?;
        let path = bin.path().as_os_str();
        assert_eq!(
            Viewer::detect(Some(path), Some(OsStr::new("more"))),
            Viewer::Delta
        );
        let empty = tempfile::tempdir()?;
        assert_eq!(
            Viewer::detect(Some(empty.path().as_os_str()), Some(OsStr::new("most -s"))),
            Viewer::Pager(vec!["most".into(), "-s".into()])
        );
        assert_eq!(
            Viewer::detect(None, Some(OsStr::new(" "))),
            Viewer::Pager(vec!["less".into(), "-R".into()])
        );
        Ok(())
    }

    #[test]
    fn each_op_compares_the_sides_that_exist() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let host = temp.path().join("host");
        let upper = temp.path().join("upper");
        let file = host.join("file");
        fs::create_dir_all(&host)?;
        fs::create_dir_all(upper.join(host.strip_prefix("/")?))?;
        fs::write(&file, "old")?;
        fs::write(upper.join(file.strip_prefix("/")?), "new")?;
        let sandbox = upper.join(file.strip_prefix("/")?);
        let args = |op| -> Result<Vec<OsString>> {
            let change = change(op, &file);
            Ok(Sides::of(&change, &upper)?
                .diff_args(&change, false)
                .unwrap_or_default())
        };
        let last_two = |args: Vec<OsString>| args[args.len() - 2..].to_vec();
        assert_eq!(
            last_two(args(Op::Modify)?),
            [file.as_os_str(), sandbox.as_os_str()]
        );
        assert_eq!(
            last_two(args(Op::Add)?),
            [OsStr::new("/dev/null"), sandbox.as_os_str()]
        );
        assert_eq!(
            last_two(args(Op::Delete)?),
            [file.as_os_str(), OsStr::new("/dev/null")]
        );
        let modify = args(Op::Modify)?;
        assert!(modify.contains(&OsString::from("--no-dereference")));
        assert!(!modify.contains(&OsString::from("--color=always")));
        Ok(())
    }

    #[test]
    fn links_and_directories_get_a_header_instead_of_a_diff() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let upper = temp.path().join("upper");
        let link = temp.path().join("link");
        let sandbox = upper.join(link.strip_prefix("/")?);
        fs::create_dir_all(sandbox.parent().unwrap())?;
        symlink("target", &sandbox)?;
        let change = change(Op::Add, &link);
        let sides = Sides::of(&change, &upper)?;
        assert!(sides.diff_args(&change, true).is_none());
        let header = sides.header(&change);
        assert!(
            header.ends_with("host absent, sandbox symlink → target"),
            "{header}"
        );
        Ok(())
    }
}
