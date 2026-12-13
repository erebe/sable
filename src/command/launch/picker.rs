//! Select host directories before the sandbox is created or locked.

use anyhow::{Context, Result, bail, ensure};
use nucleo_matcher::{
    Matcher,
    pattern::{CaseMatching, Normalization, Pattern},
};
use ratatui::{
    Frame, Terminal,
    backend::CrosstermBackend,
    crossterm::{
        event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers},
        execute,
        terminal::{EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode},
    },
    layout::{Constraint, Layout},
    style::Stylize,
    text::Line,
    widgets::{Block, List, ListState, Paragraph},
};
use std::{
    collections::HashSet,
    fs,
    io::{self, IsTerminal},
    path::{Path, PathBuf},
};

struct Folder {
    src: PathBuf,
    dst: PathBuf,
    label: String,
}

impl AsRef<str> for Folder {
    fn as_ref(&self) -> &str {
        &self.label
    }
}

fn folders(roots: &[PathBuf], dst: Option<&Path>) -> Result<Vec<Folder>> {
    let mut folders = Vec::new();
    let mut seen = HashSet::new();
    for root in roots {
        if !seen.insert(root) {
            continue;
        }
        let start = folders.len();
        for entry in fs::read_dir(root).with_context(|| format!("listing {}", root.display()))? {
            let entry = entry?;
            // Don't offer symlinks to directories outside the selected root.
            if entry.file_type()?.is_dir() {
                let name = entry.file_name();
                folders.push(Folder {
                    src: entry.path(),
                    dst: dst.unwrap_or(root).join(&name),
                    label: name.to_string_lossy().into_owned(),
                });
            }
        }
        folders[start..].sort_by(|a, b| a.src.cmp(&b.src));
    }
    Ok(folders)
}

pub(super) fn select(
    roots: &[PathBuf],
    dst: Option<&Path>,
    mode: &str,
) -> Result<Vec<(PathBuf, PathBuf)>> {
    let folders = folders(roots, dst)?;
    if folders.is_empty() {
        return Ok(Vec::new());
    }
    ensure!(
        io::stdin().is_terminal() && io::stderr().is_terminal(),
        "user directory selection needs an interactive terminal on stdin and stderr"
    );
    // Keep stdout clean for commands whose output is piped or redirected.
    enable_raw_mode()?;
    let _guard = Screen;
    execute!(io::stderr(), EnterAlternateScreen)?;
    let mut terminal = Terminal::new(CrosstermBackend::new(io::stderr()))?;
    let mut picker = Picker::new(&folders);
    loop {
        terminal.draw(|frame| picker.draw(frame, mode))?;
        if let Event::Key(key) = event::read()?
            && key.kind != KeyEventKind::Release
            && let Some(selection) = picker.handle(key)?
        {
            return Ok(selection);
        }
    }
}

struct Screen;

impl Drop for Screen {
    fn drop(&mut self) {
        let _ = execute!(io::stderr(), LeaveAlternateScreen);
        let _ = disable_raw_mode();
    }
}

struct Picker<'a> {
    folders: &'a [Folder],
    visible: Vec<&'a Folder>,
    marked: HashSet<&'a Path>,
    cursor: ListState,
    query: String,
    matcher: Matcher,
}

impl<'a> Picker<'a> {
    fn new(folders: &'a [Folder]) -> Self {
        Self {
            folders,
            visible: folders.iter().collect(),
            marked: HashSet::new(),
            cursor: ListState::default().with_selected(Some(0)),
            query: String::new(),
            matcher: Matcher::default(),
        }
    }

    fn current(&self) -> Option<&'a Folder> {
        self.visible.get(self.cursor.selected()?).copied()
    }

    fn filter(&mut self) {
        let pattern = Pattern::parse(&self.query, CaseMatching::Smart, Normalization::Smart);
        self.visible = pattern
            .match_list(self.folders, &mut self.matcher)
            .into_iter()
            .map(|(folder, _)| folder)
            .collect();
        self.cursor.select((!self.visible.is_empty()).then_some(0));
    }

    fn handle(&mut self, key: KeyEvent) -> Result<Option<Vec<(PathBuf, PathBuf)>>> {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Esc => bail!("directory selection cancelled"),
            KeyCode::Char('c') if ctrl => bail!("directory selection cancelled"),
            KeyCode::Char('d') if ctrl => return Ok(Some(Vec::new())),
            KeyCode::Char('u') if ctrl => {
                self.query.clear();
                self.filter();
            }
            KeyCode::Up => self.cursor.select_previous(),
            KeyCode::Down => self.cursor.select_next(),
            KeyCode::Tab | KeyCode::Char(' ') => {
                if let Some(folder) = self.current() {
                    if !self.marked.insert(&folder.src) {
                        self.marked.remove(folder.src.as_path());
                    }
                    if key.code == KeyCode::Tab {
                        self.cursor.select_next();
                    }
                }
            }
            KeyCode::Backspace => {
                self.query.pop();
                self.filter();
            }
            KeyCode::Char(ch) if !ctrl => {
                self.query.push(ch);
                self.filter();
            }
            KeyCode::Enter => {
                if self.marked.is_empty() {
                    let Some(folder) = self.current() else {
                        return Ok(None);
                    };
                    self.marked.insert(&folder.src);
                }
                let mut destinations = HashSet::new();
                let mut selected = Vec::new();
                for folder in self
                    .folders
                    .iter()
                    .filter(|f| self.marked.contains(f.src.as_path()))
                {
                    ensure!(
                        destinations.insert(&folder.dst),
                        "multiple selected directories map to {}",
                        folder.dst.display()
                    );
                    ensure!(
                        folder.src.symlink_metadata()?.is_dir(),
                        "selected directory changed: {}",
                        folder.src.display()
                    );
                    selected.push((folder.src.clone(), folder.dst.clone()));
                }
                return Ok(Some(selected));
            }
            _ => {}
        }
        Ok(None)
    }

    fn draw(&mut self, frame: &mut Frame, mode: &str) {
        let [search, items, destination, help] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Min(3),
            Constraint::Length(1),
            Constraint::Length(1),
        ])
        .areas(frame.area());
        frame.render_widget(
            Line::from(vec![" Filter  ".cyan().bold(), self.query.as_str().into()]),
            search,
        );
        let title = format!(
            " {mode}  ·  {} selected  ·  {} matches ",
            self.marked.len(),
            self.visible.len()
        );
        let rows = self.visible.iter().map(|folder| {
            let mark = if self.marked.contains(folder.src.as_path()) {
                "[x] ".green()
            } else {
                "[ ] ".dark_gray()
            };
            Line::from(vec![mark, folder.label.as_str().into()])
        });
        let list = List::new(rows)
            .block(Block::bordered().title(title))
            .highlight_symbol("> ")
            .highlight_style(ratatui::style::Style::new().black().on_cyan().bold());
        frame.render_stateful_widget(list, items, &mut self.cursor);
        if let Some(folder) = self.current() {
            let preview = if self
                .folders
                .iter()
                .any(|other| other.label == folder.label && other.src != folder.src)
            {
                format!(" {} → {}", folder.src.display(), folder.dst.display())
            } else {
                format!(" Mount at {}", folder.dst.display())
            };
            frame.render_widget(Paragraph::new(preview), destination);
        }
        frame.render_widget(
            " ↑↓ Move  Space/Tab Mark  Enter Confirm  Ctrl-D Skip  Esc Cancel".bold(),
            help,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn labels_and_search_exclude_the_source_root() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().join("progs");
        fs::create_dir_all(root.join("sable"))?;
        let choices = folders(&[root], Some(Path::new("/work")))?;
        assert_eq!(choices[0].label, "sable");
        let mut picker = Picker::new(&choices);
        picker.query = "progs".into();
        picker.filter();
        assert!(picker.visible.is_empty());
        Ok(())
    }

    #[test]
    fn selections_survive_filtering_and_use_each_basename() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let one = temp.path().join("one");
        let two = temp.path().join("two");
        let first = one.join("first project");
        let second = two.join("second");
        fs::create_dir_all(first.join("nested"))?;
        fs::create_dir_all(&second)?;
        fs::write(one.join("file"), "")?;
        symlink(&second, one.join("link"))?;
        let choices = folders(&[one.clone(), one, two], Some(Path::new("/work")))?;
        assert_eq!(choices.len(), 2);
        let mut picker = Picker::new(&choices);
        picker.handle(KeyCode::Char(' ').into())?;
        for ch in "scnd".chars() {
            picker.handle(KeyCode::Char(ch).into())?;
        }
        assert_eq!(picker.current().unwrap().src, second);
        picker.handle(KeyCode::Tab.into())?;
        assert_eq!(
            picker.handle(KeyCode::Enter.into())?.unwrap(),
            [
                (first, "/work/first project".into()),
                (second, "/work/second".into())
            ]
        );
        Ok(())
    }

    #[test]
    fn enter_accepts_current_path_and_escape_cancels() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("project");
        fs::create_dir(&path)?;
        let choices = folders(&[temp.path().to_owned()], None)?;
        let mut picker = Picker::new(&choices);
        assert!(picker.handle(KeyCode::Esc.into()).is_err());
        assert_eq!(
            picker.handle(KeyCode::Enter.into())?.unwrap(),
            [(path.clone(), path)]
        );
        Ok(())
    }

    #[test]
    fn rejects_colliding_selections_from_different_roots() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let roots = ["a", "b"].map(|name| temp.path().join(name));
        for root in &roots {
            fs::create_dir_all(root.join("same"))?;
        }
        let choices = folders(&roots, Some(Path::new("/work")))?;
        let mut picker = Picker::new(&choices);
        picker.handle(KeyCode::Tab.into())?;
        picker.handle(KeyCode::Char(' ').into())?;
        let err = picker.handle(KeyCode::Enter.into()).unwrap_err();
        assert!(err.to_string().contains("/work/same"));
        Ok(())
    }
}
