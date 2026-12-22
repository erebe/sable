//! Translate sandbox operations to ordered Bubblewrap arguments and run the child.

use anyhow::{Context, Result};
use rustix::{
    fs::{MemfdFlags, memfd_create},
    io::{FdFlags, fcntl_setfd},
};
use std::{
    ffi::{OsStr, OsString},
    fs::File,
    io,
    os::{
        fd::{AsFd, AsRawFd},
        unix::fs::FileExt,
    },
    path::Path,
    process::{Command, ExitStatus},
};

use super::stop_signals::StopSignals;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bind {
    ReadWrite,
    ReadOnly,
    TryReadOnly,
    Device,
}

pub struct Bwrap {
    command: Command,
    // Each --file refers to a live descriptor, not the original filename.
    files: Vec<File>,
}

impl Bwrap {
    pub fn new() -> Self {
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
        }
    }

    pub fn unshare_network(&mut self) {
        self.command.arg("--unshare-net");
    }

    pub fn chdir(&mut self, path: &Path) {
        self.command.arg("--chdir").arg(path);
    }

    pub fn set_env(&mut self, key: &str, value: impl AsRef<OsStr>) {
        self.command.arg("--setenv").arg(key).arg(value);
    }

    pub fn bind_to(&mut self, kind: Bind, src: &Path, dst: &Path) {
        let flag = match kind {
            Bind::ReadWrite => "--bind",
            Bind::ReadOnly => "--ro-bind",
            Bind::TryReadOnly => "--ro-bind-try",
            Bind::Device => "--dev-bind",
        };
        self.command.arg(flag).arg(src).arg(dst);
    }

    pub fn dir(&mut self, path: &Path) {
        self.command.arg("--dir").arg(path);
    }

    pub fn symlink(&mut self, target: &Path, link: &Path) {
        self.command.arg("--symlink").arg(target).arg(link);
    }

    fn perms(&mut self, mode: Option<u32>) {
        if let Some(mode) = mode {
            self.command.arg("--perms").arg(format!("{mode:04o}"));
        }
    }

    pub fn tmpfs(&mut self, path: &Path, mode: Option<u32>) {
        self.perms(mode);
        self.command.arg("--tmpfs").arg(path);
    }

    pub fn proc_and_dev(&mut self) {
        self.command.args(["--proc", "/proc", "--dev", "/dev"]);
    }

    pub fn overlay(&mut self, src: &Path, upper: &Path, work: &Path, dst: &Path) {
        self.command
            .arg("--overlay-src")
            .arg(src)
            .arg("--overlay")
            .arg(upper)
            .arg(work)
            .arg(dst);
    }

    pub fn copy_file(&mut self, src: &Path, dst: &Path, mode: Option<u32>) -> Result<()> {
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
    pub fn ro_bind_data(&mut self, data: &[u8], dst: &Path) -> Result<()> {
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
    pub fn run<T, F>(mut self, argv: Vec<OsString>, started: F) -> Result<(ExitStatus, Option<T>)>
    where
        T: Send + 'static,
        F: FnOnce(i32) -> T + Send + 'static,
    {
        let signals = StopSignals::catch()?;
        // Bubblewrap reports the PID of the sandbox's init here, which leads to the program.
        let (status, status_writer) = io::pipe().context("creating the bwrap status pipe")?;
        // Only the copied files and the status pipe need to survive exec. The launcher
        // owns the lock.
        for fd in self
            .files
            .iter()
            .map(AsFd::as_fd)
            .chain([status_writer.as_fd()])
        {
            fcntl_setfd(fd, FdFlags::empty()).context("passing file to bwrap")?;
        }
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
