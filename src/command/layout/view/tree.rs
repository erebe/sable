//! A destination tree in display order. Folding a branch never changes its children.

use super::filter::Types;
use crate::command::layout::mount_table::{Origin, Row};
use ratatui::crossterm::event::KeyCode;
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

/// Filter the saved entries before synthesizing their parent directories.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum View {
    Full,
    Extra,
    AutoMounts,
}

impl View {
    /// Name the active view after its saved layout section.
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Full => "Full",
            Self::Extra => "Extra",
            Self::AutoMounts => "AutoMounts",
        }
    }

    fn includes(self, origin: Origin) -> bool {
        match self {
            Self::Full => true,
            Self::AutoMounts => origin == Origin::Automatic,
            Self::Extra => matches!(origin, Origin::Explicit(_)),
        }
    }
}

/// One path component, either a saved mount or an implicit parent.
pub(super) struct Node<'a> {
    pub path: &'a Path,
    pub mount: Option<&'a Row<'a>>,
    pub parent: Option<usize>,
    pub last: bool,
    pub folded: bool,
    // First row outside the subtree, including when some descendants are folded.
    end: usize,
}

/// Preserve branch choices and the cursor across config replacements.
#[derive(Default)]
pub(super) struct Position {
    folds: HashMap<PathBuf, bool>,
    selected: usize,
}

/// Nodes stay in preorder; the selection indexes only visible rows.
pub(super) struct Tree<'a> {
    view: View,
    types: Types,
    counts: Counts,
    nodes: Vec<Node<'a>>,
    visible: Vec<usize>,
    selected: usize,
}

/// How many saved mounts of each origin the view shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Counts {
    pub(super) automatic: usize,
    pub(super) explicit: usize,
}

impl<'a> Tree<'a> {
    /// Sorted destinations share a prefix with the preceding branch. Reuse its
    /// directories, but give stacked mounts at the same path separate rows.
    pub(super) fn new(rows: &'a [Row<'a>], view: View, types: Types) -> Self {
        let mut nodes: Vec<Node<'a>> = Vec::new();
        let mut branch: Vec<usize> = Vec::new();
        let (mut automatic, mut explicit) = (0, 0);
        for entry in rows
            .iter()
            .filter(|row| view.includes(row.origin) && types.includes(row.kind))
        {
            match entry.origin {
                Origin::Automatic => automatic += 1,
                Origin::Explicit(_) => explicit += 1,
            }
            let paths: Vec<_> = entry.path.ancestors().collect();
            for (depth, path) in paths.into_iter().rev().enumerate() {
                if let Some(&previous) = branch.get(depth) {
                    if path != entry.path && nodes[previous].path == path {
                        continue;
                    }
                    nodes[previous].last = false;
                    for index in branch.drain(depth..) {
                        nodes[index].end = nodes.len();
                    }
                }
                let parent = branch.last().copied();
                branch.push(nodes.len());
                nodes.push(Node {
                    path,
                    mount: (path == entry.path).then_some(entry),
                    parent,
                    last: true,
                    folded: false,
                    end: 0,
                });
            }
        }
        for index in branch {
            nodes[index].end = nodes.len();
        }
        // Root is level zero. Open deeper branches one level at a time.
        for (index, node) in nodes.iter_mut().enumerate() {
            node.folded = node.end > index + 1 && node.path.components().count() > 3;
        }
        let mut tree = Self {
            view,
            types,
            counts: Counts {
                automatic,
                explicit,
            },
            visible: Vec::with_capacity(nodes.len()),
            nodes,
            selected: 0,
        };
        tree.rebuild_visible();
        tree
    }

    /// Rebuild from the same snapshot, keeping the cursor on the same layer if visible.
    pub(super) fn filter(&mut self, rows: &'a [Row<'a>], types: Types) {
        let current = self.current().and_then(|node| node.mount);
        let mut tree = Self::new(rows, self.view, types);
        tree.restore(&self.position(), None);
        if let Some(selected) = current
            && let Some(index) = tree.visible.iter().position(|&i| {
                tree.nodes[i]
                    .mount
                    .is_some_and(|row| std::ptr::eq(row, selected))
            })
        {
            tree.selected = index;
        }
        *self = tree;
    }

    /// Remember only branches, not the whole snapshot.
    pub(super) fn position(&self) -> Position {
        let folds = self
            .nodes
            .iter()
            .enumerate()
            .filter(|(index, _)| self.is_branch(*index))
            .map(|(_, node)| (node.path.to_owned(), node.folded))
            .collect();
        Position {
            folds,
            selected: self.selected,
        }
    }

    /// Reveal a newly added mount even if one of its parents was folded.
    pub(super) fn restore(&mut self, position: &Position, added: Option<&Path>) {
        for (index, node) in self.nodes.iter_mut().enumerate() {
            if node.end > index + 1 {
                if added.is_some_and(|dst| dst != node.path && dst.starts_with(node.path)) {
                    node.folded = false;
                } else if let Some(&folded) = position.folds.get(node.path) {
                    node.folded = folded;
                }
            }
        }
        self.rebuild_visible();
        self.selected = added
            .and_then(|dst| {
                self.visible
                    .iter()
                    .rposition(|&i| self.nodes[i].path == dst)
            })
            .unwrap_or_else(|| position.selected.min(self.visible.len().saturating_sub(1)));
    }

    pub(super) fn view(&self) -> View {
        self.view
    }

    pub(super) fn types(&self) -> Types {
        self.types
    }

    pub(super) fn counts(&self) -> Counts {
        self.counts
    }

    /// The cursor's position among the visible rows.
    pub(super) fn selected(&self) -> usize {
        self.selected
    }

    /// Whether the view and filter leave no row at all.
    pub(super) fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// Visible rows in display order, with the index other queries take.
    pub(super) fn visible_nodes(&self) -> impl ExactSizeIterator<Item = (usize, &Node<'a>)> {
        self.visible
            .iter()
            .map(|&index| (index, &self.nodes[index]))
    }

    /// The parents of a node, nearest first.
    pub(super) fn ancestors(&self, node: &Node<'a>) -> impl Iterator<Item = &Node<'a>> {
        std::iter::successors(node.parent.map(|index| &self.nodes[index]), |node| {
            node.parent.map(|index| &self.nodes[index])
        })
    }

    /// Whether a node has descendants, including hidden ones.
    pub(super) fn is_branch(&self, index: usize) -> bool {
        self.nodes[index].end > index + 1
    }

    /// The selected node, absent only for an empty layout.
    pub(super) fn current(&self) -> Option<&Node<'a>> {
        self.visible
            .get(self.selected)
            .map(|&index| &self.nodes[index])
    }

    fn toggle(&mut self, index: usize) {
        self.nodes[index].folded = !self.nodes[index].folded;
        self.rebuild_visible();
    }

    fn rebuild_visible(&mut self) {
        self.visible.clear();
        let mut i = 0;
        while let Some(node) = self.nodes.get(i) {
            self.visible.push(i);
            i = if node.folded { node.end } else { i + 1 };
        }
    }

    /// Move only through visible rows. Folding at the cursor keeps it on the branch.
    pub(super) fn navigate(&mut self, key: KeyCode, page: usize) {
        use KeyCode::*;
        let Some(&index) = self.visible.get(self.selected) else {
            return;
        };
        let node = &self.nodes[index];
        let branch = self.is_branch(index);
        let last = self.visible.len() - 1;
        match key {
            Up | Char('k') => self.selected = self.selected.saturating_sub(1),
            Down | Char('j') => self.selected = (self.selected + 1).min(last),
            PageUp => self.selected = self.selected.saturating_sub(page),
            PageDown => self.selected = (self.selected + page).min(last),
            Home | Char('g') => self.selected = 0,
            End | Char('G') => self.selected = last,
            Enter | Char(' ') if branch => self.toggle(index),
            Left | Char('h') => {
                if branch && !node.folded {
                    self.toggle(index);
                } else if let Some(parent) = node.parent {
                    self.selected = self.visible.partition_point(|&i| i < parent);
                }
            }
            Right | Char('l') if branch => {
                if node.folded {
                    self.toggle(index);
                } else {
                    self.selected += 1;
                }
            }
            _ => (),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        command::layout::{mount_table::rows, tests::entry},
        utils::mounts::EntryKind,
    };
    use KeyCode::*;
    use anyhow::Result;

    #[test]
    fn three_levels_are_visible_and_deeper_branches_open_one_at_a_time() -> Result<()> {
        let mounts = [entry("/a/b/c/d/e", EntryKind::Tmpfs { mode: None })];
        let rows = rows(Path::new("/"), &[], &mounts)?;
        let mut tree = Tree::new(&rows, View::Full, Types::ALL);
        assert_eq!(tree.visible, [0, 1, 2, 3]);
        tree.navigate(End, 1);
        tree.navigate(Right, 1);
        assert_eq!(tree.visible, [0, 1, 2, 3, 4]);
        assert!(tree.nodes[4].folded);
        assert!(!tree.nodes[5].folded);
        Ok(())
    }

    #[test]
    fn folds_preserve_nested_state_and_skip_hidden_rows() -> Result<()> {
        let mounts = ["/a/b/c", "/a/d", "/z"].map(|p| entry(p, EntryKind::Tmpfs { mode: None }));
        let rows = rows(Path::new("/"), &[], &mounts)?;
        let mut tree = Tree::new(&rows, View::Full, Types::ALL);
        for key in [Right, Right, Enter, Left, Left, Down] {
            tree.navigate(key, 3);
        }
        assert_eq!(tree.current().unwrap().path, Path::new("/z"));
        assert_eq!(tree.visible, [0, 1, 5]);
        for key in [Up, Char(' '), Char('l'), Char('j')] {
            tree.navigate(key, 3);
        }
        assert_eq!(tree.current().unwrap().path, Path::new("/a/d"));
        assert_eq!(tree.visible, [0, 1, 2, 4, 5]);
        tree.navigate(PageUp, 8);
        tree.navigate(Left, 8);
        assert_eq!(tree.visible, [0]);
        tree.navigate(PageDown, 8);
        assert_eq!(tree.selected, 0);
        Ok(())
    }

    #[test]
    fn mounted_parents_and_stacked_destinations_remain_selectable() -> Result<()> {
        let mounts = ["/", "/app", "/app", "/app/sub", "/app-x"]
            .map(|p| entry(p, EntryKind::Tmpfs { mode: None }));
        let rows = rows(Path::new("/"), &[], &mounts)?;
        let mut tree = Tree::new(&rows, View::Full, Types::ALL);
        assert_eq!(tree.nodes.len(), mounts.len());
        assert!(tree.nodes.iter().all(|node| node.mount.is_some()));
        tree.navigate(PageDown, 2);
        tree.navigate(Left, 2);
        assert_eq!(tree.visible, [0, 1, 2, 4]);
        tree.navigate(End, 2);
        tree.navigate(Char('h'), 2);
        assert_eq!(tree.selected, 0);
        Ok(())
    }
}
