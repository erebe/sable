//! A path tree in display order, shared by the browsers. Folding a branch never
//! changes its children.

use ratatui::crossterm::event::KeyCode;
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

/// One path component, either an item or an implicit parent directory.
pub(in crate::command) struct Node<'a, T> {
    pub path: &'a Path,
    pub item: Option<&'a T>,
    pub parent: Option<usize>,
    pub last: bool,
    pub folded: bool,
    // First row outside the subtree, including when some descendants are folded.
    end: usize,
}

/// Preserve branch choices and the cursor across rebuilds from a new snapshot.
#[derive(Default)]
pub(in crate::command) struct Position {
    folds: HashMap<PathBuf, bool>,
    selected: usize,
}

/// Nodes stay in preorder; the selection indexes only visible rows.
pub(in crate::command) struct PathTree<'a, T> {
    nodes: Vec<Node<'a, T>>,
    visible: Vec<usize>,
    selected: usize,
}

impl<'a, T> PathTree<'a, T> {
    /// Build from absolute paths sorted by `Path` order. Sorted paths share a prefix
    /// with the preceding branch: reuse its directories, but give items stacked at
    /// the same path separate rows.
    pub(in crate::command) fn new(items: impl IntoIterator<Item = (&'a Path, &'a T)>) -> Self {
        let mut nodes: Vec<Node<'a, T>> = Vec::new();
        let mut branch: Vec<usize> = Vec::new();
        for (item_path, item) in items {
            let paths: Vec<_> = item_path.ancestors().collect();
            for (depth, path) in paths.into_iter().rev().enumerate() {
                if let Some(&previous) = branch.get(depth) {
                    if path != item_path && nodes[previous].path == path {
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
                    item: (path == item_path).then_some(item),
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
            visible: Vec::with_capacity(nodes.len()),
            nodes,
            selected: 0,
        };
        tree.rebuild_visible();
        tree
    }

    /// Remember only branches, not the whole snapshot.
    pub(in crate::command) fn position(&self) -> Position {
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

    /// Reapply saved folds, and reveal `added` even if one of its parents was folded.
    pub(in crate::command) fn restore(&mut self, position: &Position, added: Option<&Path>) {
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

    /// Open every branch, so that all rows a filter kept are on screen.
    pub(in crate::command) fn unfold_all(&mut self) {
        for node in &mut self.nodes {
            node.folded = false;
        }
        self.rebuild_visible();
    }

    /// Move the cursor to the first item matching `wanted`, unfolding its parents.
    /// Returns whether one matched.
    pub(in crate::command) fn select_item(&mut self, wanted: impl Fn(&T) -> bool) -> bool {
        self.select(|node| node.item.is_some_and(&wanted))
    }

    /// Move the cursor to the row of `path`, unfolding its parents. Returns whether
    /// the tree has that row.
    pub(in crate::command) fn select_path(&mut self, path: &Path) -> bool {
        self.select(|node| node.path == path)
    }

    fn select(&mut self, wanted: impl Fn(&Node<'a, T>) -> bool) -> bool {
        let Some(index) = self.nodes.iter().position(wanted) else {
            return false;
        };
        let mut parent = self.nodes[index].parent;
        while let Some(i) = parent {
            self.nodes[i].folded = false;
            parent = self.nodes[i].parent;
        }
        self.rebuild_visible();
        self.selected = self.visible.partition_point(|&i| i < index);
        true
    }

    /// Unfold the branch under the cursor, so that its children show.
    pub(in crate::command) fn open_current(&mut self) {
        if let Some(index) = self.current_index()
            && self.nodes[index].folded
        {
            self.toggle(index);
        }
    }

    /// The cursor's position among the visible rows.
    pub(in crate::command) fn selected(&self) -> usize {
        self.selected
    }

    /// Whether the tree has no row at all.
    pub(in crate::command) fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// Visible rows in display order, with the index other queries take.
    pub(in crate::command) fn visible_nodes(
        &self,
    ) -> impl ExactSizeIterator<Item = (usize, &Node<'a, T>)> {
        self.visible
            .iter()
            .map(|&index| (index, &self.nodes[index]))
    }

    /// The parents of a node, nearest first.
    pub(in crate::command) fn ancestors<'s>(
        &'s self,
        node: &'s Node<'a, T>,
    ) -> impl Iterator<Item = &'s Node<'a, T>> {
        std::iter::successors(node.parent.map(|index| &self.nodes[index]), |node| {
            node.parent.map(|index| &self.nodes[index])
        })
    }

    /// The items of a node and of all its descendants, including hidden ones.
    pub(in crate::command) fn subtree_items(&self, index: usize) -> impl Iterator<Item = &'a T> {
        self.nodes[index..self.nodes[index].end]
            .iter()
            .filter_map(|node| node.item)
    }

    /// Whether a node has descendants, including hidden ones.
    pub(in crate::command) fn is_branch(&self, index: usize) -> bool {
        self.nodes[index].end > index + 1
    }

    /// The selected node and its index, absent only for an empty tree.
    pub(in crate::command) fn current_index(&self) -> Option<usize> {
        self.visible.get(self.selected).copied()
    }

    /// The selected node, absent only for an empty tree.
    pub(in crate::command) fn current(&self) -> Option<&Node<'a, T>> {
        self.current_index().map(|index| &self.nodes[index])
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
    pub(in crate::command) fn navigate(&mut self, key: KeyCode, page: usize) {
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
    use KeyCode::*;

    fn paths(items: &[&'static str]) -> Vec<&'static Path> {
        items.iter().map(|item| Path::new(*item)).collect()
    }

    fn tree<'a>(items: &'a [&'static Path]) -> PathTree<'a, &'static Path> {
        PathTree::new(items.iter().map(|path| (*path, path)))
    }

    #[test]
    fn three_levels_are_visible_and_deeper_branches_open_one_at_a_time() {
        let items = paths(&["/a/b/c/d/e"]);
        let mut tree = tree(&items);
        assert_eq!(tree.visible, [0, 1, 2, 3]);
        tree.navigate(End, 1);
        tree.navigate(Right, 1);
        assert_eq!(tree.visible, [0, 1, 2, 3, 4]);
        assert!(tree.nodes[4].folded);
        assert!(!tree.nodes[5].folded);
    }

    #[test]
    fn folds_preserve_nested_state_and_skip_hidden_rows() {
        let items = paths(&["/a/b/c", "/a/d", "/z"]);
        let mut tree = tree(&items);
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
    }

    #[test]
    fn items_at_parents_and_stacked_paths_remain_selectable() {
        let items = paths(&["/", "/app", "/app", "/app/sub", "/app-x"]);
        let mut tree = tree(&items);
        assert_eq!(tree.nodes.len(), items.len());
        assert!(tree.nodes.iter().all(|node| node.item.is_some()));
        tree.navigate(PageDown, 2);
        tree.navigate(Left, 2);
        assert_eq!(tree.visible, [0, 1, 2, 4]);
        tree.navigate(End, 2);
        tree.navigate(Char('h'), 2);
        assert_eq!(tree.selected, 0);
    }

    #[test]
    fn selecting_reveals_the_row_and_subtrees_include_hidden_items() {
        let items = paths(&["/a/b/c/d", "/a/b/c/e", "/z"]);
        let mut tree = tree(&items);
        assert!(tree.nodes[3].folded);
        assert!(tree.select_item(|path| *path == Path::new("/a/b/c/e")));
        assert_eq!(tree.current().unwrap().path, Path::new("/a/b/c/e"));
        assert!(!tree.select_item(|path| *path == Path::new("/missing")));
        assert!(tree.select_path(Path::new("/a/b/c")));
        tree.open_current();
        assert!(!tree.nodes[3].folded);
        assert!(tree.select_path(Path::new("/z")));
        assert_eq!(tree.current().unwrap().path, Path::new("/z"));
        assert!(!tree.select_path(Path::new("/a/x")));
        let all: Vec<_> = tree.subtree_items(1).collect();
        assert_eq!(all.len(), 2);
        tree.navigate(Home, 1);
        tree.navigate(Left, 1);
        tree.unfold_all();
        assert_eq!(tree.visible.len(), tree.nodes.len());
    }

    #[test]
    fn a_restored_position_keeps_folds_and_reveals_an_added_path() {
        let items = paths(&["/a/b/c/d", "/z/y"]);
        let mut first = tree(&items);
        first.navigate(Down, 1);
        first.navigate(Left, 1);
        let position = first.position();
        let mut again = tree(&items);
        again.restore(&position, None);
        assert_eq!(again.visible, first.visible);
        again.restore(&position, Some(Path::new("/a/b/c/d")));
        assert_eq!(again.current().unwrap().path, Path::new("/a/b/c/d"));
    }
}
