//! Modal editing of mount filters and explicit mounts. No lock is held while waiting for input.

use super::filter::{Picker, Types};

use super::super::{
    add,
    mount_table::{Origin, Row},
    remove,
};
use crate::{
    cli::{MountType, absolute_path},
    store::Store,
    utils::mounts::Entry,
};
use anyhow::{Error, Result};
use clap::ValueEnum;
use ratatui::{
    Frame,
    crossterm::event::KeyCode,
    layout::Constraint,
    style::Stylize,
    text::Line,
    widgets::{Block, Clear, Paragraph, Wrap},
};
use std::path::PathBuf;

/// Filtering only changes the display. Successful mount edits require a fresh snapshot.
pub enum Action {
    Stay,
    Cancel,
    Filtered(Types),
    Added(PathBuf),
    Deleted,
}

/// A form or confirmation shown over the tree.
pub enum Editor {
    Filter(Picker),
    Add(Form),
    Delete { index: usize, description: String },
    Notice(String),
}

impl Editor {
    /// Start with a temporary filesystem, which needs no host source.
    pub fn add() -> Self {
        Self::Add(Form::default())
    }

    /// Display the source as well as the destination to distinguish stacked entries.
    pub fn delete(selected: Option<&Row>) -> Self {
        let Some(Row {
            origin: Origin::Explicit(index),
            kind,
            dst,
            src,
            ..
        }) = selected
        else {
            return Self::Notice(
                "Only explicit mounts can be deleted. Select one in Full or Extra.".into(),
            );
        };
        let mut description = format!("{}  {dst}", kind.label());
        if let Some(src) = src {
            description.push_str(&format!("\nSource: {src}"));
        }
        Self::Delete {
            index: *index,
            description,
        }
    }

    /// Accept a single literal path only in a text field.
    pub fn paste(&mut self, text: &str) {
        if let Self::Add(form) = self
            && form.field != 0
        {
            if text.chars().any(char::is_control) {
                form.error = "Paste a single path without control characters".into();
                return;
            }
            for c in text.chars() {
                form.input(KeyCode::Char(c));
            }
        }
    }

    /// Dispatch an accepted edit through the same locked commands as the CLI.
    pub fn key(&mut self, key: KeyCode, store: &Store, name: &str, snapshot: &[Entry]) -> Action {
        use KeyCode::*;
        if key == Esc {
            return Action::Cancel;
        }
        match self {
            Self::Filter(picker) => {
                if key == Enter {
                    return Action::Filtered(picker.types);
                }
                picker.input(key);
                Action::Stay
            }
            Self::Notice(_) => Action::Cancel,
            Self::Delete { index, .. } => match key {
                Char('y' | 'Y') => {
                    let target = remove::Target::Selected {
                        index: *index,
                        snapshot,
                    };
                    match remove::run(store, name, target) {
                        Ok(()) => Action::Deleted,
                        Err(error) => {
                            *self = Self::Notice(format!("{error:#}"));
                            Action::Stay
                        }
                    }
                }
                Char('n' | 'N') => Action::Cancel,
                _ => Action::Stay,
            },
            Self::Add(form) => {
                if !form.input(key) {
                    return Action::Stay;
                }
                match form.save(store, name) {
                    Ok(dst) => Action::Added(dst),
                    Err(error) => {
                        form.error = format!("{error:#}");
                        Action::Stay
                    }
                }
            }
        }
    }

    /// Render a compact dialog, keeping the controls visible on short screens.
    pub fn draw(&self, frame: &mut Frame) {
        let (title, lines, hint) = match self {
            Self::Filter(picker) => return picker.draw(frame),
            Self::Add(form) => (
                " Add explicit mount ",
                form.lines(),
                " Tab fields · Enter next/save · Esc cancel ",
            ),
            Self::Delete { description, .. } => (
                " Delete explicit mount? ",
                description.lines().map(Line::from).collect(),
                " y delete · n/Esc cancel ",
            ),
            Self::Notice(message) => (
                " Layout ",
                vec![Line::from(message.as_str()).yellow()],
                " Any key to return ",
            ),
        };
        let area = frame
            .area()
            .centered(Constraint::Max(82), Constraint::Max(12));
        let block = Block::bordered()
            .title(title.cyan().bold())
            .title_bottom(hint);
        frame.render_widget(Clear, area);
        frame.render_widget(
            Paragraph::new(lines)
                .block(block)
                .wrap(Wrap { trim: false }),
            area,
        );
    }
}

/// The first field selects the type, followed by one or two absolute paths.
#[derive(Default)]
pub struct Form {
    kind: usize,
    field: usize,
    path: String,
    dst: String,
    error: String,
}

impl Form {
    fn kind(&self) -> MountType {
        MountType::value_variants()[self.kind]
    }

    fn fields(&self) -> usize {
        if self.kind() == MountType::Tmpfs {
            2
        } else {
            3
        }
    }

    /// Return true only on Enter in the last field.
    fn input(&mut self, key: KeyCode) -> bool {
        use KeyCode::*;
        let count = MountType::value_variants().len();
        let fields = self.fields();
        let text = if self.field == 1 {
            &mut self.path
        } else {
            &mut self.dst
        };
        match key {
            Enter if self.field + 1 == fields => return true,
            Enter | Tab | Down => self.field = (self.field + 1) % fields,
            BackTab | Up => self.field = (self.field + fields - 1) % fields,
            Left if self.field == 0 => self.kind = (self.kind + count - 1) % count,
            Right | Char(' ') if self.field == 0 => self.kind = (self.kind + 1) % count,
            Char(c) if self.field != 0 && !c.is_control() => text.push(c),
            Backspace if self.field != 0 => {
                text.pop();
            }
            _ => return false,
        }
        self.error.clear();
        false
    }

    fn save(&self, store: &Store, name: &str) -> Result<PathBuf> {
        let path = absolute_path(self.path.clone().into()).map_err(Error::msg)?;
        let dst = if self.kind() != MountType::Tmpfs && !self.dst.is_empty() {
            Some(absolute_path(self.dst.clone().into()).map_err(Error::msg)?)
        } else {
            None
        };
        let target = dst.as_ref().unwrap_or(&path).clone();
        add::run(store, name, self.kind(), path, dst)?;
        Ok(target)
    }

    fn lines(&self) -> Vec<Line<'_>> {
        let mut lines = vec![format!("Type         ‹ {} ›  ←/→", self.kind())];
        if self.kind() == MountType::Tmpfs {
            lines.push(format!("Destination  {}", self.path));
        } else {
            lines.push(format!("Host source  {}", self.path));
            lines.push(format!("Destination  {}", self.dst));
        }
        let mut lines: Vec<_> = lines
            .into_iter()
            .enumerate()
            .map(|(index, line)| {
                if index == self.field {
                    Line::from(format!("› {line}▏")).cyan().bold()
                } else {
                    Line::from(format!("  {line}"))
                }
            })
            .collect();
        if self.fields() == 3 {
            lines.push(
                "  Leave destination empty to use the source path."
                    .dark_gray()
                    .into(),
            );
        }
        if self.kind() == MountType::Bind {
            lines.push("  Writable bind: changes affect the host.".yellow().into());
        }
        if !self.error.is_empty() {
            lines.push(Line::from(self.error.as_str()).light_red());
        }
        lines
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        command::{launch, layout::mount_table},
        utils::mounts::EntryKind,
    };
    use KeyCode::*;
    use std::{fs, path::Path};

    #[test]
    fn edits_validate_paths_and_require_confirmation_at_the_selected_row() -> Result<()> {
        let root = tempfile::tempdir()?;
        let store = Store::new(&root.path().join("store"))?;
        let _running = store.open("demo", crate::store::Mode::Create)?;
        let config = store.inspect_config("demo")?;
        let empty = "{entries: [], excluded_roots: []}";
        let saved = format!(
            "mounts: {empty}\nprofile: {empty}\nno_net: false\nno_dbus: false\nenv: {{}}\n"
        );
        fs::write(&config, &saved)?;
        let mut editor = Editor::add();
        editor.key(Enter, &store, "demo", &[]);
        editor.paste("/bad\npath");
        editor.paste("relative");
        assert!(matches!(
            editor.key(Enter, &store, "demo", &[]),
            Action::Stay
        ));
        assert_eq!(fs::read_to_string(&config)?, saved);
        let mut editor = Editor::add();
        editor.key(Enter, &store, "demo", &[]);
        editor.paste("/scratch dir");
        assert!(
            matches!(editor.key(Enter, &store, "demo", &[]), Action::Added(dst) if dst == Path::new("/scratch dir"))
        );
        let plan = launch::load_config_file(&store.inspect_config("demo")?)?;
        assert!(matches!(
            plan.extra.entries[0].kind,
            EntryKind::Tmpfs { .. }
        ));
        let rows = mount_table::from_plan(&plan)?;
        let delete =
            |key| Editor::delete(rows.first()).key(key, &store, "demo", &plan.extra.entries);
        let updated = fs::read_to_string(&config)?;
        assert!(matches!(delete(Esc), Action::Cancel));
        assert!(matches!(delete(Enter), Action::Stay));
        assert_eq!(fs::read_to_string(&config)?, updated);
        assert!(matches!(delete(Char('y')), Action::Deleted));
        assert!(
            launch::load_config_file(&store.inspect_config("demo")?)?
                .extra
                .entries
                .is_empty()
        );
        Ok(())
    }

    #[test]
    fn only_the_last_field_submits_and_type_switching_wraps() {
        let mut form = Form::default();
        assert!(!form.input(Left));
        assert_eq!(form.kind(), MountType::File);
        assert!(!form.input(Enter));
        assert!(!form.input(Enter));
        assert!(form.input(Enter));
        assert!(!form.input(Tab));
        assert!(!form.input(Right));
        assert_eq!(form.kind(), MountType::Tmpfs);
        assert!(!form.input(Enter));
        assert!(form.input(Enter));
    }
}
