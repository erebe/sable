//! Complete one directory component at a time without requiring the final path to exist.

use ratatui::{style::Stylize, text::Line};
use std::{
    fs,
    path::{Path, PathBuf},
};

/// Cache the current directory while the user narrows or widens the prefix.
#[derive(Default)]
pub(in crate::command) struct Folders {
    directory: PathBuf,
    names: Vec<String>,
    matches: Vec<usize>,
    selected: usize,
}

impl Folders {
    /// A trailing slash opens the next directory. Never resolve a parent traversal.
    pub(in crate::command) fn update(&mut self, root: &Path, text: &str) {
        let (parent, prefix) = text.rsplit_once('/').unwrap_or(("", ""));
        self.matches.clear();
        self.selected = 0;
        if parent.split('/').any(|part| part == "..") {
            return;
        }
        let directory = root.join(parent.trim_start_matches('/'));
        if directory != self.directory {
            self.names = directories(&directory);
            self.directory = directory;
        }
        for (index, name) in self.names.iter().enumerate() {
            if name.starts_with(prefix) && (!prefix.is_empty() || !name.starts_with('.')) {
                self.matches.push(index);
            }
        }
    }

    /// Move the highlight without modifying the typed path.
    pub(in crate::command) fn move_by(&mut self, delta: isize) {
        self.selected = self
            .selected
            .saturating_add_signed(delta)
            .min(self.matches.len().saturating_sub(1));
    }

    /// Replace the partial component and leave the field ready for the next one.
    pub(in crate::command) fn complete(&self, text: &mut String) {
        let Some(&index) = self.matches.get(self.selected) else {
            return;
        };
        if text.is_empty() {
            text.push('/');
        } else if let Some(slash) = text.rfind('/') {
            text.truncate(slash + 1);
        }
        text.push_str(&self.names[index]);
        text.push('/');
    }

    /// Show a scrolling window of matches below the active field.
    pub(in crate::command) fn lines(&self, height: usize) -> impl Iterator<Item = Line<'_>> {
        let first = (self.selected + 1).saturating_sub(height);
        self.matches
            .iter()
            .enumerate()
            .skip(first)
            .take(height)
            .map(|(row, &index)| {
                let name = &self.names[index];
                if row == self.selected {
                    Line::from(format!("  › {name}/")).cyan().bold()
                } else {
                    Line::from(format!("    {name}/"))
                }
            })
    }
}

// Suggestions are optional. Missing or unreadable directories must not block
// entry of new destinations, and only names the text field can represent are safe.
fn directories(parent: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(parent) else {
        return Vec::new();
    };
    let mut names: Vec<_> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            let kind = entry.file_type().ok()?;
            if name.chars().any(char::is_control)
                || !(kind.is_dir() || kind.is_symlink() && entry.path().is_dir())
            {
                return None;
            }
            Some(name)
        })
        .collect();
    names.sort_unstable();
    names
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn suggestions_are_sorted_literal_directories_and_hidden_names_require_a_dot()
    -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        let root = root.path();
        for name in ["work", "a b", ".config", "line\nbreak"] {
            fs::create_dir(root.join(name))?;
        }
        fs::write(root.join("note"), "file")?;
        symlink("work", root.join("link"))?;
        let mut folders = Folders::default();
        folders.update(root, "");
        let lines: Vec<_> = folders.lines(10).map(|line| line.to_string()).collect();
        assert_eq!(lines, ["  › a b/", "    link/", "    work/"]);
        folders.move_by(10);
        assert_eq!(folders.lines(1).next().unwrap().to_string(), "  › work/");
        folders.update(root, "/.");
        let mut path = String::from("/.");
        folders.complete(&mut path);
        assert_eq!(path, "/.config/");
        for path in ["/absent/", "/../", "/note/", "/no-match"] {
            folders.update(root, path);
            let mut input = path.to_owned();
            folders.complete(&mut input);
            assert_eq!(input, path);
            assert_eq!(folders.lines(5).count(), 0);
        }
        Ok(())
    }
}
