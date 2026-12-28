//! The saved mounts a view and type filter keep, as a destination tree.

use super::filter::Types;
use crate::command::{
    layout::mount_table::{Origin, Row},
    tui::tree::PathTree,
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

/// The saved mounts the view and type filter keep, as a destination tree.
pub(super) struct Tree<'a> {
    view: View,
    types: Types,
    counts: Counts,
    paths: PathTree<'a, Row<'a>>,
}

/// How many saved mounts of each origin the view shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Counts {
    pub(super) automatic: usize,
    pub(super) explicit: usize,
}

impl<'a> Tree<'a> {
    /// Filter the rows, then synthesize their parent directories.
    pub(super) fn new(rows: &'a [Row<'a>], view: View, types: Types) -> Self {
        let kept: Vec<_> = rows
            .iter()
            .filter(|row| view.includes(row.origin) && types.includes(row.kind))
            .collect();
        let automatic = kept
            .iter()
            .filter(|row| row.origin == Origin::Automatic)
            .count();
        Self {
            view,
            types,
            counts: Counts {
                automatic,
                explicit: kept.len() - automatic,
            },
            paths: PathTree::new(kept.into_iter().map(|row| (row.path, row))),
        }
    }

    /// Rebuild from the same snapshot, keeping the cursor on the same layer if visible.
    pub(super) fn filter(&mut self, rows: &'a [Row<'a>], types: Types) {
        let current = self.paths.current().and_then(|node| node.item);
        let mut tree = Self::new(rows, self.view, types);
        tree.paths.restore(&self.paths.position(), None);
        if let Some(selected) = current {
            let visible: Vec<_> = tree
                .paths
                .visible_nodes()
                .filter_map(|(_, node)| node.item)
                .collect();
            if visible.iter().any(|row| std::ptr::eq(*row, selected)) {
                tree.paths.select_item(|row| std::ptr::eq(row, selected));
            }
        }
        *self = tree;
    }

    /// The destination tree, for navigation and drawing.
    pub(super) fn paths(&self) -> &PathTree<'a, Row<'a>> {
        &self.paths
    }

    pub(super) fn paths_mut(&mut self) -> &mut PathTree<'a, Row<'a>> {
        &mut self.paths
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
}
