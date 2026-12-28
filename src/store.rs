//! The on-disk layout and advisory locks are shared with the Bash version.

use anyhow::{Context, Result, bail, ensure};
use rustix::{
    fs::OFlags,
    process::{Uid, getuid},
};
use std::{
    fs::{self, DirBuilder, File, Permissions, TryLockError},
    io::ErrorKind,
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    time::SystemTime,
};

// Entries of a sandbox directory. The Bash version reads the same names.
const UPPER: &str = "upper";
const WORK: &str = "work";
const LOCK: &str = ".lock";
const CREATED: &str = ".created";
const CONFIG: &str = "config.yaml";
const CONTAINERS: &str = "containers";

pub(crate) struct Store {
    root: PathBuf,
}

/// Owning the file keeps the exclusive lock, when acquired, until the operation finishes.
/// Callers reach entries through methods, so the directory layout stays in this module.
pub(crate) struct Sandbox {
    path: PathBuf,
    _lock: File,
    /// Another process held the lock and `Lock::IgnoreBusy` bypassed it.
    bypassed_lock: bool,
}

#[derive(PartialEq, Eq)]
pub(crate) enum Mode {
    Create,
    Modify,
}

/// What to do when another process holds the sandbox lock.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Lock {
    /// Fail with a busy sandbox.
    Required,
    /// Warn and continue without the lock. The caller races the lock holder.
    IgnoreBusy,
}

impl Store {
    pub(crate) fn new(root: &Path) -> Result<Self> {
        ensure!(!root.is_symlink(), "sandbox root cannot be a symbolic link");
        // Resolve existing ancestors even when the store hasn't been created yet.
        let root = std::path::absolute(root)?;
        let base = root
            .ancestors()
            .find(|p| p.exists())
            .context("no existing ancestor of sandbox root")?;
        let root = base.canonicalize()?.join(root.strip_prefix(base)?);
        ensure!(
            root != Path::new("/")
                && !root
                    .components()
                    .any(|c| c == std::path::Component::ParentDir),
            "invalid sandbox root {}",
            root.display()
        );
        Ok(Self { root })
    }

    /// The validated, absolute store directory.
    pub(crate) fn root(&self) -> &Path {
        &self.root
    }

    fn check(&self) -> Result<()> {
        let meta = self
            .root
            .symlink_metadata()
            .with_context(|| format!("opening sandbox store {}", self.root.display()))?;
        ensure!(
            meta.is_dir() && usable_by(meta.uid(), getuid()) && meta.mode() & 0o077 == 0,
            "{} must be a private directory owned by you (mode 0700)",
            self.root.display()
        );
        Ok(())
    }

    /// Names of the sandboxes in the store, sorted. A missing store has none.
    pub(crate) fn names(&self) -> Result<Vec<String>> {
        if !self.root.try_exists()? {
            return Ok(Vec::new());
        }
        self.check()?;
        let mut names = Vec::new();
        for entry in self.root.read_dir()? {
            let entry = entry?;
            if entry.file_type()?.is_dir() && entry.path().join(UPPER).is_dir() {
                names.push(entry.file_name().to_string_lossy().into_owned());
            }
        }
        names.sort();
        Ok(names)
    }

    /// Whether another process holds the sandbox lock: a launch, or a merge or removal.
    /// A sandbox that never launched has no lock file and is not running.
    pub(crate) fn is_running(&self, name: &str) -> Result<bool> {
        let path = self.inspect(name)?.join(LOCK);
        let lock = match File::options()
            .read(true)
            .custom_flags(OFlags::NOFOLLOW.bits() as i32)
            .open(&path)
        {
            Ok(lock) => lock,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(false),
            Err(error) => {
                return Err(error).with_context(|| format!("opening {}", path.display()));
            }
        };
        // flock cannot be queried without taking it. The shared probe lasts until the
        // file closes on return, so a launch racing it only rarely reports a busy sandbox.
        match lock.try_lock_shared() {
            Ok(()) => Ok(false),
            Err(TryLockError::WouldBlock) => Ok(true),
            Err(TryLockError::Error(error)) => {
                Err(error).with_context(|| format!("probing sandbox {name}"))
            }
        }
    }

    /// The named sandbox's directory, whether or not it exists.
    pub(crate) fn sandbox_dir(&self, name: &str) -> PathBuf {
        self.root.join(name)
    }

    /// Whether a sandbox, possibly damaged, already uses this name.
    pub(crate) fn contains(&self, name: &str) -> Result<bool> {
        Ok(self.sandbox_dir(name).try_exists()?)
    }

    /// A live diff may read a running sandbox without acquiring its lock.
    pub(crate) fn inspect_upper(&self, name: &str) -> Result<PathBuf> {
        let path = self.inspect(name)?;
        check_layers(&path, false)?;
        Ok(path.join(UPPER))
    }

    /// The saved config of a sandbox that may be running. A config is only ever
    /// published by renaming a complete file, so reading it needs no lock.
    pub(crate) fn inspect_config(&self, name: &str) -> Result<PathBuf> {
        Ok(self.inspect(name)?.join(CONFIG))
    }

    fn inspect(&self, name: &str) -> Result<PathBuf> {
        self.check()?;
        let path = self.sandbox_dir(name);
        check_sandbox(&path)?;
        Ok(path)
    }

    /// Hold only the config lock across a layout read-modify-write. A running
    /// sandbox uses its in-memory plan and need not release its runtime lock.
    pub(crate) fn open_for_layout(&self, name: &str) -> Result<Sandbox> {
        let path = self.inspect(name)?;
        let lock = lock_config(&path)?;
        check_layers(&path, false)?;
        Ok(Sandbox {
            path,
            _lock: lock,
            bypassed_lock: false,
        })
    }

    pub(crate) fn open(&self, name: &str, mode: Mode) -> Result<Sandbox> {
        self.open_with(name, mode, Lock::Required)
    }

    /// Open an existing sandbox. With `Lock::IgnoreBusy`, the lock is still taken
    /// when free, so only an existing holder is bypassed: the caller reports it
    /// through `Sandbox::bypassed_lock`, as a terminal browser cannot print.
    pub(crate) fn open_existing(&self, name: &str, lock: Lock) -> Result<Sandbox> {
        self.open_with(name, Mode::Modify, lock)
    }

    fn open_with(&self, name: &str, mode: Mode, lock_policy: Lock) -> Result<Sandbox> {
        let create = mode == Mode::Create;
        if create {
            DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(&self.root)
                .with_context(|| {
                    format!(
                        "creating {} (choose a private, writable sandbox root)",
                        self.root.display()
                    )
                })?;
        }
        self.check()?;
        let path = self.sandbox_dir(name);
        if create {
            DirBuilder::new().mode(0o700).create(&path)?;
        }
        check_sandbox(&path)?;
        let lock = File::options()
            .write(true)
            .create(true)
            .truncate(false)
            .custom_flags(OFlags::NOFOLLOW.bits() as i32)
            .open(path.join(LOCK))?;
        let bypassed_lock = match lock.try_lock() {
            Ok(()) => false,
            Err(TryLockError::WouldBlock) if lock_policy == Lock::IgnoreBusy => true,
            Err(TryLockError::WouldBlock) => bail!("sandbox {name} is busy"),
            Err(TryLockError::Error(error)) => {
                return Err(error).with_context(|| format!("locking sandbox {name}"));
            }
        };
        if create {
            File::create_new(path.join(CREATED))?;
        }
        check_layers(&path, create)?;
        Ok(Sandbox {
            path,
            _lock: lock,
            bypassed_lock,
        })
    }
}

/// Lock the directory, not config.yaml: an atomic replacement changes the file's inode.
fn lock_config(path: &Path) -> Result<File> {
    let dir = File::options()
        .read(true)
        .custom_flags((OFlags::DIRECTORY | OFlags::NOFOLLOW).bits() as i32)
        .open(path)
        .with_context(|| format!("opening sandbox directory {}", path.display()))?;
    match dir.try_lock() {
        Ok(()) => (),
        Err(TryLockError::WouldBlock) => bail!("sandbox config at {} is busy", path.display()),
        Err(TryLockError::Error(error)) => {
            return Err(error)
                .with_context(|| format!("locking sandbox config at {}", path.display()));
        }
    }
    // Deletion may have finished between open and try_lock, releasing the old
    // directory's lock. Never edit a new sandbox that reused the same name.
    let meta = dir
        .metadata()
        .context("checking locked sandbox directory")?;
    ensure!(
        meta.nlink() != 0,
        "sandbox at {} was removed",
        path.display()
    );
    Ok(dir)
}

fn check_sandbox(path: &Path) -> Result<()> {
    ensure!(
        path.symlink_metadata()
            .is_ok_and(|m| m.is_dir() && usable_by(m.uid(), getuid())),
        "no sandbox directory at {}",
        path.display()
    );
    Ok(())
}

/// Root may use a store owned by another user, so `sudo sbl` reaches that
/// user's sandboxes. It then trusts content the owner can write: hooks in
/// `config.yaml` run as root and merges copy `upper/` onto the host as root.
fn usable_by(owner: u32, caller: Uid) -> bool {
    caller.is_root() || owner == caller.as_raw()
}

fn check_layers(path: &Path, create: bool) -> Result<()> {
    for sub in [UPPER, WORK] {
        let dir = path.join(sub);
        if create && !dir.try_exists()? {
            fs::create_dir(&dir)?;
        }
        ensure!(
            dir.symlink_metadata().is_ok_and(|m| m.is_dir()),
            "invalid sandbox directory {}",
            dir.display()
        );
    }
    Ok(())
}

impl Sandbox {
    /// Whether another process holds the lock this sandbox was opened without.
    pub(crate) fn bypassed_lock(&self) -> bool {
        self.bypassed_lock
    }

    /// The sandbox directory, for display and for the `SANDBOX` variable.
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn upper(&self) -> PathBuf {
        self.path.join(UPPER)
    }

    fn work(&self) -> PathBuf {
        self.path.join(WORK)
    }

    /// The saved launch plan. Its format belongs to the launch command.
    pub(crate) fn config_file(&self) -> PathBuf {
        self.path.join(CONFIG)
    }

    /// The private Podman service's state: images, volumes and its API socket.
    /// Its layout belongs to the launch command.
    pub(crate) fn containers_dir(&self) -> PathBuf {
        self.path.join(CONTAINERS)
    }

    /// Host paths modified after this time conflict with a merge: the sandbox's
    /// creation, or its last full merge. Sandboxes from before the stamp existed
    /// fall back to the age of the upper layer.
    pub(crate) fn baseline(&self) -> Result<SystemTime> {
        let stamp = self.path.join(CREATED);
        match stamp.symlink_metadata() {
            Ok(meta) => {
                ensure!(meta.is_file(), "invalid {CREATED} stamp");
                Ok(meta.modified()?)
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {
                eprintln!("Warning: no {CREATED} stamp, using the age of {UPPER}/");
                Ok(self.upper().metadata()?.modified()?)
            }
            Err(error) => Err(error).with_context(|| format!("checking {}", stamp.display())),
        }
    }

    /// Measure later conflicts from now. Only a full merge may call this: a partial
    /// one would hide conflicts outside the merged subtree.
    pub(crate) fn mark_merged(&self) -> Result<()> {
        File::options()
            .write(true)
            .create(true)
            .truncate(false)
            .custom_flags(OFlags::NOFOLLOW.bits() as i32)
            .open(self.path.join(CREATED))?
            .set_modified(SystemTime::now())?;
        Ok(())
    }

    pub(crate) fn prepare_layers(&self, path: &Path) -> Result<(PathBuf, PathBuf)> {
        let upper = layer_dir(&self.upper(), path)?;
        let work = layer_dir(&self.work(), path)?;
        Ok((upper, work))
    }

    pub(crate) fn remove(&self) -> Result<()> {
        // OverlayFS can leave mode-000 directories in work/. Never chmod files
        // or follow symlinks from the overlay into the host filesystem.
        fn unlock_dirs(path: &Path) -> Result<()> {
            let mode = path.symlink_metadata()?.mode();
            if mode & 0o700 != 0o700 {
                fs::set_permissions(path, Permissions::from_mode(0o700))?;
            }
            for entry in path.read_dir()? {
                let entry = entry?;
                if entry.file_type()?.is_dir() {
                    unlock_dirs(&entry.path())?;
                }
            }
            Ok(())
        }
        let _config_lock = lock_config(&self.path)?;
        unlock_dirs(&self.path)?;
        fs::remove_dir_all(&self.path)?;
        Ok(())
    }
}

/// Recreate the host path inside a layer, rejecting symlinks at every level.
fn layer_dir(base: &Path, path: &Path) -> Result<PathBuf> {
    let mut dir = base.to_owned();
    for component in path.strip_prefix("/")? {
        dir.push(component);
        if !dir.try_exists()? {
            fs::create_dir(&dir)?;
        }
        ensure!(
            dir.symlink_metadata()?.is_dir(),
            "invalid overlay directory {}",
            dir.display()
        );
    }
    Ok(dir)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn temp_store() -> Result<(tempfile::TempDir, Store)> {
        let temp = tempfile::tempdir()?;
        let store = Store::new(&temp.path().join("store"))?;
        Ok((temp, store))
    }

    fn set_modified(path: &Path, time: SystemTime) -> Result<()> {
        File::open(path)?.set_modified(time)?;
        Ok(())
    }

    fn long_ago() -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000)
    }

    #[test]
    fn merge_baseline_is_the_creation_stamp_until_a_full_merge() -> Result<()> {
        let (_temp, store) = temp_store()?;
        let sandbox = store.open("demo", Mode::Create)?;
        set_modified(&sandbox.path.join(CREATED), long_ago())?;
        assert_eq!(sandbox.baseline()?, long_ago());
        sandbox.mark_merged()?;
        assert!(sandbox.baseline()? > long_ago());
        Ok(())
    }

    #[test]
    fn merge_baseline_falls_back_to_the_upper_layer_without_a_stamp() -> Result<()> {
        let (_temp, store) = temp_store()?;
        let sandbox = store.open("demo", Mode::Create)?;
        fs::remove_file(sandbox.path.join(CREATED))?;
        set_modified(&sandbox.upper(), long_ago())?;
        assert_eq!(sandbox.baseline()?, long_ago());
        Ok(())
    }

    #[test]
    fn only_the_owner_or_root_may_use_a_store() {
        let owner = 1000;
        assert!(usable_by(owner, Uid::from_raw(owner)));
        assert!(usable_by(owner, Uid::ROOT));
        assert!(!usable_by(owner, Uid::from_raw(1001)));
    }

    #[test]
    fn merge_baseline_rejects_a_stamp_that_is_not_a_file() -> Result<()> {
        let (_temp, store) = temp_store()?;
        let sandbox = store.open("demo", Mode::Create)?;
        fs::remove_file(sandbox.path.join(CREATED))?;
        fs::create_dir(sandbox.path.join(CREATED))?;
        assert!(sandbox.baseline().is_err());
        Ok(())
    }

    #[test]
    fn creating_a_sandbox_makes_a_private_store_with_layers_and_a_stamp() -> Result<()> {
        let (_temp, store) = temp_store()?;
        assert!(!store.contains("demo")?);
        let sandbox = store.open("demo", Mode::Create)?;
        assert!(store.contains("demo")?);
        assert_eq!(sandbox.path(), store.sandbox_dir("demo"));
        assert_eq!(store.root.metadata()?.mode() & 0o777, 0o700);
        for entry in [UPPER, WORK] {
            assert!(sandbox.path.join(entry).is_dir(), "{entry}");
        }
        assert!(sandbox.path.join(CREATED).is_file());
        drop(sandbox);
        assert!(store.open("demo", Mode::Create).is_err());
        Ok(())
    }

    #[test]
    fn a_held_lock_makes_the_sandbox_busy_unless_the_caller_ignores_it() -> Result<()> {
        let (_temp, store) = temp_store()?;
        let holder = store.open("demo", Mode::Create)?;
        let error = store.open("demo", Mode::Modify).err().context("opened")?;
        assert!(error.to_string().contains("busy"), "{error}");
        assert!(
            store
                .open_existing("demo", Lock::IgnoreBusy)?
                .bypassed_lock()
        );
        drop(holder);
        assert!(
            !store
                .open_existing("demo", Lock::IgnoreBusy)?
                .bypassed_lock()
        );
        store.open_existing("demo", Lock::Required)?;
        Ok(())
    }

    #[test]
    fn layers_mirror_host_paths_and_refuse_symlinks() -> Result<()> {
        let (temp, store) = temp_store()?;
        let sandbox = store.open("demo", Mode::Create)?;
        let (upper, work) = sandbox.prepare_layers(Path::new("/home/ada"))?;
        assert_eq!(upper, sandbox.upper().join("home/ada"));
        assert_eq!(work, sandbox.path.join(WORK).join("home/ada"));
        assert!(upper.is_dir() && work.is_dir());
        std::os::unix::fs::symlink(temp.path(), sandbox.upper().join("link"))?;
        assert!(sandbox.prepare_layers(Path::new("/link/child")).is_err());
        Ok(())
    }

    #[test]
    fn a_sandbox_runs_only_while_another_process_holds_its_lock() -> Result<()> {
        let (_temp, store) = temp_store()?;
        let holder = store.open("demo", Mode::Create)?;
        assert!(store.is_running("demo")?);
        drop(holder);
        assert!(!store.is_running("demo")?);
        // Probing leaves the lock free for the next launch.
        drop(store.open("demo", Mode::Modify)?);
        fs::remove_file(store.sandbox_dir("demo").join(LOCK))?;
        assert!(!store.is_running("demo")?);
        assert!(store.is_running("missing").is_err());
        Ok(())
    }

    #[test]
    fn config_edits_exclude_other_edits_and_deletion_but_not_the_runtime_lock() -> Result<()> {
        let (_temp, store) = temp_store()?;
        let sandbox = store.open("demo", Mode::Create)?;
        let edit = store.open_for_layout("demo")?;
        assert!(store.open_for_layout("demo").is_err());
        assert!(sandbox.remove().is_err());
        assert!(store.contains("demo")?);
        drop(edit);
        sandbox.remove()?;
        Ok(())
    }

    #[test]
    fn remove_deletes_directories_overlayfs_left_unreadable() -> Result<()> {
        let (_temp, store) = temp_store()?;
        let sandbox = store.open("demo", Mode::Create)?;
        let locked = sandbox.path.join(WORK).join("index");
        fs::create_dir_all(locked.join("inner"))?;
        fs::set_permissions(&locked, Permissions::from_mode(0o000))?;
        sandbox.remove()?;
        assert!(!store.contains("demo")?);
        Ok(())
    }
}
