//! Use another user's home, shell and runtime directory while staying root.
//!
//! `sudo sbl` runs with root's home, which would select root's profiles and expand
//! `~` to `/root`. `-u USER` replaces the variables that describe the account. The rest
//! of sbl then reads them as if that user had started it.

use anyhow::{Context, Result, bail, ensure};
use rustix::process::getuid;
use std::{
    env,
    ffi::OsString,
    os::unix::ffi::OsStringExt,
    path::{Path, PathBuf},
    process::Command,
};

/// Where systemd-logind creates each user's runtime directory.
pub(crate) const RUNTIME_DIRS: &str = "/run/user";
/// passwd(5): the shell of an account whose shell field is empty.
const DEFAULT_SHELL: &str = "/bin/sh";

/// Ownership for the private runtime directory, not process credentials.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RuntimeOwner {
    pub uid: u32,
    pub gid: u32,
}

impl RuntimeOwner {
    /// Reject the sentinel that chown interprets as leaving an ID unchanged.
    fn parse(uid: &str, gid: &str) -> Result<Self> {
        let uid = uid.parse().context("reading the uid")?;
        let gid = gid.parse().context("reading the gid")?;
        ensure!(uid != u32::MAX && gid != u32::MAX, "invalid runtime owner");
        Ok(Self { uid, gid })
    }
}

impl std::str::FromStr for RuntimeOwner {
    type Err = anyhow::Error;

    fn from_str(value: &str) -> Result<Self> {
        let (uid, gid) = value.split_once(':').context("expected uid:gid")?;
        Self::parse(uid, gid)
    }
}

/// The fields of a passwd entry that describe a user's session.
#[derive(Debug, PartialEq, Eq)]
struct Account {
    name: OsString,
    owner: RuntimeOwner,
    home: PathBuf,
    shell: OsString,
}

/// A variable with its new value, or `None` to unset it.
type Change = (&'static str, Option<OsString>);

/// Make this process, and the ones it starts, use the home, shell and runtime
/// directory of `user`, a name or a uid. The uid of the process does not change.
///
/// Call it only while the process has a single thread.
pub(crate) fn assume(user: &str) -> Result<RuntimeOwner> {
    ensure!(
        getuid().is_root(),
        "--user needs root: it selects whose home and profiles to use, for example 'sudo sbl --user {user} ...'"
    );
    let account = lookup(user)?;
    let owner = account.owner;
    for (key, value) in changes(account, Path::new(RUNTIME_DIRS)) {
        // SAFETY: the caller guarantees that no other thread exists, so none can
        // read or write the environment during these calls.
        unsafe {
            match value {
                Some(value) => env::set_var(key, value),
                None => env::remove_var(key),
            }
        }
    }
    Ok(owner)
}

/// Ask `getent`, which also knows the accounts that are not in `/etc/passwd`.
fn lookup(user: &str) -> Result<Account> {
    let output = Command::new("getent")
        .args(["passwd", "--", user])
        .output()
        .context("running getent to look up --user")?;
    ensure!(
        output.status.success(),
        "no account for --user {user:?} (getent: {})",
        output.status
    );
    parse(&output.stdout).with_context(|| format!("reading the account of {user:?}"))
}

/// Parse a passwd entry, `NAME:PASSWORD:UID:GID:COMMENT:HOME:SHELL`. The comment and
/// the paths may hold any byte, so only the numeric IDs are read as text.
fn parse(entry: &[u8]) -> Result<Account> {
    let entry = entry.strip_suffix(b"\n").unwrap_or(entry);
    let fields: Vec<&[u8]> = entry.split(|byte| *byte == b':').collect();
    let &[name, _password, uid, gid, _comment, home, shell] = fields.as_slice() else {
        bail!("expected 7 passwd fields, found {}", fields.len());
    };
    let text = |field: &[u8]| OsString::from_vec(field.to_vec());
    let home = PathBuf::from(text(home));
    ensure!(
        home.is_absolute(),
        "the home directory {home:?} is not an absolute path"
    );
    Ok(Account {
        name: text(name),
        owner: RuntimeOwner::parse(str::from_utf8(uid)?, str::from_utf8(gid)?)?,
        home,
        shell: if shell.is_empty() {
            DEFAULT_SHELL.into()
        } else {
            text(shell)
        },
    })
}

/// The variables that differ between users. The XDG base directories are left alone:
/// unset, they default to directories below the new `HOME`.
fn changes(account: Account, runtime_dirs: &Path) -> [Change; 5] {
    // The user may have no session. The caller's own directory would be wrong then.
    let runtime = runtime_dirs.join(account.owner.uid.to_string());
    [
        ("HOME", Some(account.home.into())),
        ("USER", Some(account.name.clone())),
        ("LOGNAME", Some(account.name)),
        ("SHELL", Some(account.shell)),
        (
            "XDG_RUNTIME_DIR",
            runtime.is_dir().then(|| runtime.into_os_string()),
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ada() -> Account {
        Account {
            name: "ada".into(),
            owner: RuntimeOwner {
                uid: 1000,
                gid: 1001,
            },
            home: "/home/ada".into(),
            shell: "/usr/bin/fish".into(),
        }
    }

    #[test]
    fn a_passwd_entry_gives_the_account() -> Result<()> {
        let entry = b"ada:x:1000:1001:Ada \xff:/home/ada:/usr/bin/fish\n";
        assert_eq!(parse(entry)?, ada());
        let no_shell = parse(b"ada:x:1000:1001::/home/ada:\n")?;
        assert_eq!(no_shell.shell, DEFAULT_SHELL);
        Ok(())
    }

    #[test]
    fn malformed_entries_and_relative_homes_are_rejected() {
        for entry in [
            "",
            "ada:x:1000:1001::/home/ada",
            "ada:x:1000:1001::/home/ada:/bin/sh:extra",
            "ada:x:one:1001::/home/ada:/bin/sh",
            "ada:x:1000:bad::/home/ada:/bin/sh",
            "ada:x:-1:1001::/home/ada:/bin/sh",
            "ada:x:1000:1001::home/ada:/bin/sh",
            "ada:x:1000:1001:::/bin/sh",
        ] {
            assert!(parse(entry.as_bytes()).is_err(), "{entry:?}");
        }
    }

    #[test]
    fn the_account_replaces_only_the_variables_that_describe_it() -> Result<()> {
        let runtime = tempfile::tempdir()?;
        let dir = runtime.path().join("1000");
        std::fs::create_dir(&dir)?;
        assert_eq!(
            changes(ada(), runtime.path()),
            [
                ("HOME", Some("/home/ada".into())),
                ("USER", Some("ada".into())),
                ("LOGNAME", Some("ada".into())),
                ("SHELL", Some("/usr/bin/fish".into())),
                ("XDG_RUNTIME_DIR", Some(dir.into())),
            ]
        );
        Ok(())
    }

    #[test]
    fn a_user_without_a_runtime_directory_unsets_the_callers() -> Result<()> {
        let runtime = tempfile::tempdir()?;
        let changes = changes(ada(), runtime.path());
        assert!(changes.contains(&("XDG_RUNTIME_DIR", None)));
        Ok(())
    }
}
