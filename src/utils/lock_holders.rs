//! Find and signal the processes that hold an flock on a file.
//!
//! `/proc/locks` names the locked file by device and inode, but on OverlayFS and Btrfs
//! its device differs from the one `stat` reports. Instead, look for open files with the
//! same identity as the lock file and read each one's `fdinfo`, whose `lock:` lines list
//! only the locks held through that open file.

use anyhow::{Context, Result};
use rustix::{
    io::Errno,
    process::{Pid, PidfdFlags, Signal, pidfd_open, pidfd_send_signal},
};
use std::{
    fs, io,
    os::{fd::OwnedFd, unix::fs::MetadataExt},
    path::Path,
};

/// A file's identity, the same through any path or open descriptor.
#[derive(Clone, Copy, PartialEq, Eq)]
struct FileId {
    dev: u64,
    ino: u64,
}

impl FileId {
    fn of(path: &Path) -> io::Result<Self> {
        let meta = fs::metadata(path)?;
        Ok(Self {
            dev: meta.dev(),
            ino: meta.ino(),
        })
    }
}

/// PIDs of the visible processes holding an flock on `file`. Processes of other users
/// cannot be inspected and are left out.
fn holders(file: &Path) -> Result<Vec<i32>> {
    let id = FileId::of(file).with_context(|| format!("checking {}", file.display()))?;
    let mut pids = Vec::new();
    for entry in fs::read_dir("/proc").context("listing processes")? {
        let entry = entry.context("listing processes")?;
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse().ok())
        else {
            continue;
        };
        // A process can exit or deny access during the scan.
        if holds_flock(pid, id).unwrap_or(false) {
            pids.push(pid);
        }
    }
    Ok(pids)
}

/// Send SIGTERM to each process holding an flock on `file`, and return a pidfd for each
/// one that got it, so the caller can wait for it to exit.
pub fn terminate(file: &Path) -> Result<Vec<OwnedFd>> {
    let id = FileId::of(file).with_context(|| format!("checking {}", file.display()))?;
    let mut signalled = Vec::new();
    for pid in holders(file)? {
        let Some(raw) = Pid::from_raw(pid) else {
            continue;
        };
        let pidfd = match pidfd_open(raw, PidfdFlags::empty()) {
            Ok(pidfd) => pidfd,
            Err(Errno::SRCH) => continue,
            Err(error) => return Err(error).with_context(|| format!("opening process {pid}")),
        };
        // Check again through the pidfd's process: the PID may have been reused since
        // the scan, and the pidfd keeps naming the process checked here.
        if !holds_flock(pid, id).unwrap_or(false) {
            continue;
        }
        match pidfd_send_signal(&pidfd, Signal::TERM) {
            Ok(()) => signalled.push(pidfd),
            Err(Errno::SRCH) => (),
            Err(error) => return Err(error).with_context(|| format!("stopping process {pid}")),
        }
    }
    Ok(signalled)
}

fn holds_flock(pid: i32, id: FileId) -> io::Result<bool> {
    for fd in fs::read_dir(format!("/proc/{pid}/fd"))? {
        let fd = fd?;
        if FileId::of(&fd.path()).ok() != Some(id) {
            continue;
        }
        let info = fs::read_to_string(format!(
            "/proc/{pid}/fdinfo/{}",
            fd.file_name().to_string_lossy()
        ))?;
        if lists_flock(&info) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Lock lines look like `lock:<tab>1: FLOCK  ADVISORY  WRITE 4242 00:2a:1234 0 EOF`.
fn lists_flock(fdinfo: &str) -> bool {
    fdinfo.lines().any(|line| {
        line.strip_prefix("lock:")
            .is_some_and(|lock| lock.split_whitespace().nth(1) == Some("FLOCK"))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;

    fn own_pid() -> i32 {
        i32::try_from(std::process::id()).expect("Linux PIDs fit in an i32")
    }

    #[test]
    fn only_flock_lines_count_as_holding_the_lock() {
        assert!(lists_flock(
            "pos:\t0\nflags:\t02100002\nlock:\t1: FLOCK  ADVISORY  WRITE 42 00:2a:7 0 EOF\n"
        ));
        assert!(lists_flock(
            "lock:\t3: FLOCK  ADVISORY  READ 42 00:2a:7 0 EOF"
        ));
        assert!(!lists_flock(
            "lock:\t1: POSIX  ADVISORY  WRITE 42 00:2a:7 0 EOF"
        ));
        assert!(!lists_flock("pos:\t0\nflags:\t02100002\n"));
    }

    #[test]
    fn a_process_holds_the_lock_only_while_it_is_locked() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join(".lock");
        let file = File::create(&path)?;
        assert!(!holders(&path)?.contains(&own_pid()));
        file.lock()?;
        assert!(holders(&path)?.contains(&own_pid()));
        // Another file with a lock is not this one.
        let other = File::create(temp.path().join("other"))?;
        other.lock()?;
        file.unlock()?;
        assert!(!holders(&path)?.contains(&own_pid()));
        Ok(())
    }
}
