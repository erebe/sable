//! Draw the sandbox table and run the selected actions until the user quits.

use super::{
    Entry, State,
    action::{self, Status},
    load,
    screen::{Confirm, Screen, Step},
};
use crate::store::Store;
use anyhow::{Context, Result};
use ratatui::{
    DefaultTerminal, Frame, Terminal,
    backend::CrosstermBackend,
    crossterm::{
        event::{self, Event, KeyCode, KeyEventKind, KeyModifiers},
        execute,
        terminal::{Clear, ClearType, EnterAlternateScreen, enable_raw_mode},
    },
    layout::{Constraint, Layout},
    style::{Color, Style, Stylize},
    text::{Line, Span},
    widgets::{
        Block, BorderType, Clear as ClearWidget, Padding, Paragraph, Row, Table, TableState, Wrap,
    },
};
use std::{io, path::Path};

const KEYS: &str = " s start  x stop  r restart  d delete  l layout  ↑↓ move  q quit";

/// Restore the terminal even if initialization, drawing or reading a key fails.
pub(super) fn browse(store: &Store) -> Result<()> {
    // Load first, so a broken store reports its error on a normal screen.
    let screen = Screen::new(load(store)?);
    let result = ratatui::try_init()
        .context("initializing terminal")
        .and_then(|mut terminal| run(&mut terminal, store, screen));
    let restored = ratatui::try_restore();
    result.context("browsing sandboxes")?;
    restored.context("restoring terminal")
}

fn run(terminal: &mut DefaultTerminal, store: &Store, mut screen: Screen) -> Result<()> {
    let mut table = TableState::default();
    loop {
        terminal.draw(|frame| draw(frame, store.root(), &screen, &mut table))?;
        let key = match read_input()? {
            Input::Quit => return Ok(()),
            Input::Redraw => continue,
            Input::Key(key) => key,
        };
        match screen.key(key) {
            Step::Stay => (),
            Step::Quit => return Ok(()),
            Step::Run(action, name) => {
                // Actions block until sbl exits, which can take a while for a stop.
                screen.status = Some(Status::Info(action.progress(&name)));
                terminal.draw(|frame| draw(frame, store.root(), &screen, &mut table))?;
                screen.status = Some(action.run(store, &name));
                refresh(store, &mut screen);
            }
            Step::Layout(name) => {
                screen.status = open_layout(terminal, store, &name)?;
                refresh(store, &mut screen);
            }
        }
    }
}

/// Hand the terminal to 'sbl layout view' until the user quits it, then take it back.
/// Resuming runs even when the view failed, so the table never draws on a cooked
/// terminal. The panic hook from the first initialization still restores it.
fn open_layout(
    terminal: &mut DefaultTerminal,
    store: &Store,
    name: &str,
) -> Result<Option<Status>> {
    ratatui::try_restore().context("suspending terminal")?;
    let status = action::layout(store, name);
    enable_raw_mode().context("resuming terminal")?;
    execute!(io::stdout(), EnterAlternateScreen, Clear(ClearType::All))
        .context("resuming terminal")?;
    // A new terminal starts from an empty buffer, so the next draw repaints the whole
    // table. Terminal::clear would instead query the cursor position, which some
    // terminals answer late or never.
    *terminal = Terminal::new(CrosstermBackend::new(io::stdout())).context("resuming terminal")?;
    Ok(status)
}

/// Keep the previous rows when the store cannot be read, and say why.
fn refresh(store: &Store, screen: &mut Screen) {
    match load(store) {
        Ok(sandboxes) => screen.reload(sandboxes),
        Err(error) => screen.status = Some(Status::Error(format!("{error:#}"))),
    }
}

enum Input {
    Quit,
    Redraw,
    Key(KeyCode),
}

fn read_input() -> Result<Input> {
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
        _ => Input::Redraw,
    })
}

fn draw(frame: &mut Frame, root: &Path, screen: &Screen, table: &mut TableState) {
    let area = frame.area();
    let [body, status, help] = Layout::vertical([
        Constraint::Min(3),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .areas(area);
    let mut title = Line::default();
    if area.width >= 48 {
        title.push_span(" SABLE ".cyan().bold());
        title.push_span(" /  ".dark_gray());
    }
    title.push_span(format!("{} ", root.display()).bold());
    let mut block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().dark_gray())
        .padding(Padding::horizontal(1))
        .title(title);
    frame.render_widget(Line::from(KEYS).cyan(), help);
    if let Some(message) = &screen.status {
        frame.render_widget(status_line(message), status);
    }
    if screen.sandboxes.is_empty() {
        frame.render_widget(
            Paragraph::new("No sandboxes · create one with 'sbl NAME'")
                .centered()
                .block(block),
            body,
        );
    } else {
        let running = screen
            .sandboxes
            .iter()
            .filter(|entry| matches!(entry.state, State::Running | State::Detached))
            .count();
        block = block.title_bottom(
            Line::from(format!(
                " {} / {}  ·  {running} running ",
                screen.selected + 1,
                screen.sandboxes.len()
            ))
            .right_aligned(),
        );
        table.select(Some(screen.selected));
        let sandboxes = sandbox_table(&screen.sandboxes, body.width).block(block);
        frame.render_stateful_widget(sandboxes, body, table);
    }
    if let Some(pending) = &screen.confirm {
        confirm(frame, pending);
    }
}

fn sandbox_table(sandboxes: &[Entry], width: u16) -> Table<'_> {
    let longest = sandboxes
        .iter()
        .map(|entry| entry.name.chars().count())
        .max()
        .unwrap_or_default();
    let name_width = u16::try_from(longest)
        .unwrap_or(u16::MAX)
        .clamp(4, (width / 2).max(4));
    let header = Row::new(["STATE", "NAME", "DESCRIPTION"])
        .dark_gray()
        .bold();
    // Descriptions are not stored yet, so the column stays empty.
    let rows = sandboxes.iter().map(|entry| {
        Row::new([
            state_cell(entry.state),
            Line::from(entry.name.as_str()),
            Line::default(),
        ])
    });
    Table::new(
        rows,
        [
            Constraint::Length(10),
            Constraint::Length(name_width),
            Constraint::Fill(1),
        ],
    )
    .header(header)
    .column_spacing(2)
    .highlight_symbol("▌ ")
    .row_highlight_style(Style::new().white().bg(Color::Rgb(37, 54, 77)).bold())
}

fn state_cell(state: State) -> Line<'static> {
    let (symbol, style) = match state {
        State::Stopped => ("○ ", Style::new().dark_gray()),
        State::Running => ("● ", Style::new().green()),
        State::Detached => ("● ", Style::new().cyan()),
        State::Stopping => ("◐ ", Style::new().yellow()),
        State::Busy => ("● ", Style::new().red()),
    };
    Line::from(vec![Span::raw(symbol), Span::raw(state.label())]).style(style)
}

fn status_line(status: &Status) -> Line<'_> {
    match status {
        Status::Info(message) => Line::from(format!(" {message}")).yellow(),
        Status::Error(message) => Line::from(format!(" {message}")).red(),
    }
}

fn confirm(frame: &mut Frame, pending: &Confirm) {
    let area = frame
        .area()
        .centered(Constraint::Max(64), Constraint::Max(5));
    let block = Block::bordered()
        .title(" Confirm ".red().bold())
        .title_bottom(" y yes · any other key cancels ");
    frame.render_widget(ClearWidget, area);
    frame.render_widget(
        Paragraph::new(pending.question.as_str())
            .block(block)
            .wrap(Wrap { trim: false }),
        area,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::command::list::tests::entries;
    use ratatui::{Terminal, backend::TestBackend};

    fn render(screen: &Screen, width: u16, height: u16) -> Result<String> {
        let mut terminal = Terminal::new(TestBackend::new(width, height))?;
        let mut table = TableState::default();
        terminal.draw(|frame| draw(frame, Path::new("/workspaces"), screen, &mut table))?;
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
    fn each_row_shows_the_state_before_the_name() -> Result<()> {
        let mut screen = Screen::new(entries(&[
            ("box", State::Running),
            ("demo", State::Stopped),
            ("srv", State::Detached),
        ]));
        screen.key(KeyCode::Down);
        let text = render(&screen, 80, 10)?;
        for header in ["STATE", "NAME", "DESCRIPTION", "/workspaces"] {
            assert!(text.contains(header), "{header}\n{text}");
        }
        for row in ["● running   box", "○ stopped   demo", "● detached  srv"] {
            assert!(text.contains(row), "{row}\n{text}");
        }
        assert!(text.contains("2 / 3  ·  2 running"), "{text}");
        Ok(())
    }

    #[test]
    fn status_and_confirmation_name_the_sandbox() -> Result<()> {
        let mut screen = Screen::new(entries(&[("demo", State::Stopped)]));
        screen.status = Some(Status::Error("Error: sandbox demo is busy".into()));
        screen.key(KeyCode::Char('d'));
        let text = render(&screen, 80, 12)?;
        assert!(text.contains("Error: sandbox demo is busy"), "{text}");
        assert!(
            text.contains("Delete demo and all its saved changes?"),
            "{text}"
        );
        Ok(())
    }

    #[test]
    fn empty_and_small_screens_are_safe() -> Result<()> {
        let empty = Screen::new(Vec::new());
        assert!(render(&empty, 60, 8)?.contains("No sandboxes"));
        let long = "a-very-long-sandbox-name-that-does-not-fit";
        let mut screen = Screen::new(entries(&[(long, State::Detached)]));
        let narrow = render(&screen, 32, 8)?;
        assert!(narrow.contains("detached"), "{narrow}");
        screen.key(KeyCode::Char('d'));
        render(&screen, 4, 2)?;
        render(&empty, 1, 1)?;
        Ok(())
    }
}
