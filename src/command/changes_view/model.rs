//! The scanned changes, with where each one appears in the sandbox.

use super::mapping::Mapping;
use crate::changes::Change;
use std::path::{Path, PathBuf};

/// Which path the tree shows for each change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PathMode {
    Host,
    Sandbox,
}

impl PathMode {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Host => "host paths",
            Self::Sandbox => "sandbox paths",
        }
    }

    pub(super) fn toggled(self) -> Self {
        match self {
            Self::Host => Self::Sandbox,
            Self::Sandbox => Self::Host,
        }
    }
}

/// One change and its sandbox path, absent when no saved overlay shows it.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Entry {
    pub change: Change,
    pub sandbox: Option<PathBuf>,
}

impl Entry {
    pub(super) fn host(&self) -> &Path {
        &self.change.path
    }

    /// The path the tree shows in a mode.
    pub(super) fn path(&self, mode: PathMode) -> Option<&Path> {
        match mode {
            PathMode::Host => Some(self.host()),
            PathMode::Sandbox => self.sandbox.as_deref(),
        }
    }
}

/// Attach the sandbox path of each change.
pub(super) fn entries(changes: Vec<Change>, mapping: &Mapping) -> Vec<Entry> {
    changes
        .into_iter()
        .map(|change| Entry {
            sandbox: mapping
                .overlay_of(&change.path)
                .and_then(|overlay| overlay.sandbox_path(&change.path)),
            change,
        })
        .collect()
}

/// A path filter typed after `/`: a substring of the displayed path, ignoring case
/// unless the query has an uppercase letter.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(super) struct Query(String);

impl Query {
    pub(super) fn as_str(&self) -> &str {
        &self.0
    }

    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(super) fn push(&mut self, c: char) {
        self.0.push(c);
    }

    pub(super) fn pop(&mut self) {
        self.0.pop();
    }

    pub(super) fn matches(&self, path: &Path) -> bool {
        let path = path.to_string_lossy();
        if self.0.chars().any(char::is_uppercase) {
            path.contains(&self.0)
        } else {
            path.to_lowercase().contains(&self.0.to_lowercase())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::changes::Op;

    #[test]
    fn queries_ignore_case_unless_they_have_an_uppercase_letter() {
        let mut query = Query::default();
        assert!(query.matches(Path::new("/any")));
        for c in "readme".chars() {
            query.push(c);
        }
        assert!(query.matches(Path::new("/src/README.md")));
        query = Query("README".into());
        assert!(query.matches(Path::new("/src/README.md")));
        assert!(!query.matches(Path::new("/src/readme.md")));
        query.pop();
        assert_eq!(query.as_str(), "READM");
    }

    #[test]
    fn paths_without_an_overlay_have_no_sandbox_path() {
        let change = |path: &str| Change {
            op: Op::Modify,
            path: path.into(),
            directory: false,
        };
        let entries = entries(vec![change("/a/b")], &Mapping::default());
        assert_eq!(entries[0].path(PathMode::Host), Some(Path::new("/a/b")));
        assert_eq!(entries[0].path(PathMode::Sandbox), None);
    }
}
