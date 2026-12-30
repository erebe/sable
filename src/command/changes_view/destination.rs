//! Host directory selection and copy preview for the change browser's `M` action.

use crate::{
    cli::absolute_path,
    command::{
        merge::copy::{CopyFile, CopyPreview, CopyTo},
        tui::{self, folders::Folders},
    },
    utils::display::one_line,
};
use ratatui::{Frame, crossterm::event::KeyCode, style::Stylize, text::Line};
use std::path::{Path, PathBuf};

/// Only the directory is editable. File names are kept as Unix paths, never
/// reconstructed from the labels shown in the tree.
pub(super) struct Picker {
    files: Vec<CopyFile>,
    text: String,
    // Keep an unrepresentable default intact until the user actually edits it.
    original: Option<PathBuf>,
    folders: Folders,
    error: Option<&'static str>,
}

impl Picker {
    pub(super) fn new(directory: &Path, files: Vec<CopyFile>) -> Self {
        let text = one_line(directory);
        let original = (directory != Path::new(&text)).then(|| directory.to_owned());
        let mut folders = Folders::default();
        if original.is_none() {
            folders.update(Path::new("/"), &text);
        }
        Self {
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
                    self.error = Some(error);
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

    pub(super) fn draw(&self, frame: &mut Frame) {
        let mut lines = vec![
            Line::from(format!("Host directory for {} file(s)", self.files.len())),
            Line::from(vec![self.text.as_str().bold(), "▏".cyan()]),
        ];
        if let Some(error) = self.error {
            lines.push(Line::from(error).red());
        }
        lines.extend(self.folders.lines(7));
        tui::dialog(
            frame,
            " Merge to… ".cyan().bold(),
            lines,
            " ↑↓ select · Tab complete · ← parent · Home clear · Enter preview · Esc cancel ",
            [94, 13],
        );
    }
}

/// List the relative names that will be written, including every overwrite.
pub(super) fn preview(frame: &mut Frame, copy: &CopyPreview, first: usize, force: bool) {
    let files = &copy.request.files;
    let mut lines = vec![
        Line::from(vec![
            "Host  ".cyan().bold(),
            one_line(&copy.request.directory).into(),
        ]),
        Line::from(format!(
            "{} file(s) · {} overwrite(s) · deletions skipped",
            files.len(),
            copy.overwrites.len()
        )),
    ];
    for file in files.iter().skip(first).take(10) {
        let path = one_line(&file.relative);
        lines.push(if copy.overwrites.contains(&file.relative) {
            Line::from(format!("overwrite  {path}")).yellow()
        } else {
            Line::from(format!("      add  {path}"))
        });
    }
    let keys = if !force && !copy.overwrites.is_empty() {
        " ↑↓ scroll · F overwrite and copy · Esc cancel "
    } else {
        " ↑↓ scroll · y copy · Esc cancel "
    };
    tui::dialog(frame, " Merge to… ".yellow().bold(), lines, keys, [96, 16]);
}
