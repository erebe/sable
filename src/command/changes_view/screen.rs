//! Browser state and key handling, independent of the terminal.
//!
//! The tree borrows the entries, so it is rebuilt from them for each key and draw.
//! Only its folds and cursor are kept, one set per path mode and one for the
//! active path filter.

use super::{
    destination::Picker,
    mapping::Mapping,
    model::{Entry, PathMode, Query},
};
use crate::{
    changes::{Change, Op},
    command::{
        merge::{
            Pending,
            copy::{CopyFile, CopyPreview, CopyTo},
        },
        tui::{
            Status,
            tree::{PathTree, Position},
        },
    },
    store::Lock,
};
use ratatui::crossterm::event::KeyCode;
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
};

/// A question or list shown over the tree.
pub(super) enum Dialog {
    Destination(Picker),
    Copy {
        sandbox: Option<PathBuf>,
        preview: CopyPreview,
        first: usize,
    },
    /// Merge these changes after `y`.
    Confirm(Pending),
    /// These changes overwrite host paths changed since the baseline; `F` merges anyway.
    Conflicts(Pending),
    /// The overlay mounts and their change counts, with the selected line.
    Overlays(usize),
}

/// What the terminal loop does after a key.
#[derive(Debug)]
pub(super) enum Step {
    Stay,
    Quit,
    /// Scan the sandbox again.
    Rescan,
    /// Show the content of these changes.
    View(Vec<Change>),
    /// Scan and check the changes under this host path, then ask.
    Merge(PathBuf),
    PreviewCopy(CopyTo, Option<PathBuf>),
    Copy(CopyPreview),
    /// Apply confirmed changes, overriding conflicts when forced.
    Commit {
        pending: Pending,
        force: bool,
    },
}

pub(super) struct Screen {
    pub name: String,
    /// The path given with `--filter`. Every scan and merge stays below it.
    pub scope: PathBuf,
    entries: Vec<Entry>,
    mapping: Result<Mapping, String>,
    pub paths: PathMode,
    pub query: Query,
    /// Whether keys edit the path filter.
    pub prompt: bool,
    browse: [Position; 2],
    filtered: Position,
    /// Host paths merged during this session. The overlay keeps its copy, so a
    /// rescan still lists them.
    pub merged: HashSet<PathBuf>,
    pub dialog: Option<Dialog>,
    pub status: Option<Status>,
    /// Merge over host paths changed since the baseline, like `-F`.
    pub force: bool,
    /// How a merge treats a busy lock.
    pub lock: Lock,
}

impl Screen {
    pub(super) fn new(
        name: &str,
        scope: &Path,
        entries: Vec<Entry>,
        mapping: Result<Mapping, String>,
    ) -> Self {
        Self {
            name: name.to_owned(),
            scope: scope.to_owned(),
            entries,
            mapping,
            paths: PathMode::Host,
            query: Query::default(),
            prompt: false,
            browse: Default::default(),
            filtered: Position::default(),
            merged: HashSet::new(),
            dialog: None,
            status: None,
            // Reviewing in the browser replaces the checks these skip, so they
            // start on; the confirmation shows both before every merge.
            force: true,
            lock: Lock::IgnoreBusy,
        }
    }

    /// Replace the entries after a rescan, keeping folds and merge marks.
    pub(super) fn reload(&mut self, entries: Vec<Entry>, mapping: Result<Mapping, String>) {
        self.entries = entries;
        self.mapping = mapping;
    }

    /// The saved overlays, or why they could not be read.
    pub(super) fn mapping(&self) -> Result<&Mapping, &str> {
        self.mapping.as_ref().map_err(String::as_str)
    }

    /// The entries the tree shows: those with a path in this mode that match the filter.
    pub(super) fn shown(&self) -> impl Iterator<Item = (&Path, &Entry)> {
        self.entries
            .iter()
            .filter_map(|entry| Some((entry.path(self.paths)?, entry)))
            .filter(|(path, _)| self.query.matches(path))
    }

    /// Changes with no sandbox path, which the sandbox mode cannot show.
    pub(super) fn unmounted(&self) -> usize {
        self.entries
            .iter()
            .filter(|entry| entry.sandbox.is_none())
            .count()
    }

    /// How many changes there are under a host path, for the overlay list.
    pub(super) fn count_under(&self, host: &Path) -> usize {
        self.entries
            .iter()
            .filter(|entry| entry.host().starts_with(host))
            .count()
    }

    pub(super) fn total(&self) -> usize {
        self.entries.len()
    }

    /// Build the tree with the saved folds and cursor of the current view.
    pub(super) fn tree(&self) -> PathTree<'_, Entry> {
        let mut rows: Vec<_> = self.shown().collect();
        // Sandbox paths do not follow the scan order.
        rows.sort_by_key(|(path, _)| *path);
        let mut tree = PathTree::new(rows);
        if self.query.is_empty() {
            tree.restore(&self.browse[self.paths as usize], None);
        } else {
            tree.unfold_all();
            tree.restore(&self.filtered, None);
        }
        tree
    }

    /// Run `act` on the tree, then keep its folds and cursor.
    fn with_tree<R>(&mut self, act: impl FnOnce(&mut PathTree<'_, Entry>) -> R) -> R {
        let (position, result) = {
            let mut tree = self.tree();
            let result = act(&mut tree);
            (tree.position(), result)
        };
        if self.query.is_empty() {
            self.browse[self.paths as usize] = position;
        } else {
            self.filtered = position;
        }
        result
    }

    pub(super) fn key(&mut self, key: KeyCode, page: usize) -> Step {
        use KeyCode::*;
        if self.prompt {
            self.prompt_key(key);
            return Step::Stay;
        }
        if let Some(dialog) = self.dialog.take() {
            return self.dialog_key(dialog, key);
        }
        self.status = None;
        match key {
            Char('q') => return Step::Quit,
            Esc if self.query.is_empty() => return Step::Quit,
            Esc => self.query = Query::default(),
            Char('/') => self.prompt = true,
            Char('p') => self.toggle_paths(),
            Char('o') => match &self.mapping {
                Ok(_) => self.dialog = Some(Dialog::Overlays(0)),
                Err(error) => self.status = Some(Status::Error(error.clone())),
            },
            Char('r') => return Step::Rescan,
            Char('d') => return self.view(),
            Enter
                if self
                    .with_tree(|tree| tree.current_index().is_some_and(|i| !tree.is_branch(i))) =>
            {
                return self.view();
            }
            Char('m') => return self.merge_here(),
            Char('M') => self.merge_to(),
            Char('F') => self.toggle_force(),
            Char('L') => self.toggle_lock(),
            code => self.with_tree(|tree| tree.navigate(code, page)),
        }
        Step::Stay
    }

    /// Pasted text must never trigger a shortcut or confirm a write.
    pub(super) fn paste(&mut self, text: &str) {
        if let Some(Dialog::Destination(picker)) = &mut self.dialog {
            picker.paste(text);
        } else if self.prompt && !text.chars().any(char::is_control) {
            text.chars().for_each(|c| self.query.push(c));
            self.select_first_match();
        }
    }

    fn prompt_key(&mut self, key: KeyCode) {
        match key {
            KeyCode::Enter => self.prompt = false,
            KeyCode::Esc => {
                self.prompt = false;
                self.query = Query::default();
            }
            KeyCode::Backspace => {
                self.query.pop();
                self.select_first_match();
            }
            KeyCode::Char(c) => {
                self.query.push(c);
                self.select_first_match();
            }
            _ => (),
        }
    }

    // A new filter starts fully open, on its first match.
    fn select_first_match(&mut self) {
        self.filtered = Position::default();
        if !self.query.is_empty() {
            self.with_tree(|tree| tree.select_item(|_| true));
        }
    }

    fn dialog_key(&mut self, dialog: Dialog, key: KeyCode) -> Step {
        use KeyCode::*;
        match (dialog, key) {
            (Dialog::Destination(mut picker), key) if key != Esc => {
                if let Some(request) = picker.key(key) {
                    return Step::PreviewCopy(request, picker.sandbox);
                }
                self.dialog = Some(Dialog::Destination(picker));
                Step::Stay
            }
            (
                Dialog::Copy {
                    sandbox,
                    preview,
                    mut first,
                },
                key,
            ) => {
                let overwrite = !self.force && !preview.overwrites.is_empty();
                match key {
                    Char('y' | 'Y') if !overwrite => return Step::Copy(preview),
                    Char('F') if overwrite => return Step::Copy(preview),
                    Char('e') => {
                        self.dialog = Some(Dialog::Destination(Picker::new(
                            &preview.request.directory,
                            preview.request.files,
                            sandbox,
                        )));
                        return Step::Stay;
                    }
                    Up | Char('k') => first = first.saturating_sub(1),
                    Down | Char('j') => {
                        first = (first + 1).min(preview.request.files.len().saturating_sub(1))
                    }
                    _ => return Step::Stay,
                }
                self.dialog = Some(Dialog::Copy {
                    sandbox,
                    preview,
                    first,
                });
                Step::Stay
            }
            (Dialog::Confirm(pending), Char('y' | 'Y')) => Step::Commit {
                pending,
                force: false,
            },
            (Dialog::Conflicts(pending), Char('F')) => Step::Commit {
                pending,
                force: true,
            },
            (Dialog::Overlays(selected), key) => {
                let last = self
                    .mapping()
                    .map_or(0, |mapping| mapping.overlays().len().saturating_sub(1));
                match key {
                    Up | Char('k') => {
                        self.dialog = Some(Dialog::Overlays(selected.saturating_sub(1)))
                    }
                    Down | Char('j') => {
                        self.dialog = Some(Dialog::Overlays((selected + 1).min(last)))
                    }
                    Enter => self.jump_to_overlay(selected),
                    Esc | Char('q' | 'o') => (),
                    _ => self.dialog = Some(Dialog::Overlays(selected)),
                }
                Step::Stay
            }
            // Only the explicit key merges: any other one cancels.
            _ => Step::Stay,
        }
    }

    /// Show the overlay's source or destination, whichever the tree shows.
    fn jump_to_overlay(&mut self, index: usize) {
        let Some(overlay) = self
            .mapping()
            .ok()
            .and_then(|mapping| mapping.overlays().get(index))
        else {
            return;
        };
        let path = match self.paths {
            PathMode::Host => overlay.src.clone(),
            PathMode::Sandbox => overlay.dst.clone(),
        };
        self.query = Query::default();
        let found = self.with_tree(|tree| {
            let found = tree.select_path(&path);
            tree.open_current();
            found
        });
        if !found {
            self.status = Some(Status::Info(format!("No changes under {}", path.display())));
        }
    }

    /// Switch the tree between host and sandbox paths, staying on the same change.
    fn toggle_paths(&mut self) {
        if let Err(error) = &self.mapping {
            self.status = Some(Status::Error(format!("sandbox paths unavailable: {error}")));
            return;
        }
        let target = self.with_tree(|tree| {
            let node = tree.current()?;
            Some(match node.item {
                Some(entry) => Target::Change(entry.host().to_owned()),
                None => Target::Path(node.path.to_owned()),
            })
        });
        let from = self.paths;
        self.paths = from.toggled();
        let Some(target) = target else {
            return;
        };
        let path = match target {
            Target::Change(host) => {
                self.with_tree(|tree| tree.select_item(|entry| entry.host() == host));
                return;
            }
            Target::Path(path) => self.translate(&path, from),
        };
        if let Some(path) = path {
            self.with_tree(|tree| tree.select_path(&path));
        }
    }

    fn toggle_force(&mut self) {
        self.force = !self.force;
        self.status = Some(Status::Info(
            if self.force {
                "Force on · merges overwrite host paths changed since the baseline"
            } else {
                "Force off · merges stop at host paths changed since the baseline"
            }
            .into(),
        ));
    }

    fn toggle_lock(&mut self) {
        let message = match self.lock {
            Lock::IgnoreBusy => {
                self.lock = Lock::Required;
                "Lock required · merges fail while the sandbox runs"
            }
            Lock::Required => {
                self.lock = Lock::IgnoreBusy;
                "Lock ignored · merges copy from a running sandbox"
            }
        };
        self.status = Some(Status::Info(message.into()));
    }

    /// Where a host path appears in the sandbox, if one overlay shows it.
    pub(super) fn sandbox_of(&self, host: &Path) -> Option<PathBuf> {
        self.translate(host, PathMode::Host)
    }

    /// The same directory in the other path mode, if an overlay shows it.
    fn translate(&self, path: &Path, from: PathMode) -> Option<PathBuf> {
        let mapping = self.mapping().ok()?;
        match from {
            PathMode::Host => mapping.overlay_of(path)?.sandbox_path(path),
            PathMode::Sandbox => mapping.host_of(path),
        }
    }

    /// Both paths of a tree row, and the source of the overlay that shows it.
    pub(super) fn locate(&self, path: &Path, item: Option<&Entry>) -> Locations {
        let (host, sandbox) = match (item, self.paths) {
            (Some(entry), _) => (Some(entry.host().to_owned()), entry.sandbox.clone()),
            (None, PathMode::Host) => (Some(path.to_owned()), self.translate(path, self.paths)),
            (None, PathMode::Sandbox) => (self.translate(path, self.paths), Some(path.to_owned())),
        };
        let overlay = host.as_deref().and_then(|host| {
            let overlay = self.mapping().ok()?.overlay_of(host)?;
            Some(overlay.src.clone())
        });
        Locations {
            host,
            sandbox,
            overlay,
        }
    }

    /// The changes under the cursor, in tree order.
    fn view(&mut self) -> Step {
        let changes: Vec<_> = self.with_tree(|tree| {
            tree.current_index()
                .map(|index| {
                    tree.subtree_items(index)
                        .map(|entry| entry.change.clone())
                        .collect()
                })
                .unwrap_or_default()
        });
        if changes.is_empty() {
            return Step::Stay;
        }
        Step::View(changes)
    }

    /// Capture the displayed subtree, including folded descendants. Only files and
    /// links have content to copy; a whiteout must not delete an unrelated target.
    fn merge_to(&mut self) {
        let tree = self.tree();
        let (Some(node), Some(index)) = (tree.current(), tree.current_index()) else {
            return;
        };
        // A parent above -f selects the filter itself, just as for lowercase m.
        let (path, item) = if self.paths == PathMode::Host && self.scope.starts_with(node.path) {
            (
                self.scope.as_path(),
                self.entries.iter().find(|e| e.host() == self.scope),
            )
        } else {
            (node.path, node.item)
        };
        let file = item.is_some_and(|entry| !entry.change.directory);
        let directory = |path: &Path| {
            if file {
                path.parent().unwrap_or(path).to_owned()
            } else {
                path.to_owned()
            }
        };
        let base = directory(path);
        let sandbox = self.locate(path, item).sandbox;
        let default = sandbox
            .as_deref()
            .map(directory)
            .unwrap_or_else(|| base.clone());
        let files: Vec<_> = tree
            .subtree_items(index)
            .filter(|entry| !entry.change.directory && entry.change.op != Op::Delete)
            .filter_map(|entry| {
                Some(CopyFile {
                    source: entry.change.clone(),
                    relative: entry.path(self.paths)?.strip_prefix(&base).ok()?.to_owned(),
                })
            })
            .collect();
        if files.is_empty() {
            self.status = Some(Status::Info(
                "No files to copy · Merge to skips deletions".into(),
            ));
        } else {
            self.dialog = Some(Dialog::Destination(Picker::new(&default, files, sandbox)));
        }
    }

    /// Merge the subtree under the cursor. A host path selects it exactly; a sandbox
    /// directory must show a single host directory that holds all its changes.
    fn merge_here(&mut self) -> Step {
        let paths = self.paths;
        let selection = self.with_tree(|tree| {
            let index = tree.current_index()?;
            let node = tree.current()?;
            let hosts: Vec<PathBuf> = tree
                .subtree_items(index)
                .map(|entry| entry.host().to_owned())
                .collect();
            Some((node.path.to_owned(), hosts))
        });
        let Some((path, hosts)) = selection else {
            return Step::Stay;
        };
        let host = match paths {
            PathMode::Host => Some(path),
            PathMode::Sandbox => self
                .mapping()
                .ok()
                .and_then(|mapping| mapping.host_of(&path))
                .filter(|host| hosts.iter().all(|path| path.starts_with(host))),
        };
        match host {
            Some(host) => self.merge(host),
            None => {
                self.status = Some(Status::Info(
                    "These changes come from several host paths · p shows host paths".into(),
                ));
                Step::Stay
            }
        }
    }

    /// Never merge beyond `--filter`: a directory above it merges just the filter.
    fn merge(&mut self, host: PathBuf) -> Step {
        if self.scope.starts_with(&host) {
            Step::Merge(self.scope.clone())
        } else {
            Step::Merge(host)
        }
    }

    /// Ask before merging what a scan found under a path.
    pub(super) fn ask(&mut self, pending: Pending) {
        self.dialog = if pending.changes.is_empty() {
            self.status = Some(Status::Info(format!(
                "Nothing to merge under {}",
                pending.filter.display()
            )));
            None
        } else if pending.conflicts.is_empty() {
            Some(Dialog::Confirm(pending))
        } else {
            Some(Dialog::Conflicts(pending))
        };
    }

    /// Mark what a merge applied.
    pub(super) fn merged(&mut self, pending: &Pending) {
        self.merged
            .extend(pending.changes.iter().map(|change| change.path.clone()));
        self.status = Some(Status::Info(format!(
            "Merged {} change(s) under {}",
            pending.changes.len(),
            pending.filter.display()
        )));
    }
}

/// Where a tree row is on the host and in the sandbox.
pub(super) struct Locations {
    pub host: Option<PathBuf>,
    pub sandbox: Option<PathBuf>,
    /// The host source of the overlay that shows the row.
    pub overlay: Option<PathBuf>,
}

/// What the cursor is on before switching path modes.
enum Target {
    Change(PathBuf),
    Path(PathBuf),
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::{changes::Op, command::changes_view::model::entries};
    use KeyCode::*;

    pub(in crate::command::changes_view) fn change(op: Op, path: &str) -> Change {
        Change {
            op,
            path: path.into(),
            directory: false,
        }
    }

    /// Changes under an overlay of `/src/app` mounted at `/work/app`, and one outside.
    pub(in crate::command::changes_view) fn screen() -> Screen {
        let mapping = Mapping::from_pairs(&[("/src/app", "/work/app")]);
        let changes = vec![
            change(Op::Add, "/src/app/a/b/c/new.rs"),
            change(Op::Modify, "/src/app/a/b/c/old.rs"),
            change(Op::Delete, "/src/app/README.md"),
            change(Op::Modify, "/var/log/x"),
        ];
        let entries = entries(changes, &mapping);
        Screen::new("demo", Path::new("/"), entries, Ok(mapping))
    }

    fn current(screen: &Screen) -> PathBuf {
        screen.tree().current().unwrap().path.to_owned()
    }

    #[test]
    fn the_filter_keeps_matches_with_their_parents_and_starts_on_the_first() {
        let mut screen = screen();
        screen.key(Char('/'), 1);
        for c in "old".chars() {
            screen.key(Char(c), 1);
        }
        assert_eq!(screen.shown().count(), 1);
        assert_eq!(current(&screen), Path::new("/src/app/a/b/c/old.rs"));
        screen.key(Enter, 1);
        assert!(!screen.prompt);
        assert_eq!(screen.query.as_str(), "old");
        screen.key(Esc, 1);
        assert!(screen.query.is_empty());
        assert_eq!(screen.shown().count(), 4);
        assert!(matches!(screen.key(Esc, 1), Step::Quit));
    }

    #[test]
    fn switching_paths_stays_on_the_change_and_hides_unmounted_ones() {
        let mut screen = screen();
        screen.key(Char('/'), 1);
        screen.paste("readme");
        screen.key(Enter, 1);
        screen.key(Char('p'), 1);
        assert_eq!(screen.paths, PathMode::Sandbox);
        assert_eq!(current(&screen), Path::new("/work/app/README.md"));
        screen.key(Esc, 1);
        assert_eq!(screen.shown().count(), 3);
        assert_eq!(screen.unmounted(), 1);
    }

    #[test]
    fn viewing_a_directory_lists_its_changes_in_tree_order() {
        let mut screen = screen();
        screen.key(Down, 1);
        screen.key(Down, 1);
        assert_eq!(current(&screen), Path::new("/src/app"));
        let Step::View(changes) = screen.key(Char('d'), 1) else {
            panic!("expected a view");
        };
        let paths: Vec<_> = changes.iter().map(|change| change.path.clone()).collect();
        assert_eq!(
            paths,
            [
                PathBuf::from("/src/app/README.md"),
                "/src/app/a/b/c/new.rs".into(),
                "/src/app/a/b/c/old.rs".into()
            ]
        );
        // Enter folds a directory rather than viewing it.
        assert!(matches!(screen.key(Enter, 1), Step::Stay));
    }

    #[test]
    fn f_and_l_toggle_force_and_the_lock() {
        let mut screen = screen();
        assert!(screen.force && screen.lock == Lock::IgnoreBusy);
        screen.key(Char('F'), 1);
        screen.key(Char('L'), 1);
        assert!(!screen.force && screen.lock == Lock::Required);
        screen.key(Char('F'), 1);
        screen.key(Char('L'), 1);
        assert!(screen.force && screen.lock == Lock::IgnoreBusy);
        // F still means "merge anyway" inside the conflicts dialog.
        screen.ask(Pending {
            filter: "/src".into(),
            changes: vec![change(Op::Modify, "/src/app/x")],
            conflicts: vec!["/src/app/x".into()],
        });
        assert!(matches!(
            screen.key(Char('F'), 1),
            Step::Commit { force: true, .. }
        ));
        assert!(screen.force);
    }

    #[test]
    fn merge_to_keeps_the_filename_and_accepts_only_an_absolute_directory() {
        let mut screen = screen();
        screen.key(Char('p'), 1);
        screen.key(Char('/'), 1);
        screen.paste("new.rs");
        screen.key(Enter, 1);
        screen.key(Char('M'), 1);
        let Step::PreviewCopy(request, sandbox) = screen.key(Enter, 1) else {
            panic!("expected preview")
        };
        assert_eq!(
            sandbox.as_deref(),
            Some(Path::new("/work/app/a/b/c/new.rs"))
        );
        assert_eq!(request.directory, Path::new("/work/app/a/b/c"));
        assert_eq!(request.files.len(), 1);
        assert_eq!(request.files[0].relative, Path::new("new.rs"));
        screen.key(Char('M'), 1);
        screen.key(Home, 1);
        screen.paste("../bad");
        assert!(matches!(screen.key(Enter, 1), Step::Stay));
        screen.paste("/tmp/review");
        screen.paste("y\n");
        let Step::PreviewCopy(request, sandbox) = screen.key(Enter, 1) else {
            panic!("expected preview")
        };
        assert_eq!(request.directory, Path::new("/tmp/review"));
        screen.force = false;
        screen.dialog = Some(Dialog::Copy {
            sandbox,
            preview: CopyPreview {
                request,
                overwrites: ["new.rs".into()].into(),
            },
            first: 0,
        });
        assert!(matches!(screen.key(Char('F'), 1), Step::Copy(_)));
    }

    #[test]
    fn merge_to_from_above_the_filter_uses_the_mapped_filter_directory() {
        let mut screen = screen();
        screen.scope = "/src/app".into();
        screen
            .entries
            .retain(|entry| entry.host().starts_with(&screen.scope));
        screen.key(Char('M'), 1);
        let Step::PreviewCopy(request, sandbox) = screen.key(Enter, 1) else {
            panic!("expected preview")
        };
        assert_eq!(sandbox.as_deref(), Some(Path::new("/work/app")));
        assert_eq!(request.directory, Path::new("/work/app"));
        assert_eq!(request.files[0].relative, Path::new("a/b/c/new.rs"));
    }

    #[test]
    fn merging_from_the_root_stays_within_the_filter() {
        let mut screen = screen();
        screen.scope = "/src".into();
        let Step::Merge(path) = screen.key(Char('m'), 1) else {
            panic!("expected a merge");
        };
        assert_eq!(path, Path::new("/src"));
        screen.key(Down, 1);
        screen.key(Down, 1);
        let Step::Merge(path) = screen.key(Char('m'), 1) else {
            panic!("expected a merge");
        };
        assert_eq!(path, Path::new("/src/app"));
    }

    #[test]
    fn a_sandbox_directory_merges_only_through_a_single_host_directory() {
        let mut screen = screen();
        screen.key(Char('p'), 1);
        assert!(matches!(screen.key(Char('m'), 1), Step::Stay));
        screen.key(Down, 1);
        screen.key(Down, 1);
        assert_eq!(current(&screen), Path::new("/work/app"));
        let Step::Merge(path) = screen.key(Char('m'), 1) else {
            panic!("expected a merge");
        };
        assert_eq!(path, Path::new("/src/app"));
    }

    #[test]
    fn only_y_confirms_and_only_f_overrides_conflicts() {
        let pending = |conflicts: Vec<PathBuf>| Pending {
            filter: "/src".into(),
            changes: vec![change(Op::Modify, "/src/app/x")],
            conflicts,
        };
        let mut screen = screen();
        screen.ask(pending(Vec::new()));
        assert!(matches!(screen.key(Char('n'), 1), Step::Stay));
        assert!(screen.dialog.is_none());
        screen.ask(pending(Vec::new()));
        assert!(matches!(
            screen.key(Char('y'), 1),
            Step::Commit { force: false, .. }
        ));
        screen.ask(pending(vec!["/src/app/x".into()]));
        assert!(matches!(screen.key(Char('y'), 1), Step::Stay));
        screen.ask(pending(vec!["/src/app/x".into()]));
        let Step::Commit { pending, force } = screen.key(Char('F'), 1) else {
            panic!("expected a commit");
        };
        assert!(force);
        screen.merged(&pending);
        assert!(screen.merged.contains(Path::new("/src/app/x")));
        screen.ask(Pending {
            filter: "/none".into(),
            changes: Vec::new(),
            conflicts: Vec::new(),
        });
        assert!(screen.dialog.is_none() && screen.status.is_some());
    }

    #[test]
    fn the_overlay_list_jumps_to_the_source_or_destination() {
        let mut screen = screen();
        screen.key(Char('o'), 1);
        assert!(matches!(screen.dialog, Some(Dialog::Overlays(0))));
        screen.key(Enter, 1);
        assert_eq!(current(&screen), Path::new("/src/app"));
        assert!(
            screen
                .tree()
                .visible_nodes()
                .any(|(_, node)| node.path.ends_with("README.md"))
        );
        screen.key(Char('p'), 1);
        screen.key(Char('o'), 1);
        screen.key(Enter, 1);
        assert_eq!(current(&screen), Path::new("/work/app"));
    }
}
