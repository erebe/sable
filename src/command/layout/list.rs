//! List explicit mounts without taking the sandbox or config lock.

use super::mount_table;
use crate::{command::launch, store::Store, utils::mounts::Layout};
use anyhow::Result;

/// Print the saved mounts in destination order.
pub fn run(store: &Store, name: &str) -> Result<()> {
    let plan = launch::load_config_file(&store.inspect_config(name)?)?;
    let entries = &plan.extra.entries;
    let numbered = (1..).zip(by_destination(&plan.extra).map(|index| &entries[index]));
    print!("{}", mount_table::render(numbered)?);
    Ok(())
}

/// Indexes of the explicit mounts in the order `layout list` shows and numbers them:
/// by destination, so a parent comes before its children, and in mount order for
/// equal destinations. The saved mount order, which decides what hides what, is
/// unchanged.
fn by_destination(layout: &Layout) -> impl Iterator<Item = usize> {
    let mut order: Vec<usize> = (0..layout.entries.len()).collect();
    // Path ordering compares components, so /a/b sorts before /a-b. The sort is stable.
    order.sort_by(|&a, &b| layout.entries[a].path.cmp(&layout.entries[b].path));
    order.into_iter()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{command::layout::tests::entry, utils::mounts::EntryKind};

    #[test]
    fn mounts_are_numbered_by_destination_with_parents_first_and_ties_in_mount_order() {
        let tmpfs = || EntryKind::Tmpfs { mode: None };
        let layout = Layout {
            entries: vec![
                entry("/home/ada/.claude/skills", tmpfs()),
                entry("/home/ada-x", tmpfs()),
                entry("/home/ada", tmpfs()),
                entry("/data", EntryKind::Bind { src: "/srv".into() }),
                entry("/home/ada/.claude", tmpfs()),
                entry("/data", tmpfs()),
            ],
            excluded_roots: Vec::new(),
        };
        assert_eq!(
            by_destination(&layout).collect::<Vec<_>>(),
            [3, 5, 2, 4, 0, 1]
        );
    }
}
