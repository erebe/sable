//! Edit the Host field of the merge dialog without changing the source selection.

use crate::{
    cli::absolute_path,
    command::{
        merge::copy::{CopyFile, CopyTo},
        tui::folders::Folders,
    },
    utils::display::one_line,
};
use ratatui::{crossterm::event::KeyCode, style::Stylize, text::Line};
use std::path::{Path, PathBuf};

/// Only the directory is editable. File names are kept as Unix paths, never
/// reconstructed from the labels shown in the tree.
pub(super) struct Picker {
    pub sandbox: Option<PathBuf>,
    pub files: Vec<CopyFile>,
    pub text: String,
    // Keep an unrepresentable default intact until the user actually edits it.
    original: Option<PathBuf>,
    folders: Folders,
    pub error: Option<String>,
}

impl Picker {
    pub(super) fn new(directory: &Path, files: Vec<CopyFile>, sandbox: Option<PathBuf>) -> Self {
        let text = one_line(directory);
        let original = (directory != Path::new(&text)).then(|| directory.to_owned());
        let mut folders = Folders::default();
        if original.is_none() {
            folders.update(Path::new("/"), &text);
        }
        Self {
            sandbox,
            files,
            text,
            original,
            folders,
            error: None,
        }
    }

    pub(super) fn paste(&mut self, text: &str) {
        if text.chars().any(char::is_control) {
            return;
        }
        if text.starts_with('/') {
            self.text.clear();
        }
        self.text.push_str(text);
        self.update();
    }

    fn update(&mut self) {
        self.error = None;
        self.original = None;
        self.folders.update(Path::new("/"), &self.text);
    }

    /// Enter accepts the typed directory, even if it does not exist yet.
    pub(super) fn key(&mut self, key: KeyCode) -> Option<CopyTo> {
        use KeyCode::*;
        match key {
            Enter => match absolute_path(
                self.original
                    .take()
                    .unwrap_or_else(|| PathBuf::from(&self.text)),
            ) {
                Ok(directory) => {
                    return Some(CopyTo {
                        directory,
                        files: std::mem::take(&mut self.files),
                    });
                }
                Err(error) => {
                    self.error = Some(error.into());
                    return None;
                }
            },
            Up | Down => {
                self.folders.move_by(if key == Up { -1 } else { 1 });
                return None;
            }
            Tab | Right => self.folders.complete(&mut self.text),
            Left => {
                if let Some(parent) = Path::new(&self.text).parent() {
                    self.text.truncate(parent.as_os_str().len());
                    if !self.text.ends_with('/') {
                        self.text.push('/');
                    }
                }
            }
            Home => self.text.clear(),
            Backspace => {
                self.text.pop();
            }
            Char(c) if !c.is_control() => self.text.push(c),
            _ => return None,
        }
        self.update();
        None
    }

    /// Keep a validation error visible until the next edit.
    pub(super) fn suggestions(&self, height: usize) -> impl Iterator<Item = Line<'_>> {
        self.error
            .as_deref()
            .map(|message| Line::from(message).red())
            .into_iter()
            .chain(self.folders.lines(height))
    }
}
