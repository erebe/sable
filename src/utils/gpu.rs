//! Discover the host GPU device directory.

use std::path::PathBuf;

pub fn discover() -> Option<PathBuf> {
    let path = PathBuf::from("/dev/dri");
    path.is_dir().then_some(path)
}
