//! Discover the runtime directory used by systemd-resolved.

use std::path::PathBuf;

pub(crate) fn discover() -> Option<PathBuf> {
    let path = PathBuf::from("/run/systemd/resolve");
    path.is_dir().then_some(path)
}
