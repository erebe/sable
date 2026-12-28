//! Terminal plumbing and widgets shared by the interactive browsers.

pub(in crate::command) mod tree;

use anyhow::{Context, Result};
use ratatui::{
    DefaultTerminal, Terminal,
    backend::CrosstermBackend,
    crossterm::{
        event::{
            self, DisableBracketedPaste, EnableBracketedPaste, Event, KeyCode, KeyEventKind,
            KeyModifiers,
        },
        execute,
        terminal::{Clear, ClearType, EnterAlternateScreen, enable_raw_mode},
    },
    style::Stylize,
    text::Span,
};
use std::io;
use tree::{Node, PathTree};

/// Run a browser on the alternate screen and restore the terminal even if
/// initialization, drawing or reading a key fails. Bracketed paste keeps pasted
/// text from triggering shortcuts or confirming a dialog.
pub(in crate::command) fn session<R>(
    run: impl FnOnce(&mut DefaultTerminal) -> Result<R>,
) -> Result<R> {
    let result = ratatui::try_init()
        .context("initializing terminal")
        .and_then(|mut terminal| {
            execute!(io::stdout(), EnableBracketedPaste).context("enabling bracketed paste")?;
            let result = run(&mut terminal);
            let disabled = execute!(io::stdout(), DisableBracketedPaste);
            let value = result?;
            disabled.context("disabling bracketed paste")?;
            Ok(value)
        });
    let restored = ratatui::try_restore();
    let value = result?;
    restored.context("restoring terminal")?;
    Ok(value)
}

/// Hand the terminal to another program until `run` returns, then take it back.
/// Resuming runs even when `run` failed, so the browser never draws on a cooked
/// terminal. The panic hook from the first initialization still restores it.
pub(in crate::command) fn suspend<R>(
    terminal: &mut DefaultTerminal,
    run: impl FnOnce() -> R,
) -> Result<R> {
    execute!(io::stdout(), DisableBracketedPaste).context("suspending terminal")?;
    ratatui::try_restore().context("suspending terminal")?;
    let value = run();
    enable_raw_mode().context("resuming terminal")?;
    execute!(
        io::stdout(),
        EnterAlternateScreen,
        EnableBracketedPaste,
        Clear(ClearType::All)
    )
    .context("resuming terminal")?;
    // A new terminal starts from an empty buffer, so the next draw repaints the whole
    // screen. Terminal::clear would instead query the cursor position, which some
    // terminals answer late or never.
    *terminal = Terminal::new(CrosstermBackend::new(io::stdout())).context("resuming terminal")?;
    Ok(value)
}

/// A terminal event, reduced to what the browsers act on.
pub(in crate::command) enum Input {
    Quit,
    Redraw,
    Key(KeyCode),
    Paste(String),
}

/// Wait for the next event. Ctrl-C quits; other control chords and key releases
/// only redraw.
pub(in crate::command) fn read_input() -> Result<Input> {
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
        Event::Paste(text) => Input::Paste(text),
        _ => Input::Redraw,
    })
}

/// The guide lines and fold arrow before a tree row's name. Distant ancestor
/// guides are dropped first, so that the name stays on screen.
pub(in crate::command) fn guides<T>(
    tree: &PathTree<T>,
    index: usize,
    node: &Node<T>,
    max_guides: usize,
) -> [Span<'static>; 2] {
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
    [guides.concat().dark_gray(), arrow.cyan().bold()]
}

/// Draw on an in-memory terminal and return the screen as text, one line per row.
#[cfg(test)]
pub(in crate::command) fn render(
    width: u16,
    height: u16,
    draw: impl FnOnce(&mut ratatui::Frame),
) -> Result<String> {
    let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(width, height))?;
    terminal.draw(draw)?;
    Ok(terminal
        .backend()
        .buffer()
        .content()
        .chunks(width.into())
        .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n"))
}
