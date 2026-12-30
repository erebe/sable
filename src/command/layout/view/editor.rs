//! Modal editing of mount filters and explicit mounts. No lock is held while waiting for input.

mod folders;

use self::folders::Folders;
use super::{
    super::{
        add,
        mount_table::{Origin, Row},
        remove,
    },
    filter::{Picker, Types},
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
use std::path::{Path, PathBuf};

/// Filtering only changes the display. Successful mount edits require a fresh snapshot.
pub(super) enum Action {
    Stay,
    Cancel,
    Filtered(Types),
    Added(PathBuf),
    Deleted,
}

/// A form or confirmation shown over the tree.
pub(super) enum Editor {
    Filter(Picker),
    Add(Form),
    Delete { index: usize, description: String },
    Notice(String),
}

impl Editor {
    /// Start with a temporary filesystem, which needs no host source.
    pub(super) fn add(sandbox_root: &Path) -> Self {
        Self::Add(Form::new(sandbox_root))
    }

    /// Display the source as well as the destination to distinguish stacked entries.
    pub(super) fn delete(selected: Option<&Row>) -> Self {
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
    pub(super) fn paste(&mut self, text: &str) {
        if let Self::Add(form) = self
            && form.field != 0
        {
            if text.chars().any(char::is_control) {
                form.error = "Paste a single path without control characters".into();
                return;
            }
            let field = if form.field == 1 {
                &mut form.path
            } else {
                &mut form.dst
            };
            for c in text.chars() {
                insert(field, c);
            }
            form.refresh();
        }
    }

    /// Dispatch an accepted edit through the same locked commands as the CLI.
    pub(super) fn key(
        &mut self,
        key: KeyCode,
        store: &Store,
        name: &str,
        snapshot: &[Entry],
    ) -> Action {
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
    pub(super) fn draw(&self, frame: &mut Frame) {
        let area = frame
            .area()
            .centered(Constraint::Max(82), Constraint::Max(12));
        let (title, lines, hint) = match self {
            Self::Filter(picker) => return picker.draw(frame),
            Self::Add(form) => (
                " Add explicit mount ",
                form.lines(area.height.saturating_sub(2).into()),
                if form.field == 0 {
                    " ←/→ type · Enter next · Esc cancel "
                } else if area.width < 74 {
                    " ↑↓ pick · Tab fill · Enter · Esc "
                } else {
                    " ↑↓ pick · Tab complete · Shift-Tab back · Enter next/save · Esc cancel "
                },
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
pub(super) struct Form {
    kind: usize,
    field: usize,
    path: String,
    dst: String,
    sandbox_root: PathBuf,
    folders: Folders,
    error: String,
}

impl Form {
    fn new(sandbox_root: &Path) -> Self {
        Self {
            sandbox_root: sandbox_root.to_owned(),
            ..Self::default()
        }
    }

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

    fn refresh(&mut self) {
        self.error.clear();
        match self.field {
            1 if self.kind() != MountType::Tmpfs => self.folders.update(Path::new("/"), &self.path),
            1 => self.folders.update(&self.sandbox_root, &self.path),
            2 => self.folders.update(&self.sandbox_root, &self.dst),
            _ => (),
        }
    }

    /// Return true only on Enter in the last field.
    fn input(&mut self, key: KeyCode) -> bool {
        use KeyCode::*;
        let fields = self.fields();
        match key {
            Enter if self.field + 1 == fields => return true,
            Enter => self.field += 1,
            BackTab => self.field = (self.field + fields - 1) % fields,
            _ if self.field == 0 => self.choose_type(key),
            Up => {
                self.folders.move_by(-1);
                return false;
            }
            Down => {
                self.folders.move_by(1);
                return false;
            }
            _ => {
                let text = if self.field == 1 {
                    &mut self.path
                } else {
                    &mut self.dst
                };
                match key {
                    Tab | Right => self.folders.complete(text),
                    Char(c) if !c.is_control() => insert(text, c),
                    Backspace => {
                        text.pop();
                        if text == "/" {
                            text.clear();
                        }
                    }
                    _ => return false,
                }
            }
        }
        self.refresh();
        false
    }

    fn choose_type(&mut self, key: KeyCode) {
        use KeyCode::*;
        let count = MountType::value_variants().len();
        match key {
            Tab | Down => self.field = 1,
            Up => self.field = self.fields() - 1,
            Left => self.kind = (self.kind + count - 1) % count,
            Right | Char(' ') => self.kind = (self.kind + 1) % count,
            _ => (),
        }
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

    fn lines(&self, height: usize) -> Vec<Line<'_>> {
        let path = if self.path.is_empty() {
            "/"
        } else {
            &self.path
        };
        let dst = if self.dst.is_empty() { "/" } else { &self.dst };
        let mut lines = vec![format!("Type         ‹ {} ›  ←/→", self.kind())];
        if self.kind() == MountType::Tmpfs {
            lines.push(format!("Destination  {path}"));
        } else {
            lines.push(format!("Host source  {path}"));
            lines.push(format!("Destination  {dst}"));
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
                "  Leave destination untouched to use the source path."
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
        if self.field != 0 {
            lines.extend(self.folders.lines(height.saturating_sub(lines.len())));
        }
        lines
    }
}

// Keep an untouched field empty internally: the initial slash must not
// accidentally mount over / or override the optional destination default.
fn insert(text: &mut String, c: char) {
    if text.is_empty() && c != '/' {
        text.push('/');
    }
    text.push(c);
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
            "mounts: {empty}\nprofile: {empty}\nno_net: false\ndbus: {{enabled: false}}\nenv: {{}}\n"
        );
        fs::write(&config, &saved)?;
        let mut editor = Editor::add(root.path());
        editor.key(Enter, &store, "demo", &[]);
        editor.paste("/bad\npath");
        editor.paste("../relative");
        assert!(matches!(
            editor.key(Enter, &store, "demo", &[]),
            Action::Stay
        ));
        assert_eq!(fs::read_to_string(&config)?, saved);
        let mut editor = Editor::add(root.path());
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
    fn typing_filters_the_next_folder_and_tab_descends_without_submitting() -> Result<()> {
        let root = tempfile::tempdir()?;
        fs::create_dir_all(root.path().join("work/café"))?;
        fs::create_dir(root.path().join("web"))?;
        let mut form = Form::new(root.path());
        form.input(Enter);
        assert!(form.lines(8)[1].to_string().contains("/▏"));
        form.input(Char('w'));
        assert_eq!(form.path, "/w");
        assert_eq!(form.folders.lines(5).count(), 2);
        form.input(Char('e'));
        assert_eq!(form.folders.lines(5).count(), 1);
        form.input(Backspace);
        form.input(Down);
        assert_eq!(form.path, "/w");
        assert!(!form.input(Tab));
        assert_eq!(form.path, "/work/");
        form.input(Char('c'));
        form.input(Right);
        assert_eq!(form.path, "/work/café/");
        form.input(Char('x'));
        form.input(Tab);
        assert_eq!(form.path, "/work/café/x");
        assert!(form.input(Enter));
        Ok(())
    }

    #[test]
    fn host_and_destination_suggestions_use_different_roots() -> Result<()> {
        let root = tempfile::tempdir()?;
        let image = root.path().join("image");
        fs::create_dir_all(image.join("data"))?;
        fs::create_dir(root.path().join("host dir"))?;
        let mut form = Form::new(&image);
        for key in [Right, Enter] {
            form.input(key);
        }
        let mut editor = Editor::Add(form);
        editor.paste(&format!("{}/ho", root.path().display()));
        let Editor::Add(mut form) = editor else {
            unreachable!()
        };
        form.input(Tab);
        assert_eq!(Path::new(&form.path), root.path().join("host dir"));
        form.input(Enter);
        assert!(form.dst.is_empty());
        form.input(Tab);
        assert_eq!(form.dst, "/data/");
        Ok(())
    }

    #[test]
    fn only_the_last_field_submits_and_type_switching_wraps() {
        let mut form = Form::new(Path::new("/"));
        assert!(!form.input(Left));
        assert_eq!(form.kind(), MountType::File);
        assert!(!form.input(Enter));
        assert!(!form.input(Enter));
        assert!(form.input(Enter));
        assert!(!form.input(BackTab));
        assert!(!form.input(BackTab));
        assert!(!form.input(Right));
        assert_eq!(form.kind(), MountType::Tmpfs);
        assert!(!form.input(Enter));
        assert!(form.input(Enter));
    }
}
