//! Selection, confirmation and key handling for the table, independent of the terminal.

use super::{
    Entry,
    action::{Action, Status},
};
use ratatui::crossterm::event::KeyCode;

/// What the terminal loop does after a key.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Step {
    Stay,
    Quit,
    Refresh,
    Run(Action, String),
}

pub(super) struct Screen {
    pub(super) sandboxes: Vec<Entry>,
    pub(super) selected: usize,
    pub(super) status: Option<Status>,
    /// The sandbox waiting for a delete confirmation.
    pub(super) confirm: Option<String>,
}

impl Screen {
    pub(super) fn new(sandboxes: Vec<Entry>) -> Self {
        Self {
            sandboxes,
            selected: 0,
            status: None,
            confirm: None,
        }
    }

    pub(super) fn current(&self) -> Option<&Entry> {
        self.sandboxes.get(self.selected)
    }

    pub(super) fn key(&mut self, key: KeyCode) -> Step {
        // Only an explicit yes deletes: any other key keeps the sandbox.
        if let Some(name) = self.confirm.take() {
            return match key {
                KeyCode::Char('y' | 'Y') => Step::Run(Action::Delete, name),
                _ => Step::Stay,
            };
        }
        let last = self.sandboxes.len().saturating_sub(1);
        match key {
            KeyCode::Esc | KeyCode::Char('q') => return Step::Quit,
            KeyCode::Char('r') => return Step::Refresh,
            KeyCode::Char('s') => return self.request(Action::Start),
            KeyCode::Char('x') => return self.request(Action::Stop),
            KeyCode::Char('d') => self.confirm = self.current().map(|entry| entry.name.clone()),
            KeyCode::Up | KeyCode::Char('k') => self.selected = self.selected.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => self.selected = (self.selected + 1).min(last),
            KeyCode::Home | KeyCode::Char('g') => self.selected = 0,
            KeyCode::End | KeyCode::Char('G') => self.selected = last,
            _ => (),
        }
        Step::Stay
    }

    fn request(&mut self, action: Action) -> Step {
        let Some(entry) = self.current() else {
            return Step::Stay;
        };
        match action.refusal(&entry.name, entry.state) {
            Some(reason) => {
                self.status = Some(Status::Info(reason));
                Step::Stay
            }
            None => Step::Run(action, entry.name.clone()),
        }
    }

    /// Replace the rows, keeping the selection on the same sandbox while it exists.
    pub(super) fn reload(&mut self, sandboxes: Vec<Entry>) {
        let name = self.current().map(|entry| entry.name.as_str());
        self.selected = name
            .and_then(|name| sandboxes.iter().position(|entry| entry.name == name))
            .unwrap_or(self.selected)
            .min(sandboxes.len().saturating_sub(1));
        self.sandboxes = sandboxes;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::command::list::{State, tests::entries};

    #[test]
    fn delete_runs_only_after_an_explicit_yes() {
        let mut screen = Screen::new(entries(&[("demo", State::Stopped)]));
        for cancel in [KeyCode::Char('n'), KeyCode::Esc, KeyCode::Enter] {
            assert_eq!(screen.key(KeyCode::Char('d')), Step::Stay);
            assert_eq!(screen.confirm.as_deref(), Some("demo"));
            assert_eq!(screen.key(cancel), Step::Stay, "{cancel:?}");
            assert_eq!(screen.confirm, None);
        }
        screen.key(KeyCode::Char('d'));
        assert_eq!(
            screen.key(KeyCode::Char('y')),
            Step::Run(Action::Delete, "demo".into())
        );
    }

    #[test]
    fn refused_actions_explain_themselves_and_allowed_ones_run() {
        let mut screen = Screen::new(entries(&[
            ("box", State::Running),
            ("srv", State::Detached),
        ]));
        assert_eq!(screen.key(KeyCode::Char('x')), Step::Stay);
        assert_eq!(
            screen.status,
            Some(Status::Info("box runs in a terminal, stop it there".into()))
        );
        screen.key(KeyCode::Down);
        assert_eq!(
            screen.key(KeyCode::Char('x')),
            Step::Run(Action::Stop, "srv".into())
        );
        assert_eq!(screen.key(KeyCode::Char('s')), Step::Stay);
    }

    #[test]
    fn selection_stays_in_bounds_and_follows_the_sandbox_across_reloads() {
        let mut screen = Screen::new(Vec::new());
        assert_eq!(screen.key(KeyCode::Down), Step::Stay);
        assert_eq!(screen.key(KeyCode::Char('d')), Step::Stay);
        assert_eq!(screen.confirm, None);
        assert_eq!(screen.key(KeyCode::Char('s')), Step::Stay);

        screen.reload(entries(&[("a", State::Stopped), ("b", State::Stopped)]));
        screen.key(KeyCode::End);
        screen.key(KeyCode::Down);
        assert_eq!(screen.current().map(|e| e.name.as_str()), Some("b"));
        screen.reload(entries(&[
            ("0", State::Stopped),
            ("a", State::Stopped),
            ("b", State::Running),
        ]));
        assert_eq!(screen.selected, 2);
        screen.reload(entries(&[("a", State::Stopped)]));
        assert_eq!(screen.selected, 0);
        assert_eq!(screen.key(KeyCode::Char('q')), Step::Quit);
    }
}
