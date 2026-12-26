//! Replace the sandbox name placeholder in explicit mount paths.
//!
//! A profile shared by several sandboxes can then give each one its own host folder.

use std::{
    ffi::OsString,
    os::unix::ffi::{OsStrExt, OsStringExt},
    path::PathBuf,
};

/// The only placeholder: the braces make its end explicit, and any other `${...}`
/// or a bare `$SANDBOX_NAME` stays literal, like values in `env`.
pub(super) const PLACEHOLDER: &str = "${SANDBOX_NAME}";

/// Replace every placeholder in `path` with `name`. Returns whether it replaced any.
///
/// Sandbox names never contain `/` and are never `.` or `..`, so a path that passed
/// validation still has no parent component and stays absolute.
pub(super) fn substitute(path: &mut PathBuf, name: &str) -> bool {
    let bytes = path.as_os_str().as_bytes();
    let pattern = PLACEHOLDER.as_bytes();
    if !bytes.windows(pattern.len()).any(|window| window == pattern) {
        return false;
    }
    let mut replaced = Vec::with_capacity(bytes.len());
    let mut rest = bytes;
    while !rest.is_empty() {
        if let Some(after) = rest.strip_prefix(pattern) {
            replaced.extend_from_slice(name.as_bytes());
            rest = after;
        } else {
            replaced.push(rest[0]);
            rest = &rest[1..];
        }
    }
    *path = OsString::from_vec(replaced).into();
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn substituted(path: &str) -> (PathBuf, bool) {
        let mut path = PathBuf::from(path);
        let replaced = substitute(&mut path, "dev-1");
        (path, replaced)
    }

    #[test]
    fn every_placeholder_is_replaced_even_inside_a_component() {
        assert_eq!(
            substituted("/cache/${SANDBOX_NAME}/x-${SANDBOX_NAME}.d"),
            ("/cache/dev-1/x-dev-1.d".into(), true)
        );
    }

    #[test]
    fn other_variables_and_the_bare_form_stay_literal() {
        for literal in ["/c/$SANDBOX_NAME", "/c/${OTHER}", "/c/${SANDBOX_NAME", "/c"] {
            assert_eq!(substituted(literal), (literal.into(), false), "{literal}");
        }
    }

    #[test]
    fn non_utf8_bytes_around_the_placeholder_are_kept() {
        let mut bytes = b"/c/\xff/".to_vec();
        bytes.extend_from_slice(PLACEHOLDER.as_bytes());
        let mut path = PathBuf::from(OsString::from_vec(bytes));
        assert!(substitute(&mut path, "dev-1"));
        assert_eq!(
            path,
            Path::new(std::ffi::OsStr::from_bytes(b"/c/\xff/dev-1"))
        );
    }
}
