//! Browse the saved layout and reload it after each successful edit.

use super::{
    editor::{Action, Editor},
    filter::{Picker, Types},
    tree::{Counts, Node, Position, Tree, View},
};
use crate::{
    command::{
        launch,
        layout::mount_table::{self, Kind, Origin, Row as Mount},
    },
    store::Store,
    utils::display::one_line,
};
use anyhow::{Context, Result};
use ratatui::{
    Frame,
    crossterm::{
        event::{
            self, DisableBracketedPaste, EnableBracketedPaste, Event, KeyCode, KeyEventKind,
            KeyModifiers,
        },
        execute,
    },
    layout::{Constraint, Layout},
    style::{Color, Style, Stylize},
    text::{Line, Text},
    widgets::{Block, BorderType, Padding, Paragraph, Row, Table, TableState, Wrap},
};
use std::path::{Path, PathBuf};

/// Restore the terminal even if initialization, drawing or reading a key fails.
pub(super) fn browse(store: &Store, name: &str) -> Result<()> {
    let result = ratatui::try_init()
        .context("initializing terminal")
        .and_then(|mut terminal| {
            execute!(std::io::stdout(), EnableBracketedPaste)
                .context("enabling bracketed paste")?;
            let result = run(&mut terminal, store, name);
            let disabled = execute!(std::io::stdout(), DisableBracketedPaste);
            result?;
            disabled.context("disabling bracketed paste")
        });
    let restored = ratatui::try_restore();
    result.context("browsing sandbox mounts")?;
    restored.context("restoring terminal")
}

fn run(terminal: &mut ratatui::DefaultTerminal, store: &Store, name: &str) -> Result<()> {
    let mut saved = [View::Full, View::Extra, View::AutoMounts]
        .map(|view| (view, Position::default(), TableState::default()));
    let mut added: Option<PathBuf> = None;
    let mut types = Types::ALL;
    loop {
        let plan = launch::load_config_file(&store.inspect_config(name)?)?;
        let rows = mount_table::from_plan(&plan)?;
        let mut editor = None;
        if let Some(dst) = &added
            && let Some(row) = rows
                .iter()
                .rfind(|row| row.path == dst && matches!(row.origin, Origin::Explicit(_)))
            && !types.includes(row.kind)
        {
            editor = Some(Editor::Notice(format!(
                "Added {} at {}. Press f to include it in the filter.",
                row.kind.label(),
                row.dst
            )));
            added = None;
        }
        let mut views = saved.map(|(view, position, state)| {
            let mut tree = Tree::new(&rows, view, types);
            tree.restore(
                &position,
                added.as_deref().filter(|_| view != View::AutoMounts),
            );
            (tree, state)
        });
        loop {
            let (tree, state) = &mut views[0];
            let mut page = 1;
            terminal.draw(|frame| {
                page = draw(frame, name, tree, state);
                if let Some(dialog) = &editor {
                    dialog.draw(frame);
                }
            })?;
            let key = match read_input(&mut editor)? {
                Input::Quit => return Ok(()),
                Input::Redraw => continue,
                Input::Key(key) => key,
            };
            if let Some(dialog) = &mut editor {
                match dialog.key(key, store, name, &plan.extra.entries) {
                    Action::Stay => (),
                    Action::Cancel => editor = None,
                    Action::Filtered(selection) => {
                        types = selection;
                        for (tree, _) in &mut views {
                            tree.filter(&rows, types);
                        }
                        editor = None;
                    }
                    Action::Added(dst) => {
                        added = Some(dst);
                        if tree.view() == View::AutoMounts {
                            views.rotate_left(1);
                        }
                        break;
                    }
                    Action::Deleted => {
                        added = None;
                        break;
                    }
                }
                continue;
            }
            match key {
                KeyCode::Esc | KeyCode::Char('q') => return Ok(()),
                KeyCode::Char('s') => views.rotate_left(1),
                KeyCode::Char('f') => editor = Some(Editor::Filter(Picker::new(types))),
                KeyCode::Char('a') => editor = Some(Editor::add(&plan.root)),
                KeyCode::Char('d') => {
                    editor = Some(Editor::delete(tree.current().and_then(|node| node.mount)))
                }
                code => tree.navigate(code, page),
            }
        }
        saved = views.map(|(tree, state)| (tree.view(), tree.position(), state));
    }
}

enum Input {
    Quit,
    Redraw,
    Key(KeyCode),
}

// Pasted text must never trigger shortcuts or confirm an edit.
fn read_input(editor: &mut Option<Editor>) -> Result<Input> {
    Ok(match event::read().context("reading terminal event")? {
        Event::Key(key) if key.kind == KeyEventKind::Release => Input::Redraw,
        Event::Key(key) if key.modifiers.contains(KeyModifiers::CONTROL) => {
            if key.code == KeyCode::Char('c') {
                Input::Quit
            } else {
                Input::Redraw
            }
        }
        Event::Key(key) => Input::Key(key.code),
        Event::Paste(text) => {
            if let Some(editor) = editor {
                editor.paste(&text);
            }
            Input::Redraw
        }
        _ => Input::Redraw,
    })
}

fn draw(frame: &mut Frame, name: &str, tree: &Tree, state: &mut TableState) -> usize {
    let area = frame.area();
    let info = tree.current().map(details).unwrap_or_default();
    let width = usize::from(area.width.max(1));
    let lines = info
        .lines
        .iter()
        .map(|line| line.width().div_ceil(width))
        .sum::<usize>();
    // Leave room for navigation on short screens, even with very long paths.
    let info_height = if area.height < 8 {
        0
    } else {
        lines.min(usize::from(area.height / 4)) as u16
    };
    let [body, footer, help] = Layout::vertical([
        Constraint::Min(3),
        Constraint::Length(info_height),
        Constraint::Length(1),
    ])
    .areas(area);
    let mut title = Line::default();
    if area.width >= 48 {
        title.push_span(" SABLE ".cyan().bold());
        title.push_span(" /  ".dark_gray());
    }
    title.push_span(name.bold());
    title.push_span("  ·  ".dark_gray());
    title.push_span(format!("{} ", tree.view().label()).light_yellow().bold());
    if tree.types() != Types::ALL {
        title
            .push_span(format!("· types: {}/{} ", tree.types().count(), Types::ALL.count()).cyan());
    }
    let mut block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().dark_gray())
        .padding(Padding::horizontal(1))
        .title(title);
    let keys = if area.width >= 76 {
        " s source  f filter  a add  d delete  ↑↓ move  ←→ fold  Enter toggle  q quit"
    } else {
        " s source  f filter  a add  d delete  q quit  ↑↓ move  ←→ fold/open"
    };
    frame.render_widget(Line::from(keys).cyan(), help);
    if tree.is_empty() {
        frame.render_widget(
            Paragraph::new(if tree.types() == Types::ALL {
                "No mounts in this view"
            } else {
                "No matches · f to change filter"
            })
            .centered()
            .block(block),
            body,
        );
        return 1;
    }
    let Counts {
        automatic,
        explicit,
    } = tree.counts();
    let counts = match tree.view() {
        View::Full => format!("{automatic} auto  ·  {explicit} explicit"),
        View::AutoMounts => format!("{automatic} auto"),
        View::Extra => format!("{explicit} explicit"),
    };
    block = block.title_bottom(
        Line::from(format!(
            " {} / {}  ·  {counts} ",
            tree.selected() + 1,
            tree.visible_nodes().len()
        ))
        .right_aligned(),
    );
    // Drop distant ancestor guides before they push the filename off screen.
    let compact = body.width < 48;
    let origin_width = if compact { 1 } else { 8 };
    let max_guides = usize::from(body.width.saturating_sub(31 + origin_width) / 3);
    let rows = tree.visible_nodes().map(|(index, node)| {
        let (origin, kind) = node
            .mount
            .map(|mount| badges(mount, compact))
            .unwrap_or_default();
        Row::new([
            Text::from(label(tree, index, node, max_guides)),
            origin,
            kind,
        ])
    });
    let table = Table::new(
        rows,
        [
            Constraint::Fill(1),
            Constraint::Length(origin_width),
            Constraint::Length(8),
        ],
    )
    .block(block)
    .highlight_symbol("▌ ")
    .row_highlight_style(Style::new().white().bg(Color::Rgb(37, 54, 77)).bold());
    state.select(Some(tree.selected()));
    frame.render_stateful_widget(table, body, state);

    frame.render_widget(Paragraph::new(info).wrap(Wrap { trim: false }), footer);
    usize::from(body.height.saturating_sub(2).max(1))
}

fn details<'a>(node: &'a Node<'_>) -> Text<'a> {
    let (dst, label, src) = match node.mount {
        Some(mount) => {
            let label = if mount.kind == Kind::Symlink {
                " Link target  "
            } else {
                " Host source  "
            };
            let fallback = if mount.kind == Kind::Directory {
                "Created directory"
            } else {
                "Temporary filesystem"
            };
            (
                mount.dst.as_str().into(),
                label,
                mount.src.as_deref().unwrap_or(fallback),
            )
        }
        None => (
            one_line(node.path).into(),
            " Host source  ",
            "Directory · no mount",
        ),
    };
    Text::from(vec![
        Line::from(vec![" Destination  ".cyan().bold(), dst]),
        Line::from(vec![label.dark_gray().bold(), src.into()]),
    ])
}

fn badges(mount: &Mount, compact: bool) -> (Text<'static>, Text<'static>) {
    let origin = match (mount.origin, compact) {
        (Origin::Automatic, true) => "A",
        (Origin::Explicit(_), true) => "E",
        (origin, false) => origin.label(),
    };
    let origin = Text::from(origin).right_aligned();
    let kind = Text::from(mount.kind.label()).right_aligned();
    if mount.origin == Origin::Automatic {
        return (origin.dark_gray(), kind.gray());
    }
    let color = match mount.kind {
        Kind::Tmpfs => Color::LightMagenta,
        Kind::Overlay => Color::LightCyan,
        Kind::Bind => Color::LightGreen,
        Kind::RoBind | Kind::OptionalRoBind => Color::LightBlue,
        Kind::File => Color::LightYellow,
        Kind::Symlink | Kind::Directory => Color::Gray,
    };
    (origin.cyan(), kind.fg(color).bold())
}

fn label(tree: &Tree, index: usize, node: &Node, max_guides: usize) -> Line<'static> {
    // The root has no guide column.
    let mut guides: Vec<_> = tree
        .ancestors(node)
        .filter(|ancestor| ancestor.parent.is_some())
        .take(max_guides)
        .map(|ancestor| if ancestor.last { "   " } else { "│  " })
        .collect();
    guides.reverse();
    if node.parent.is_some() {
        guides.push(if node.last { "└─ " } else { "├─ " });
    }
    let arrow = if node.folded {
        "▸ "
    } else if tree.is_branch(index) {
        "▾ "
    } else {
        "  "
    };
    let mut name = one_line(node.path.file_name().map(Path::new).unwrap_or(node.path));
    if let Some(mount) = node.mount
        && mount.kind == Kind::Symlink
        && let Some(target) = &mount.src
    {
        name.push_str(" → ");
        name.push_str(target);
    }
    Line::from(vec![
        guides.concat().dark_gray(),
        arrow.cyan().bold(),
        match node.mount.map(|mount| mount.origin) {
            Some(Origin::Explicit(_)) => name.bold(),
            Some(Origin::Automatic) => name.gray(),
            None => name.dark_gray(),
        },
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        command::layout::{mount_table::rows, tests::entry},
        utils::mounts::EntryKind,
    };
    use ratatui::{Terminal, backend::TestBackend};

    fn screen(tree: &Tree, width: u16, height: u16) -> Result<String> {
        let mut terminal = Terminal::new(TestBackend::new(width, height))?;
        let mut state = TableState::default();
        terminal.draw(|frame| {
            draw(frame, "demo", tree, &mut state);
        })?;
        Ok(terminal
            .backend()
            .buffer()
            .content()
            .chunks(width.into())
            .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n"))
    }

    #[test]
    fn types_align_on_the_right_and_details_follow_selection() -> Result<()> {
        let mounts = [
            entry("/home", EntryKind::Tmpfs { mode: None }),
            entry(
                "/home/app",
                EntryKind::ReadOnlyBind {
                    src: "/srv/app".into(),
                },
            ),
            entry(
                "/work",
                EntryKind::Overlay {
                    src: "/projects".into(),
                },
            ),
        ];
        let rows = rows(Path::new("/"), &[], &mounts)?;
        let mut tree = Tree::new(&rows, View::Full, Types::ALL);
        tree.navigate(KeyCode::PageDown, 2);
        let text = screen(&tree, 80, 12)?;
        assert!(text.contains("/home/app") && text.contains("/srv/app"));
        for kind in ["tmpfs", "ro-bind", "overlay"] {
            assert!(text.contains(&format!("{kind} │")), "{text}");
        }
        tree.navigate(KeyCode::Left, 1);
        tree.navigate(KeyCode::Enter, 1);
        let folded = screen(&tree, 44, 9)?;
        assert!(
            folded.contains("▸ home") && !folded.contains("ro-bind"),
            "{folded}"
        );
        Ok(())
    }

    #[test]
    fn views_filter_by_origin_without_losing_shared_parent_paths() -> Result<()> {
        let auto = [
            entry(
                "/bin",
                EntryKind::Symlink {
                    target: "usr/bin".into(),
                },
            ),
            entry("/home", EntryKind::ParentDirectory),
        ];
        let extra = [entry("/home/ada", EntryKind::Tmpfs { mode: None })];
        let rows = rows(Path::new("/"), &auto, &extra)?;
        let full = screen(&Tree::new(&rows, View::Full, Types::ALL), 80, 14)?;
        assert!(
            full.contains("2 auto  ·  1 explicit")
                && full.contains("s source")
                && full.contains("f filter"),
            "{full}"
        );
        let mut mounts = Tree::new(&rows, View::AutoMounts, Types::ALL);
        mounts.navigate(KeyCode::Down, 1);
        let system = screen(&mounts, 80, 14)?;
        assert!(
            system.contains("bin → usr/bin") && system.contains("Link target  usr/bin"),
            "{system}"
        );
        assert!(
            system.contains("dir │") && !system.contains("tmpfs"),
            "{system}"
        );
        let explicit = screen(&Tree::new(&rows, View::Extra, Types::ALL), 80, 14)?;
        assert!(
            explicit.contains("home") && explicit.contains("tmpfs"),
            "{explicit}"
        );
        assert!(
            !explicit.contains("dir │") && !explicit.contains("symlink"),
            "{explicit}"
        );
        Ok(())
    }

    #[test]
    fn type_filter_combines_with_source_and_keeps_matching_layers_selectable() -> Result<()> {
        let auto = [
            entry("/app", EntryKind::ParentDirectory),
            entry("/etc", EntryKind::Directory { overlayable: true }),
        ];
        let extra = [
            entry(
                "/app/data",
                EntryKind::Bind {
                    src: "/host".into(),
                },
            ),
            entry("/app/data", EntryKind::Tmpfs { mode: None }),
        ];
        let rows = rows(Path::new("/"), &auto, &extra)?;
        let mut tree = Tree::new(&rows, View::Full, Types::ALL);
        tree.navigate(KeyCode::PageDown, 3);
        let mut picker = Picker::new(Types::ALL);
        for key in [
            KeyCode::Char('a'),
            KeyCode::Char(' '),
            KeyCode::Down,
            KeyCode::Char(' '),
        ] {
            picker.input(key);
        }
        tree.filter(&rows, picker.types);
        let text = screen(&tree, 80, 14)?;
        assert!(
            text.contains("types: 2/8") && text.contains("1 auto  ·  1 explicit"),
            "{text}"
        );
        assert!(
            text.contains("/app/data") && text.contains("overlay") && !text.contains("bind"),
            "{text}"
        );
        assert!(
            tree.visible_nodes()
                .nth(1)
                .is_some_and(|(_, node)| node.mount.is_none())
        );
        assert_eq!(
            tree.current().unwrap().mount.unwrap().origin,
            Origin::Explicit(1)
        );
        let mut automatic = Tree::new(&rows, View::AutoMounts, picker.types);
        assert_eq!(
            automatic.counts(),
            Counts {
                automatic: 1,
                explicit: 0
            }
        );
        picker.input(KeyCode::Char(' '));
        automatic.filter(&rows, picker.types);
        assert!(screen(&automatic, 44, 9)?.contains("No matches"));
        automatic.filter(&rows, Types::ALL);
        assert_eq!(automatic.counts().automatic, 2);
        Ok(())
    }

    #[test]
    fn empty_and_small_views_are_safe() -> Result<()> {
        let mut empty = Tree::new(&[], View::Full, Types::ALL);
        empty.navigate(KeyCode::Enter, 1);
        assert!(screen(&empty, 48, 10)?.contains("No mounts in this view"));
        let mounts = [entry("/line\nbreak", EntryKind::Tmpfs { mode: None })];
        let entries = rows(Path::new("/"), &[], &mounts)?;
        let tree = Tree::new(&entries, View::Full, Types::ALL);
        assert!(screen(&tree, 48, 10)?.contains("line\\nbreak"));
        screen(&tree, 4, 2)?;
        let leaf = "/a/b/c/d/e/f/g/h/i/leaf";
        let deep = [entry(leaf, EntryKind::Tmpfs { mode: None })];
        let entries = rows(Path::new("/"), &[], &deep)?;
        let mut tree = Tree::new(&entries, View::Full, Types::ALL);
        // One step per tree level unfolds the whole branch.
        for _ in Path::new(leaf).ancestors() {
            tree.navigate(KeyCode::End, 1);
            tree.navigate(KeyCode::Right, 1);
        }
        let narrow = screen(&tree, 32, 12)?;
        assert!(
            narrow
                .lines()
                .any(|line| line.contains("leaf") && line.contains("tmpfs")),
            "{narrow}"
        );
        Ok(())
    }
}
