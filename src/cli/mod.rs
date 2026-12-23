//! CLI parsing and command selection.

mod types;

pub(crate) use types::{
    ChangeSelection, Cli, Command, Launch, LayoutCommand, MountType, ProfileCheck, ProfileCommand,
    Shell, UserDirs, absolute_path,
};
