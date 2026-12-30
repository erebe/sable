//! Describe a launch to the program inside the sandbox, so it can tell which
//! paths are copy-on-write, shared with the host, read-only or temporary
//! without guessing from `/proc/self/mountinfo`.

use std::path::{Path, PathBuf};

use super::step::Step;
use crate::utils::{bwrap::Bind, display::one_line};

/// Where the description appears inside the sandbox. The private `/run` tmpfs
/// is always writable when it is mounted, so adding the file cannot fail.
pub(super) const PATH: &str = "/run/sable/layout";
/// Names `PATH` for the program, so tools need not hardcode it.
pub(super) const ENV: &str = "SANDBOX_LAYOUT";

const LEGEND: &str = "\
#
# Each line is TYPE, SANDBOX PATH, then the HOST SOURCE when there is one.
# Mounts are listed in the order they are applied: a later line at or above
# a path replaces what earlier lines put there.
#
# overlay   copy-on-write view of the source. Writes stay in the sandbox
#           until the user applies them to the host with `sbl merge`.
# bind      the source itself. Writes change the host immediately.
# dev-bind  host device nodes.
# ro-bind   the source, read-only. ro-bind? is skipped if the source is missing.
# tmpfs     empty memory filesystem. Its content is lost when the sandbox stops.
# private   isolated runtime storage, discarded when the sandbox stops.
# file      copy of the source made at launch, stored by the mount below it.
# dir       directory created in the mount below it.
# symlink   symbolic link. The source column is its target.
# ro-data   read-only file whose content Sable supplies, kept in memory.
# proc, dev the sandbox's own /proc and /dev.
# hidden    host path left out of the sandbox. Only a later line naming it
#           or a path below it exposes it.
# network   shared: the host's network. private: no network access.
";

/// One output line before alignment.
struct Line {
    kind: &'static str,
    path: String,
    src: Option<String>,
}

impl Line {
    fn new(kind: &'static str, path: &Path, src: Option<&Path>) -> Self {
        Self {
            kind,
            path: one_line(path),
            src: src.map(one_line),
        }
    }
}

/// Render the description of `steps`, the assembled launch sequence.
/// `hidden` are the host paths left out of automatic and session mounts.
pub(super) fn render(name: &str, hidden: &[PathBuf], steps: &[Step]) -> String {
    let network = if steps.contains(&Step::UnshareNetwork) {
        "private"
    } else {
        "shared"
    };
    let network = Line {
        kind: "network",
        path: network.into(),
        src: None,
    };
    let lines: Vec<Line> = [network]
        .into_iter()
        .chain(hidden.iter().map(|path| Line::new("hidden", path, None)))
        // Bubblewrap builds the new root on a tmpfs, so paths no step covers are temporary.
        .chain([Line::new("tmpfs", Path::new("/"), None)])
        .chain(steps.iter().flat_map(lines_of))
        .collect();

    let kind_width = lines.iter().map(|line| line.kind.len()).max().unwrap_or(0);
    let path_width = lines
        .iter()
        .map(|line| line.path.chars().count())
        .max()
        .unwrap_or(0);
    let mut text = format!(
        "# Layout of the Sable sandbox {}, written at launch.\n{LEGEND}\n",
        one_line(Path::new(name))
    );
    for Line { kind, path, src } in lines {
        let line = match src {
            Some(src) => format!("{kind:<kind_width$}  {path:<path_width$}  {src}"),
            None => format!("{kind:<kind_width$}  {path}"),
        };
        text.push_str(line.trim_end());
        text.push('\n');
    }
    text
}

fn lines_of(step: &Step) -> Vec<Line> {
    match step {
        Step::ProcAndDev => vec![
            Line::new("proc", Path::new("/proc"), None),
            Line::new("dev", Path::new("/dev"), None),
        ],
        Step::Tmpfs { path, .. } => vec![Line::new("tmpfs", path, None)],
        Step::PrivateRuntime { path, .. } => vec![Line::new("private", path, None)],
        Step::Bind { kind, src, dst } => {
            let kind = match kind {
                Bind::ReadWrite => "bind",
                Bind::ReadOnly => "ro-bind",
                Bind::TryReadOnly => "ro-bind?",
                Bind::Device => "dev-bind",
            };
            vec![Line::new(kind, dst, Some(src))]
        }
        Step::Dir { path, .. } => vec![Line::new("dir", path, None)],
        Step::Symlink { target, link } => vec![Line::new("symlink", link, Some(target))],
        Step::CopyFile { src, dst, .. } => vec![Line::new("file", dst, Some(src))],
        Step::Overlay { src, dst } => vec![Line::new("overlay", dst, Some(src))],
        Step::ReadOnlyData { dst, .. } => vec![Line::new("ro-data", dst, None)],
        Step::SetEnv { .. } | Step::UnshareNetwork | Step::Chdir(_) => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mounts_are_listed_in_launch_order_after_hidden_paths() {
        let steps = [
            Step::SetEnv {
                key: "SANDBOX_NAME".into(),
                value: "demo".into(),
            },
            Step::ProcAndDev,
            Step::Tmpfs {
                path: "/tmp".into(),
                mode: None,
            },
            Step::Dir {
                path: "/home".into(),
                mode: None,
            },
            Step::Bind {
                kind: Bind::ReadWrite,
                src: "/home/ada/.cargo".into(),
                dst: "/home/ada/.cargo".into(),
            },
            Step::Overlay {
                src: "/home/ada/progs/app".into(),
                dst: "/home/ada/work/app".into(),
            },
            Step::ReadOnlyData {
                data: String::new(),
                dst: "/etc/subuid".into(),
            },
            Step::Symlink {
                target: "usr/bin".into(),
                link: "/bin".into(),
            },
            Step::Chdir("/home/ada/work".into()),
        ];
        let text = render("demo", &["/store".into()], &steps);

        let body: Vec<&str> = text.lines().filter(|l| !l.starts_with('#')).collect();
        assert_eq!(
            body,
            [
                "",
                "network  shared",
                "hidden   /store",
                "tmpfs    /",
                "proc     /proc",
                "dev      /dev",
                "tmpfs    /tmp",
                "dir      /home",
                "bind     /home/ada/.cargo    /home/ada/.cargo",
                "overlay  /home/ada/work/app  /home/ada/progs/app",
                "ro-data  /etc/subuid",
                "symlink  /bin                usr/bin",
            ]
        );
        assert!(text.starts_with("# Layout of the Sable sandbox demo, written at launch.\n"));
    }

    #[test]
    fn a_private_network_and_control_characters_stay_on_their_line() {
        let steps = [
            Step::Bind {
                kind: Bind::TryReadOnly,
                src: "/etc/a\nb".into(),
                dst: "/etc/a\nb".into(),
            },
            Step::UnshareNetwork,
        ];
        let text = render("demo", &[], &steps);
        assert!(text.contains("\nnetwork   private\n"));
        assert!(text.contains("\nro-bind?  /etc/a\\nb  /etc/a\\nb\n"));
    }
}
