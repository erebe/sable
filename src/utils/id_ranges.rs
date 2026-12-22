//! Discover the subordinate ID ranges the administrator granted to a user.
//!
//! A user namespace with more than one ID needs its maps written by the setuid
//! `newuidmap` and `newgidmap`, which only accept ranges listed for the user in
//! `/etc/subuid` and `/etc/subgid` (or another libsubid source). `getsubids`
//! reads the same sources, so the ranges found here are the ones the helpers allow.

use anyhow::{Context, Result, bail, ensure};
use rustix::process::{getgid, getuid};
use std::{ffi::OsString, process::Command};

/// The current user's IDs and subordinate ranges, mapped into a namespace as
/// root (0) followed by the ranges in order.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct IdRanges {
    uid: u32,
    gid: u32,
    uids: Vec<Range>,
    gids: Vec<Range>,
}

#[derive(Debug, PartialEq, Eq)]
struct Range {
    start: u32,
    count: u32,
}

/// Read `user`'s subordinate UID and GID ranges with `getsubids`. Fails when the
/// tool is missing or either list is empty.
pub(crate) fn discover(user: &str) -> Result<IdRanges> {
    Ok(IdRanges {
        uid: getuid().as_raw(),
        gid: getgid().as_raw(),
        uids: parse(&getsubids(user, false)?).context("reading subordinate UIDs")?,
        gids: parse(&getsubids(user, true)?).context("reading subordinate GIDs")?,
    })
}

impl IdRanges {
    pub(crate) fn uid(&self) -> u32 {
        self.uid
    }

    pub(crate) fn gid(&self) -> u32 {
        self.gid
    }

    /// Arguments for `newuidmap PID` after the PID.
    pub(super) fn uid_map(&self) -> Vec<OsString> {
        map_args(self.uid, &self.uids)
    }

    /// Arguments for `newgidmap PID` after the PID.
    pub(super) fn gid_map(&self) -> Vec<OsString> {
        map_args(self.gid, &self.gids)
    }
}

fn getsubids(user: &str, groups: bool) -> Result<String> {
    let mut command = Command::new("getsubids");
    if groups {
        command.arg("-g");
    }
    let output = command
        .arg(user)
        .output()
        .context("running getsubids, from shadow, to read subordinate IDs")?;
    ensure!(
        output.status.success(),
        "getsubids{} {user} failed ({}): {}",
        if groups { " -g" } else { "" },
        output.status,
        String::from_utf8_lossy(&output.stderr).trim()
    );
    String::from_utf8(output.stdout).context("reading getsubids output")
}

/// Parse `getsubids` lines of the form `INDEX: OWNER START COUNT`.
fn parse(output: &str) -> Result<Vec<Range>> {
    let ranges = output
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            let fields: Vec<&str> = line.split_whitespace().collect();
            let [_index, _owner, start, count] = fields.as_slice() else {
                bail!("unexpected getsubids line: {line}");
            };
            let range = Range {
                start: start.parse().with_context(|| format!("parsing {line}"))?,
                count: count.parse().with_context(|| format!("parsing {line}"))?,
            };
            ensure!(range.count > 0, "empty range in getsubids line: {line}");
            Ok(range)
        })
        .collect::<Result<Vec<_>>>()?;
    ensure!(
        !ranges.is_empty(),
        "no ranges are granted: add one to /etc/subuid and /etc/subgid"
    );
    Ok(ranges)
}

/// Map the user's own ID to 0, then each range right after the previous one.
fn map_args(own: u32, ranges: &[Range]) -> Vec<OsString> {
    let mut args = vec!["0".into(), own.to_string().into(), "1".into()];
    let mut inside: u32 = 1;
    for Range { start, count } in ranges {
        args.extend([inside, *start, *count].map(|id| id.to_string().into()));
        inside = inside.saturating_add(*count);
    }
    args
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges_follow_root_in_the_order_getsubids_lists_them() -> Result<()> {
        let ranges = IdRanges {
            uid: 1000,
            gid: 1001,
            uids: parse("0: ada 100000 65536\n1: ada 300000 10\n")?,
            gids: parse("0: ada 200000 65536\n")?,
        };
        assert_eq!(
            ranges.uid_map(),
            [
                "0", "1000", "1", "1", "100000", "65536", "65537", "300000", "10"
            ]
        );
        assert_eq!(ranges.gid_map(), ["0", "1001", "1", "1", "200000", "65536"]);
        Ok(())
    }

    #[test]
    fn empty_or_malformed_output_is_rejected() {
        for output in [
            "",
            "\n",
            "0: ada 100000\n",
            "0: ada x 65536\n",
            "0: ada 1 0\n",
        ] {
            assert!(parse(output).is_err(), "{output:?}");
        }
    }
}
