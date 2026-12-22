//! Session-only mount type selection, shared by all three sources.

use crate::command::layout::mount_table::Kind;
use ratatui::{
    Frame,
    crossterm::event::KeyCode,
    layout::Constraint,
    style::{Style, Stylize},
    text::Line,
    widgets::{Block, Clear, List, ListState},
};

const KINDS: [Kind; 8] = [
    Kind::Tmpfs,
    Kind::Overlay,
    Kind::Bind,
    Kind::RoBind,
    Kind::OptionalRoBind,
    Kind::File,
    Kind::Symlink,
    Kind::Directory,
];

/// Membership is based on the resolved operation, not the CLI's shorter list.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Types([bool; KINDS.len()]);

impl Types {
    /// No type restriction when opening the browser.
    pub(super) const ALL: Self = Self([true; KINDS.len()]);

    /// Whether a row is eligible before grouping paths into branches.
    pub(super) fn includes(self, kind: Kind) -> bool {
        self.0[kind as usize]
    }

    /// Number of checked types, independent of how many mounts match.
    pub(super) fn count(self) -> usize {
        self.0.iter().filter(|&&checked| checked).count()
    }
}

/// Edit a copy so cancelling never changes the active selection.
pub(super) struct Picker {
    pub types: Types,
    cursor: usize,
}

impl Picker {
    /// Start with the types currently displayed.
    pub(super) fn new(types: Types) -> Self {
        Self { types, cursor: 0 }
    }

    /// Move or toggle checkboxes without submitting the dialog.
    pub(super) fn input(&mut self, key: KeyCode) {
        use KeyCode::*;
        match key {
            Up | Char('k') => self.cursor = self.cursor.saturating_sub(1),
            Down | Char('j') => self.cursor = (self.cursor + 1).min(KINDS.len() - 1),
            Home | Char('g') => self.cursor = 0,
            End | Char('G') => self.cursor = KINDS.len() - 1,
            Char(' ') => self.types.0[KINDS[self.cursor] as usize] ^= true,
            Char('a') => {
                let select_all = self.types != Types::ALL;
                self.types.0.fill(select_all);
            }
            _ => (),
        }
    }

    /// Keep the highlighted option on screen even in a short terminal.
    pub(super) fn draw(&self, frame: &mut Frame) {
        let area = frame
            .area()
            .centered(Constraint::Max(56), Constraint::Max(KINDS.len() as u16 + 2));
        let hint = if area.width >= 47 {
            " Space toggle · a all/none · Enter apply · Esc "
        } else {
            " Space · a all/none · Enter · Esc "
        };
        let block = Block::bordered()
            .title(" Filter mount types ".cyan().bold())
            .title_bottom(hint);
        let items = KINDS.map(|kind| {
            let check = if self.types.includes(kind) {
                "[x] ".green()
            } else {
                "[ ] ".dark_gray()
            };
            Line::from(vec![check, kind.label().into()])
        });
        let list = List::new(items)
            .block(block)
            .highlight_symbol("› ")
            .highlight_style(Style::new().bold().reversed());
        let mut state = ListState::default().with_selected(Some(self.cursor));
        frame.render_widget(Clear, area);
        frame.render_stateful_widget(list, area, &mut state);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use KeyCode::*;

    #[test]
    fn multiple_types_can_be_selected_and_reset() {
        let mut picker = Picker::new(Types::ALL);
        picker.input(Char('a'));
        assert_eq!(picker.types.count(), 0);
        for key in [Char(' '), Down, Char(' '), End, Char(' ')] {
            picker.input(key);
        }
        assert_eq!(picker.types.count(), 3);
        assert!(picker.types.includes(Kind::Tmpfs));
        assert!(picker.types.includes(Kind::Overlay));
        assert!(picker.types.includes(Kind::Directory));
        let mut reopened = Picker::new(picker.types);
        reopened.input(Char('a'));
        assert!(reopened.types == Types::ALL);
        assert_eq!(picker.types.count(), 3);
    }
}
