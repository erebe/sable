//! Draw the change tree and run the browser's steps until the user quits.

use super::{
    destination::Picker,
    load,
    model::{Entry, PathMode},
    pager,
    screen::{Dialog, Locations, Screen, Step},
};
use crate::{
    changes::Op,
    command::{
        merge::{Merger, Pending, copy::CopyPreview},
        tui::{
            self, Input, Status,
            tree::{Node, PathTree},
        },
    },
    store::{Lock, Store},
    utils::display::one_line,
};
use anyhow::Result;
use ratatui::{
    DefaultTerminal, Frame,
    layout::{Constraint, Layout},
    style::{Color, Style, Stylize},
    text::{Line, Span, Text},
    widgets::{Block, BorderType, Padding, Paragraph, Row, Table, TableState, Wrap},
};
use std::path::Path;

/// Run the browser until the user quits.
pub(super) fn run(
    terminal: &mut DefaultTerminal,
    mut screen: Screen,
    store: &Store,
    upper: &Path,
    config: &Path,
) -> Result<()> {
    let mut table = TableState::default();
    loop {
        let mut page = 1;
        terminal.draw(|frame| page = draw(frame, &screen, &mut table))?;
        let key = match tui::read_input()? {
            Input::Quit => return Ok(()),
            Input::Redraw => continue,
            Input::Paste(text) => {
                screen.paste(&text);
                continue;
            }
            Input::Key(key) => key,
        };
        match screen.key(key, page) {
            Step::Stay => (),
            Step::Quit => return Ok(()),
            Step::Rescan => match load(upper, &screen.scope, config) {
                Ok((entries, mapping)) => {
                    screen.reload(entries, mapping);
                    screen.status = Some(Status::Info(format!(
                        "{} change(s) under {}",
                        screen.total(),
                        screen.scope.display()
                    )));
                }
                Err(error) => screen.status = Some(Status::error(&error)),
            },
            Step::View(changes) => {
                if let Err(error) = tui::suspend(terminal, || pager::show(upper, &changes))? {
                    screen.status = Some(Status::error(&error));
                }
            }
            Step::PreviewCopy(request, sandbox) => {
                let result = with_merger(store, &screen.name, screen.lock, |merger| {
                    merger.check_copy(&screen.scope, &request)
                });
                screen.dialog = Some(match result {
                    Ok(overwrites) => Dialog::Copy {
                        sandbox,
                        preview: CopyPreview {
                            request,
                            overwrites,
                        },
                        first: 0,
                    },
                    Err(error) => {
                        let mut picker = Picker::new(&request.directory, request.files, sandbox);
                        picker.error = Some(format!("{error:#}"));
                        Dialog::Destination(picker)
                    }
                });
            }
            Step::Copy(preview) => {
                let result = with_merger(store, &screen.name, screen.lock, |merger| {
                    merger.copy_to(&screen.scope, &preview)
                });
                screen.status = Some(match result {
                    Ok(()) => Status::Info(format!(
                        "Copied {} file(s) to {}",
                        preview.request.files.len(),
                        one_line(&preview.request.directory)
                    )),
                    Err(error) => Status::error(&error),
                });
            }
            Step::Merge(filter) => {
                let force = screen.force;
                let lock = screen.lock;
                let scan = with_merger(store, &screen.name, lock, |merger| {
                    merger.pending(&filter, force)
                });
                match scan {
                    Ok(pending) => screen.ask(pending),
                    Err(error) => screen.status = Some(Status::error(&error)),
                }
            }
            Step::Commit { pending, force } => {
                let force = force || screen.force;
                let lock = screen.lock;
                let result = with_merger(store, &screen.name, lock, |merger| {
                    merger.recheck(&pending, force)?;
                    merger.commit(&pending)
                });
                match result {
                    Ok(()) => screen.merged(&pending),
                    Err(error) => screen.status = Some(Status::error(&error)),
                }
            }
        }
    }
}

/// Run `act` on a merger opened for this operation only, so the browser holds
/// the lock just while it merges. `Merger::recheck` makes a commit refuse
/// changes that moved since the scan.
fn with_merger<R>(
    store: &Store,
    name: &str,
    lock: Lock,
    act: impl FnOnce(&mut Merger) -> Result<R>,
) -> Result<R> {
    act(&mut Merger::new(store, store.open_existing(name, lock)?)?)
}

/// Draw the screen and return the page size for PageUp and PageDown.
pub(super) fn draw(frame: &mut Frame, screen: &Screen, table: &mut TableState) -> usize {
    let area = frame.area();
    let tree = screen.tree();
    let info = tree
        .current()
        .map(|node| details(screen.locate(node.path, node.item), screen))
        .unwrap_or_default();
    let info_height = if area.height < 10 {
        0
    } else {
        u16::try_from(info.lines.len()).unwrap_or(0)
    };
    let [body, footer, status, help] = Layout::vertical([
        Constraint::Min(3),
        Constraint::Length(info_height),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .areas(area);
    frame.render_widget(Line::from(keys(screen, area.width)).cyan(), help);
    frame.render_widget(status_line(screen), status);
    frame.render_widget(Paragraph::new(info).wrap(Wrap { trim: false }), footer);
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().dark_gray())
        .padding(Padding::horizontal(1))
        .title(title(screen, area.width));
    let page = usize::from(body.height.saturating_sub(2).max(1));
    if tree.is_empty() {
        frame.render_widget(
            Paragraph::new(empty_message(screen))
                .centered()
                .block(block),
            body,
        );
    } else {
        let block = block.title_bottom(counter(screen, &tree).right_aligned());
        let max_guides = usize::from(body.width.saturating_sub(26) / 3);
        let rows = tree.visible_nodes().map(|(index, node)| {
            Row::new([
                Text::from(label(screen, &tree, index, node, max_guides)),
                badge(screen, node.item),
            ])
        });
        let widget = Table::new(rows, [Constraint::Fill(1), Constraint::Length(3)])
            .block(block)
            .highlight_symbol("▌ ")
            .row_highlight_style(Style::new().white().bg(Color::Rgb(37, 54, 77)).bold());
        table.select(Some(tree.selected()));
        frame.render_stateful_widget(widget, body, table);
    }
    if let Some(dialog) = &screen.dialog {
        draw_dialog(frame, screen, dialog);
    }
    page
}

/// Draw the active dialog over the tree without changing the selection.
fn draw_dialog(frame: &mut Frame, screen: &Screen, dialog: &Dialog) {
    match dialog {
        Dialog::Destination(picker) => {
            let host = Line::from(vec![picker.text.as_str().bold(), "▏".cyan()]);
            let rows = usize::from(frame.area().height.saturating_sub(9)).clamp(1, 7);
            confirm(
                frame,
                screen,
                merge_paths(host, picker.sandbox.as_deref()),
                picker.files.iter().map(|file| file.source.op),
                picker.suggestions(rows),
                " Enter preview · Esc cancel · ↑↓ select · Tab complete · ← parent · Home clear ",
            );
        }
        Dialog::Copy {
            sandbox,
            preview,
            first,
        } => {
            let host = Line::from(one_line(&preview.request.directory));
            let keys = if !screen.force && !preview.overwrites.is_empty() {
                " F overwrite and copy · e edit Host · ↑↓ scroll · Esc cancel "
            } else {
                " y copy · e edit Host · ↑↓ scroll · Esc cancel "
            };
            confirm(
                frame,
                screen,
                merge_paths(host, sandbox.as_deref()),
                preview.request.files.iter().map(|file| file.source.op),
                copy_targets(preview, *first),
                keys,
            );
        }
        Dialog::Confirm(pending) => confirm(
            frame,
            screen,
            pending_paths(screen, pending),
            pending.changes.iter().map(|change| change.op),
            [],
            " y merge · any other key cancels ",
        ),
        Dialog::Conflicts(pending) => conflicts(frame, screen, pending),
        Dialog::Overlays(selected) => overlays(frame, screen, *selected),
    }
}

fn title(screen: &Screen, width: u16) -> Line<'_> {
    let mut title = Line::default();
    if width >= 48 {
        title.push_span(" SABLE ".cyan().bold());
        title.push_span(" /  ".dark_gray());
    }
    title.push_span(screen.name.as_str().bold());
    title.push_span("  ·  ".dark_gray());
    title.push_span(format!("{} ", screen.paths.label()));
    if screen.force {
        title.push_span("· force ".light_red());
    }
    if screen.lock == Lock::IgnoreBusy {
        title.push_span("· no lock ".light_red());
    }
    if !screen.query.is_empty() {
        title.push_span(format!("· filter: {} ", screen.query.as_str()).cyan());
    }
    title
}

fn counter(screen: &Screen, tree: &PathTree<Entry>) -> Line<'static> {
    let ops: Vec<_> = screen.shown().map(|(_, entry)| entry.change.op).collect();
    let mut text = format!(
        " {} / {}  ·  {}",
        tree.selected() + 1,
        tree.visible_nodes().len(),
        summary(&ops)
    );
    if screen.paths == PathMode::Sandbox && screen.unmounted() > 0 {
        text.push_str(&format!(" · {} not mounted", screen.unmounted()));
    }
    if !screen.merged.is_empty() {
        text.push_str(&format!(" · {} merged", screen.merged.len()));
    }
    text.push(' ');
    Line::from(text)
}

fn empty_message(screen: &Screen) -> String {
    if screen.total() == 0 {
        format!("No changes under {}", one_line(&screen.scope))
    } else if !screen.query.is_empty() {
        format!("No path matches '{}' · Esc clears", screen.query.as_str())
    } else {
        "No change is under a saved overlay · p shows host paths".into()
    }
}

fn status_line(screen: &Screen) -> Line<'_> {
    if screen.prompt {
        return Line::from(vec![
            " / ".cyan().bold(),
            screen.query.as_str().into(),
            "▏".cyan(),
        ]);
    }
    screen.status.as_ref().map(Status::line).unwrap_or_default()
}

/// The full key help when it fits the width, otherwise the short one.
fn keys(screen: &Screen, width: u16) -> &'static str {
    let (wide, narrow) = if screen.prompt {
        (" type to filter  Enter keep  Esc clear", "")
    } else {
        (
            " / filter  p host↔sandbox  o overlays  d diff  m merge here  M merge to…  F force  L lock  r rescan  q quit",
            " / filter  p paths  d diff  m merge  M merge to…  F/L  q quit",
        )
    };
    if narrow.is_empty() || usize::from(width) >= wide.chars().count() {
        wide
    } else {
        narrow
    }
}

fn details(locations: Locations, screen: &Screen) -> Text<'static> {
    let host = locations
        .host
        .as_deref()
        .map_or_else(|| "—".into(), one_line);
    let mut sandbox = vec![" Sandbox  ".cyan().bold()];
    match (screen.mapping(), &locations.sandbox) {
        (Err(error), _) => sandbox.push(format!("unavailable: {error}").red()),
        (Ok(_), None) => sandbox.push("not mounted · no saved overlay shows this path".dark_gray()),
        (Ok(_), Some(path)) => {
            sandbox.push(one_line(path).into());
            if let Some(src) = &locations.overlay {
                sandbox.push(format!("  · overlay of {}", one_line(src)).dark_gray());
            }
        }
    }
    Text::from(vec![
        Line::from(vec![" Host     ".cyan().bold(), host.into()]),
        Line::from(sandbox),
    ])
}

fn op_color(op: Op) -> Color {
    match op {
        Op::Add => Color::LightGreen,
        Op::Modify => Color::LightYellow,
        Op::Delete => Color::LightRed,
        Op::Replace => Color::LightMagenta,
    }
}

fn badge(screen: &Screen, item: Option<&Entry>) -> Text<'static> {
    let Some(entry) = item else {
        return Text::default();
    };
    let letter = entry.change.op.letter().to_string();
    let line = if screen.merged.contains(entry.host()) {
        Line::from(vec!["✓".green(), letter.dark_gray()])
    } else {
        Line::from(letter.fg(op_color(entry.change.op)).bold())
    };
    Text::from(line).right_aligned()
}

fn label(
    screen: &Screen,
    tree: &PathTree<Entry>,
    index: usize,
    node: &Node<Entry>,
    max_guides: usize,
) -> Line<'static> {
    let [guides, arrow] = tui::guides(tree, index, node, max_guides);
    let mut name = one_line(node.path.file_name().map(Path::new).unwrap_or(node.path));
    let name: Span = match node.item {
        None => name.dark_gray(),
        Some(entry) => {
            if entry.change.directory {
                name.push('/');
            }
            if screen.merged.contains(entry.host()) {
                name.dark_gray()
            } else {
                name.fg(op_color(entry.change.op))
            }
        }
    };
    Line::from(vec![guides, arrow, name])
}

/// How many changes of each kind, such as `1 A · 2 M`.
fn summary(ops: &[Op]) -> String {
    [Op::Add, Op::Modify, Op::Delete, Op::Replace]
        .into_iter()
        .filter_map(|op| {
            let count = ops.iter().filter(|other| **other == op).count();
            (count > 0).then(|| format!("{count} {}", op.letter()))
        })
        .collect::<Vec<_>>()
        .join(" · ")
}

/// An in-place merge writes back to the overlay source.
fn pending_paths(screen: &Screen, pending: &Pending) -> [Line<'static>; 2] {
    merge_paths(
        one_line(&pending.filter).into(),
        screen.sandbox_of(&pending.filter).as_deref(),
    )
}

/// Editing the target must not change the displayed sandbox source.
fn merge_paths<'a>(host: Line<'a>, sandbox: Option<&Path>) -> [Line<'a>; 2] {
    let sandbox = match sandbox {
        Some(path) => Span::from(one_line(path)),
        None => "— not under one overlay".dark_gray(),
    };
    let mut target = Line::from("Host     ".cyan().bold());
    target.spans.extend(host.spans);
    [target, Line::from(vec!["Sandbox  ".cyan().bold(), sandbox])]
}

/// The force and lock settings that apply to the merge being confirmed.
fn settings(screen: &Screen) -> Line<'static> {
    let force = if screen.force {
        "force on"
    } else {
        "force off"
    };
    let lock = match screen.lock {
        Lock::IgnoreBusy => "lock ignored",
        Lock::Required => "lock required",
    };
    Line::from(format!("{force} · {lock}")).light_red()
}

/// Both merge actions use the same popup, with inline details for a custom target.
fn confirm<'a>(
    frame: &mut Frame,
    screen: &Screen,
    paths: [Line<'a>; 2],
    ops: impl Iterator<Item = Op>,
    details: impl IntoIterator<Item = Line<'a>>,
    keys: &str,
) {
    let ops: Vec<_> = ops.collect();
    let mut lines = vec![Line::from(format!(
        "Merge {} change(s) into the host?",
        ops.len()
    ))];
    lines.extend(paths);
    lines.push(Line::from(summary(&ops)).dark_gray());
    lines.push(settings(screen));
    lines.extend(details);
    let height = u16::try_from(lines.len() + 4).unwrap_or(u16::MAX);
    tui::dialog(frame, " Merge ".yellow().bold(), lines, keys, [88, height]);
}

/// Show which files will be overwritten before accepting confirmation.
fn copy_targets(preview: &CopyPreview, first: usize) -> Vec<Line<'static>> {
    let mut lines = vec![Line::from(format!(
        "{} overwrite(s) · deletions skipped",
        preview.overwrites.len()
    ))];
    for file in preview.request.files.iter().skip(first).take(10) {
        let path = one_line(&file.relative);
        lines.push(if preview.overwrites.contains(&file.relative) {
            Line::from(format!("overwrite  {path}")).yellow()
        } else {
            Line::from(format!("      add  {path}"))
        });
    }
    lines
}

fn conflicts(frame: &mut Frame, screen: &Screen, pending: &Pending) {
    const SHOWN: usize = 8;
    let mut lines = pending_paths(screen, pending).to_vec();
    lines.push(Line::from(format!(
        "{} host path(s) changed since the sandbox was created or last fully merged. \
         Merging {} change(s) overwrites them:",
        pending.conflicts.len(),
        pending.changes.len(),
    )));
    lines.extend(
        pending
            .conflicts
            .iter()
            .take(SHOWN)
            .map(|path| Line::from(format!("  {}", one_line(path))).red()),
    );
    if pending.conflicts.len() > SHOWN {
        lines.push(
            Line::from(format!("  … and {} more", pending.conflicts.len() - SHOWN)).dark_gray(),
        );
    }
    let height = u16::try_from(lines.len() + 4).unwrap_or(u16::MAX);
    tui::dialog(
        frame,
        " Host changed ".red().bold(),
        lines,
        " F merge anyway · any other key cancels ",
        [88, height],
    );
}

fn overlays(frame: &mut Frame, screen: &Screen, selected: usize) {
    let Ok(mapping) = screen.mapping() else {
        return;
    };
    let mut lines: Vec<Line> = mapping
        .overlays()
        .iter()
        .enumerate()
        .map(|(index, overlay)| {
            let count = screen.count_under(&overlay.src);
            let line = Line::from(vec![
                if index == selected { "▌ " } else { "  " }.cyan(),
                one_line(&overlay.dst).bold(),
                "  →  ".dark_gray(),
                one_line(&overlay.src).into(),
                format!("  · {count} change(s)").dark_gray(),
            ]);
            if index == selected {
                line.bg(Color::Rgb(37, 54, 77))
            } else {
                line
            }
        })
        .collect();
    if lines.is_empty() {
        lines.push(Line::from("No overlay mounts in the saved layout").yellow());
    }
    let unmounted = screen.unmounted();
    if unmounted > 0 {
        lines
            .push(Line::from(format!("  {unmounted} change(s) outside every overlay")).dark_gray());
    }
    lines.insert(0, Line::from("  sandbox  →  host").dark_gray());
    let height = frame
        .area()
        .height
        .saturating_sub(4)
        .min(u16::try_from(lines.len() + 2).unwrap_or(u16::MAX));
    // Keep the selected line on screen in a long list.
    let visible = usize::from(height.saturating_sub(2)).max(1);
    let scroll = (selected + 2).saturating_sub(visible);
    let area = frame
        .area()
        .centered(Constraint::Max(100), Constraint::Length(height));
    frame.render_widget(ratatui::widgets::Clear, area);
    frame.render_widget(
        Paragraph::new(lines)
            .scroll((u16::try_from(scroll).unwrap_or(u16::MAX), 0))
            .block(
                Block::bordered()
                    .title(" Overlay mounts ".cyan().bold())
                    .title_bottom(" ↑↓ move · Enter go · Esc back "),
            ),
        area,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::command::changes_view::screen::tests::{change, screen};
    use ratatui::crossterm::event::KeyCode::*;

    fn render(screen: &Screen, width: u16, height: u16) -> Result<String> {
        let mut table = TableState::default();
        tui::render(width, height, |frame| {
            draw(frame, screen, &mut table);
        })
    }

    #[test]
    fn three_levels_are_open_and_rows_show_their_change() -> Result<()> {
        let screen = screen();
        let text = render(&screen, 120, 16)?;
        assert!(
            text.contains("demo") && text.contains("host paths"),
            "{text}"
        );
        assert!(text.contains("README.md") && text.contains("▸ a"), "{text}");
        assert!(!text.contains("new.rs"), "{text}");
        assert!(text.contains("1 A · 2 M · 1 D"), "{text}");
        assert!(
            text.contains("m merge here") && text.contains("L lock"),
            "{text}"
        );
        // The short help replaces the long one when it does not fit.
        assert!(render(&screen, 80, 16)?.contains("m merge  M merge to…  F/L"));
        Ok(())
    }

    #[test]
    fn merge_to_defaults_to_the_sandbox_directory_and_cancels_without_copying() -> Result<()> {
        let mut screen = screen();
        screen.key(Down, 1);
        screen.key(Down, 1);
        screen.key(Char('M'), 1);
        let text = render(&screen, 100, 18)?;
        assert!(text.contains("Merge 2 change(s) into the host?"), "{text}");
        assert!(text.contains("Host     /work/app▏"), "{text}");
        assert!(text.contains("Sandbox  /work/app"), "{text}");
        assert!(text.contains("force on · lock ignored"), "{text}");
        screen.key(Esc, 1);
        assert!(screen.dialog.is_none());
        screen.key(Char('M'), 1);
        let Step::PreviewCopy(request, sandbox) = screen.key(Enter, 1) else {
            panic!("expected a preview")
        };
        assert_eq!(request.directory, Path::new("/work/app"));
        let paths: Vec<_> = request.files.iter().map(|f| f.relative.as_path()).collect();
        assert_eq!(
            paths,
            [Path::new("a/b/c/new.rs"), Path::new("a/b/c/old.rs")]
        );
        screen.dialog = Some(Dialog::Copy {
            sandbox,
            preview: CopyPreview {
                request,
                overwrites: ["a/b/c/old.rs".into()].into(),
            },
            first: 0,
        });
        let text = render(&screen, 100, 18)?;
        assert!(
            text.contains("Host     /work/app") && text.contains("overwrite  a/b/c/old.rs"),
            "{text}"
        );
        assert!(text.contains("Sandbox  /work/app"), "{text}");
        assert!(
            text.contains("1 overwrite(s) · deletions skipped"),
            "{text}"
        );
        assert!(text.contains("force on · lock ignored"), "{text}");
        assert!(matches!(screen.key(Esc, 1), Step::Stay));
        assert!(screen.dialog.is_none());
        Ok(())
    }

    #[test]
    fn editing_host_keeps_the_sandbox_file_visible_through_confirmation() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let target = tmp.path().join("review");
        std::fs::create_dir(&target)?;
        let mut screen = screen();
        screen.key(Char('F'), 1);
        screen.key(Char('/'), 1);
        screen.paste("new.rs");
        screen.key(Enter, 1);
        screen.key(Char('M'), 1);
        screen.key(Home, 1);
        screen.key(Char('y'), 1);
        screen.key(Enter, 1);
        let text = render(&screen, 100, 18)?;
        assert!(text.contains("expected an absolute path"), "{text}");
        screen.paste(&format!("{}/rev", tmp.path().display()));
        let text = render(&screen, 100, 18)?;
        assert!(text.contains("› review/"), "{text}");
        screen.key(Tab, 1);
        let Step::PreviewCopy(request, sandbox) = screen.key(Enter, 1) else {
            panic!("expected a preview")
        };
        assert_eq!(request.directory, target);
        screen.dialog = Some(Dialog::Copy {
            sandbox,
            preview: CopyPreview {
                request,
                overwrites: ["new.rs".into()].into(),
            },
            first: 0,
        });
        let text = render(&screen, 100, 18)?;
        assert!(text.contains("F overwrite and copy"), "{text}");
        assert!(text.contains("Sandbox  /work/app/a/b/c/new.rs"), "{text}");
        screen.key(Char('e'), 1);
        screen.paste("/tmp/another");
        let text = render(&screen, 100, 18)?;
        assert!(text.contains("Host     /tmp/another▏"), "{text}");
        assert!(text.contains("Sandbox  /work/app/a/b/c/new.rs"), "{text}");
        assert!(!text.contains("F overwrite and copy"), "{text}");
        assert!(matches!(screen.key(Char('y'), 1), Step::Stay));
        assert!(matches!(screen.key(Enter, 1), Step::PreviewCopy(..)));
        Ok(())
    }

    #[test]
    fn details_show_both_paths_and_the_overlay() -> Result<()> {
        let mut screen = screen();
        for _ in 0..3 {
            screen.key(Down, 1);
        }
        let text = render(&screen, 100, 16)?;
        assert!(text.contains("Host     /src/app/README.md"), "{text}");
        assert!(
            text.contains("Sandbox  /work/app/README.md  · overlay of /src/app"),
            "{text}"
        );
        assert!(text.contains("force") && text.contains("no lock"), "{text}");
        screen.key(Char('p'), 1);
        let text = render(&screen, 100, 16)?;
        assert!(
            text.contains("sandbox paths") && text.contains("1 not mounted"),
            "{text}"
        );
        Ok(())
    }

    #[test]
    fn the_filter_prompt_and_dialogs_are_drawn() -> Result<()> {
        let mut screen = screen();
        screen.key(Char('/'), 1);
        screen.paste("zzz");
        let text = render(&screen, 100, 16)?;
        assert!(
            text.contains(" / zzz") && text.contains("No path matches 'zzz'"),
            "{text}"
        );
        screen.key(Esc, 1);
        screen.key(Char('o'), 1);
        let text = render(&screen, 100, 16)?;
        assert!(
            text.contains("/work/app  →  /src/app  · 3 change(s)"),
            "{text}"
        );
        assert!(text.contains("1 change(s) outside every overlay"), "{text}");
        screen.key(Esc, 1);
        screen.ask(Pending {
            filter: "/src/app".into(),
            changes: vec![change(Op::Modify, "/src/app/x")],
            conflicts: vec!["/src/app/x".into()],
        });
        let text = render(&screen, 100, 16)?;
        assert!(
            text.contains("Host changed") && text.contains("F merge anyway"),
            "{text}"
        );
        Ok(())
    }

    #[test]
    fn confirmation_shows_host_and_sandbox_paths_and_settings() -> Result<()> {
        let mut screen = screen();
        let pending = |filter: &str| Pending {
            filter: filter.into(),
            changes: vec![change(Op::Modify, "/src/app/a/x")],
            conflicts: Vec::new(),
        };
        screen.ask(pending("/src/app/a"));
        let text = render(&screen, 100, 20)?;
        assert!(text.contains("Merge 1 change(s) into the host?"), "{text}");
        assert!(text.contains("Host     /src/app/a"), "{text}");
        assert!(text.contains("Sandbox  /work/app/a"), "{text}");
        assert!(text.contains("force on · lock ignored"), "{text}");
        screen.key(Esc, 1);
        screen.key(Char('F'), 1);
        screen.key(Char('L'), 1);
        screen.ask(pending("/"));
        let text = render(&screen, 100, 20)?;
        assert!(text.contains("— not under one overlay"), "{text}");
        assert!(text.contains("force off · lock required"), "{text}");
        Ok(())
    }

    #[test]
    fn merged_changes_are_marked_and_small_screens_are_safe() -> Result<()> {
        let mut screen = screen();
        screen.merged(&Pending {
            filter: "/src/app/README.md".into(),
            changes: vec![change(Op::Delete, "/src/app/README.md")],
            conflicts: Vec::new(),
        });
        let text = render(&screen, 100, 16)?;
        assert!(text.contains("✓D") && text.contains("1 merged"), "{text}");
        render(&screen, 4, 2)?;
        let empty = Screen::new("demo", Path::new("/"), Vec::new(), Err("broken".into()));
        assert!(render(&empty, 60, 12)?.contains("No changes under /"));
        Ok(())
    }

    #[test]
    fn control_characters_in_paths_stay_on_one_line() -> Result<()> {
        let entries = super::super::model::entries(
            vec![change(Op::Add, "/line\nbreak")],
            &Default::default(),
        );
        let screen = Screen::new("demo", Path::new("/"), entries, Err("x".into()));
        assert!(render(&screen, 60, 12)?.contains("line\\nbreak"));
        Ok(())
    }
}
