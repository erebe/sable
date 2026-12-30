//! Translate sandbox operations to ordered Bubblewrap arguments and run the child.

mod stop_signals;

use anyhow::{Context, Result, ensure};
use rustix::{
    fs::{MemfdFlags, memfd_create},
    io::{FdFlags, fcntl_setfd},
};
use serde::Deserialize;
use std::{
    ffi::{OsStr, OsString},
    fs::{DirBuilder, File, Permissions},
    io::{self, PipeReader, Read, Write},
    os::{
        fd::{AsFd, AsRawFd, BorrowedFd},
        unix::{
            fs::{DirBuilderExt, FileExt, PermissionsExt, fchown},
            process::CommandExt,
        },
    },
    path::Path,
    process::{Child, Command, ExitStatus, Stdio},
};

use super::{account::RuntimeOwner, id_ranges::IdRanges};
use stop_signals::StopSignals;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Bind {
    ReadWrite,
    ReadOnly,
    TryReadOnly,
    Device,
}

pub(crate) struct Bwrap {
    command: Command,
    // Each --file refers to a live descriptor, not the original filename.
    files: Vec<File>,
    // Unlike the file descriptors, the directory must survive until the child exits.
    runtime: Option<tempfile::TempDir>,
}

impl Bwrap {
    pub(crate) fn new() -> Self {
        let mut command = Command::new("bwrap");
        command.args([
            "--die-with-parent",
            "--unshare-pid",
            "--unshare-ipc",
            "--unshare-uts",
            "--unshare-cgroup-try",
        ]);
        Self {
            command,
            files: Vec::new(),
            runtime: None,
        }
    }

    /// Run as root of a new user namespace, with every capability inside it. The
    /// capabilities only count for namespaces that this user namespace owns.
    pub(crate) fn unshare_user_as_root(&mut self) {
        self.command.args([
            "--unshare-user",
            "--uid",
            "0",
            "--gid",
            "0",
            "--cap-add",
            "ALL",
        ]);
    }

    pub(crate) fn unshare_network(&mut self) {
        self.command.arg("--unshare-net");
    }

    pub(crate) fn chdir(&mut self, path: &Path) {
        self.command.arg("--chdir").arg(path);
    }

    /// Start the program with an empty environment. Bubblewrap applies environment
    /// options while parsing, so call this before any `set_env`.
    pub(crate) fn clear_env(&mut self) {
        self.command.arg("--clearenv");
    }

    pub(crate) fn set_env(&mut self, key: &str, value: impl AsRef<OsStr>) {
        self.command.arg("--setenv").arg(key).arg(value);
    }

    pub(crate) fn bind_to(&mut self, kind: Bind, src: &Path, dst: &Path) {
        let flag = match kind {
            Bind::ReadWrite => "--bind",
            Bind::ReadOnly => "--ro-bind",
            Bind::TryReadOnly => "--ro-bind-try",
            Bind::Device => "--dev-bind",
        };
        self.command.arg(flag).arg(src).arg(dst);
    }

    pub(crate) fn dir(&mut self, path: &Path, mode: Option<u32>) {
        self.perms(mode);
        self.command.arg("--dir").arg(path);
    }

    pub(crate) fn symlink(&mut self, target: &Path, link: &Path) {
        self.command.arg("--symlink").arg(target).arg(link);
    }

    fn perms(&mut self, mode: Option<u32>) {
        if let Some(mode) = mode {
            self.command.arg("--perms").arg(format!("{mode:04o}"));
        }
    }

    pub(crate) fn tmpfs(&mut self, path: &Path, mode: Option<u32>) {
        self.perms(mode);
        self.command.arg("--tmpfs").arg(path);
    }

    /// Bubblewrap can set a tmpfs mode but not its owner. Bind a fresh directory
    /// under a root-only parent so the host user cannot enter it via the host path.
    pub(crate) fn private_runtime(&mut self, dst: &Path, owner: RuntimeOwner) -> Result<()> {
        let guard = tempfile::Builder::new()
            .prefix("sbl-runtime-")
            .permissions(Permissions::from_mode(0o700))
            .tempdir_in("/run")
            .context("creating a private runtime parent in /run")?;
        let path = guard.path().join("runtime");
        DirBuilder::new()
            .mode(0o700)
            .create(&path)
            .context("creating the private runtime directory")?;
        let dir = File::open(&path).context("opening the private runtime directory")?;
        dir.set_permissions(Permissions::from_mode(0o700))
            .context("setting private runtime permissions")?;
        fchown(dir, Some(owner.uid), Some(owner.gid))
            .context("setting the private runtime owner")?;
        self.bind_to(Bind::ReadWrite, &path, dst);
        self.runtime = Some(guard);
        Ok(())
    }

    pub(crate) fn proc_and_dev(&mut self) {
        self.command.args(["--proc", "/proc", "--dev", "/dev"]);
    }

    pub(crate) fn overlay(&mut self, src: &Path, upper: &Path, work: &Path, dst: &Path) {
        self.command
            .arg("--overlay-src")
            .arg(src)
            .arg("--overlay")
            .arg(upper)
            .arg(work)
            .arg(dst);
    }

    pub(crate) fn copy_file(&mut self, src: &Path, dst: &Path, mode: Option<u32>) -> Result<()> {
        let file = File::open(src).with_context(|| format!("opening {}", src.display()))?;
        self.perms(mode);
        self.command
            .arg("--file")
            .arg(file.as_raw_fd().to_string())
            .arg(dst);
        self.files.push(file);
        Ok(())
    }

    /// Mount `data` read-only at `dst` as a file that exists only in memory.
    pub(crate) fn ro_bind_data(&mut self, data: &[u8], dst: &Path) -> Result<()> {
        let file = File::from(
            memfd_create("sable-data", MemfdFlags::CLOEXEC).context("creating a memory file")?,
        );
        // Writing at an offset leaves the file position at the start, where bwrap reads.
        file.write_all_at(data, 0)
            .context("writing the memory file")?;
        self.command
            .arg("--ro-bind-data")
            .arg(file.as_raw_fd().to_string())
            .arg(dst);
        self.files.push(file);
        Ok(())
    }

    /// Run the program and wait until the sandbox is gone. Stop signals sent to sbl
    /// go to the program, so it can shut down cleanly. `started` runs on another thread
    /// with the program's host PID once the sandbox is set up and the program started.
    /// Its result comes back with the exit status.
    pub(crate) fn run<T, F>(
        mut self,
        argv: Vec<OsString>,
        started: F,
    ) -> Result<(ExitStatus, Option<T>)>
    where
        T: Send + 'static,
        F: FnOnce(i32) -> T + Send + 'static,
    {
        let signals = StopSignals::catch()?;
        // Bubblewrap reports the PID of the sandbox's init here, which leads to the program.
        let (status, status_writer) = io::pipe().context("creating the bwrap status pipe")?;
        self.pass_to_child([status_writer.as_fd()])?;
        let mut child = self
            .command
            .arg("--json-status-fd")
            .arg(status_writer.as_raw_fd().to_string())
            .arg("--")
            .args(argv)
            .spawn()
            .context("executing bwrap")?;
        // Bubblewrap closes the status pipe before running the program, so once sbl drops
        // its own copy, end of file means Bubblewrap has exited.
        drop(status_writer);
        drop(self.files);
        let forwarder = signals.forward(status, started);
        let status = child.wait().context("waiting for bwrap");
        let started = forwarder.finish();
        Ok((status?, started))
    }

    /// Start the program in a user namespace whose ID maps `newuidmap` and `newgidmap`
    /// write from the host, where `no_new_privs` does not disable them. Bubblewrap
    /// creates the namespaces, reports its child's PID on `--info-fd`, then waits on
    /// `--userns-block-fd` until the maps are in place. The program runs in its own
    /// process group, so signals typed at the terminal reach only the sandbox.
    pub(crate) fn spawn_with_id_maps(
        mut self,
        argv: Vec<OsString>,
        ranges: &IdRanges,
        output: File,
    ) -> Result<Child> {
        let (mut info, info_writer) = io::pipe().context("creating the bwrap info pipe")?;
        let (block_reader, mut block) = io::pipe().context("creating the bwrap block pipe")?;
        self.pass_to_child([info_writer.as_fd(), block_reader.as_fd()])?;
        let mut child = self
            .command
            .arg("--info-fd")
            .arg(info_writer.as_raw_fd().to_string())
            .arg("--userns-block-fd")
            .arg(block_reader.as_raw_fd().to_string())
            .arg("--")
            .args(argv)
            .stdin(Stdio::null())
            .stdout(output.try_clone().context("duplicating the log file")?)
            .stderr(output)
            .process_group(0)
            .spawn()
            .context("executing bwrap")?;
        // Bubblewrap closes its info descriptor before blocking, so end of file follows
        // the PID once sbl drops its own copy.
        drop((info_writer, block_reader));
        drop(self.files);
        // Any byte, or end of file, lets Bubblewrap continue. Kill it instead unless
        // both maps are written, so the program never runs with a partial map.
        let mapped = read_child_pid(&mut info)
            .and_then(|pid| write_id_maps(pid, ranges))
            .and_then(|()| block.write_all(b"1").context("unblocking bwrap"));
        if let Err(error) = mapped {
            // The child may already have exited, which is what the error reports.
            let _ = child.kill();
            let _ = child.wait();
            return Err(error);
        }
        Ok(child)
    }

    /// Keep the copied files and `extra` open across exec, for Bubblewrap to read.
    /// Every other descriptor of sbl, such as the sandbox lock, stays private.
    fn pass_to_child<const N: usize>(&self, extra: [BorrowedFd<'_>; N]) -> Result<()> {
        for fd in extra.into_iter().chain(self.files.iter().map(AsFd::as_fd)) {
            fcntl_setfd(fd, FdFlags::empty()).context("passing file to bwrap")?;
        }
        Ok(())
    }
}

/// What Bubblewrap writes to `--info-fd` once it has created the namespaces.
#[derive(Deserialize)]
struct Info {
    /// The child in the new namespaces, as seen from the host.
    #[serde(rename = "child-pid")]
    child_pid: u32,
}

fn read_child_pid(info: &mut PipeReader) -> Result<u32> {
    let mut text = String::new();
    info.read_to_string(&mut text)
        .context("reading the bwrap info")?;
    ensure!(
        !text.trim().is_empty(),
        "bwrap exited before creating the namespaces"
    );
    // JSON is YAML, so the config parser reads it.
    let info: Info = serde_saphyr::from_str(&text)
        .with_context(|| format!("parsing the bwrap info {}", text.trim()))?;
    Ok(info.child_pid)
}

fn write_id_maps(pid: u32, ranges: &IdRanges) -> Result<()> {
    for (tool, map) in [
        ("newuidmap", ranges.uid_map()),
        ("newgidmap", ranges.gid_map()),
    ] {
        let output = Command::new(tool)
            .arg(pid.to_string())
            .args(&map)
            .output()
            .with_context(|| format!("running {tool}, from shadow"))?;
        ensure!(
            output.status.success(),
            "{tool} {pid} {} failed ({}): {}",
            map.join(OsStr::new(" ")).to_string_lossy(),
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_overlay_layers_and_nested_mounts_in_order() {
        let mut bwrap = Bwrap::new();
        let start = bwrap.command.get_args().len();
        bwrap.overlay(
            Path::new("/source"),
            Path::new("/my upper"),
            Path::new("/work"),
            Path::new("/data"),
        );
        let shared = Path::new("/data/shared");
        bwrap.bind_to(Bind::ReadOnly, shared, shared);

        let args = bwrap.command.get_args().skip(start).collect::<Vec<_>>();
        assert_eq!(
            args,
            [
                "--overlay-src",
                "/source",
                "--overlay",
                "/my upper",
                "/work",
                "/data",
                "--ro-bind",
                "/data/shared",
                "/data/shared",
            ]
        );
    }

    #[test]
    fn root_in_a_new_user_namespace_gets_every_capability_there() {
        let mut bwrap = Bwrap::new();
        let start = bwrap.command.get_args().len();
        bwrap.unshare_user_as_root();
        let args = bwrap.command.get_args().skip(start).collect::<Vec<_>>();
        assert_eq!(
            args,
            [
                "--unshare-user",
                "--uid",
                "0",
                "--gid",
                "0",
                "--cap-add",
                "ALL"
            ]
        );
    }

    #[test]
    #[ignore = "requires Bubblewrap, newuidmap, newgidmap and subordinate IDs for $USER"]
    fn the_namespace_maps_root_and_the_subordinate_ranges() -> Result<()> {
        use crate::utils::id_ranges;
        use std::io::{Seek, SeekFrom};

        let ranges = id_ranges::discover(&std::env::var("USER")?)?;
        let mut bwrap = Bwrap::new();
        bwrap.unshare_user_as_root();
        bwrap.bind_to(Bind::ReadOnly, Path::new("/"), Path::new("/"));
        bwrap.proc_and_dev();
        let mut output = tempfile::tempfile()?;
        let mut child = bwrap.spawn_with_id_maps(
            vec!["cat".into(), "/proc/self/uid_map".into()],
            &ranges,
            output.try_clone()?,
        )?;
        assert!(child.wait()?.success());
        let mut map = String::new();
        output.seek(SeekFrom::Start(0))?;
        output.read_to_string(&mut map)?;
        let lines: Vec<Vec<&str>> = map
            .lines()
            .map(|l| l.split_whitespace().collect())
            .collect();
        assert_eq!(lines[0], ["0", &ranges.uid().to_string(), "1"], "{map}");
        assert!(lines.len() > 1, "{map}");
        Ok(())
    }

    #[test]
    #[ignore = "requires unprivileged Bubblewrap"]
    fn data_is_mounted_read_only_from_memory() -> Result<()> {
        let mut bwrap = Bwrap::new();
        bwrap.bind_to(Bind::ReadOnly, Path::new("/"), Path::new("/"));
        bwrap.tmpfs(Path::new("/run"), None);
        bwrap.ro_bind_data(b"from memory\n", Path::new("/run/sable/data"))?;

        let (status, _) = bwrap.run(
            vec![
                "/bin/sh".into(),
                "-ec".into(),
                r#"test "$(cat /run/sable/data)" = 'from memory' && ! echo x 2>/dev/null >/run/sable/data"#
                    .into(),
            ],
            |_| (),
        )?;
        assert!(status.success());
        Ok(())
    }

    #[test]
    #[ignore = "requires unprivileged Bubblewrap"]
    fn passes_open_file_to_bwrap_after_source_is_removed() -> Result<()> {
        let mut bwrap = Bwrap::new();
        bwrap.bind_to(Bind::ReadOnly, Path::new("/"), Path::new("/"));
        bwrap.tmpfs(Path::new("/tmp"), None);

        let source = tempfile::NamedTempFile::new_in("/tmp")?;
        let path = source.path().to_owned();
        std::fs::write(&path, "from descriptor")?;
        bwrap.copy_file(&path, &path, Some(0o644))?;
        source.close()?;

        let (status, _) = bwrap.run(
            vec![
                "/bin/sh".into(),
                "-ec".into(),
                r#"test "$(cat "$1")" = 'from descriptor' && test "$(stat -c %a "$1")" = 644"#
                    .into(),
                "sh".into(),
                path.into_os_string(),
            ],
            |_| (),
        )?;
        assert!(status.success());
        Ok(())
    }
}
