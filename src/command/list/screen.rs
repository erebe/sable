//! Selection, confirmation and key handling for the table, independent of the terminal.

use super::{
    Entry,
    action::{Action, View},
};
use crate::command::tui::Status;
use ratatui::crossterm::event::KeyCode;

/// What the terminal loop does after a key.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Step {
    Stay,
    Quit,
    Run(Action, String),
    /// Open a view of the named sandbox.
    Open(View, String),
}

/// An action waiting for the user to confirm it.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Confirm {
    pub(super) action: Action,
    pub(super) name: String,
    pub(super) question: String,
}

pub(super) struct Screen {
    pub(super) sandboxes: Vec<Entry>,
    pub(super) selected: usize,
    pub(super) status: Option<Status>,
    pub(super) confirm: Option<Confirm>,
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
        // Only an explicit yes runs the action: any other key leaves the sandbox alone.
        if let Some(confirm) = self.confirm.take() {
            return match key {
                KeyCode::Char('y' | 'Y') => Step::Run(confirm.action, confirm.name),
                _ => Step::Stay,
            };
        }
        let last = self.sandboxes.len().saturating_sub(1);
        match key {
            KeyCode::Esc | KeyCode::Char('q') => return Step::Quit,
            KeyCode::Char('r') => return self.request(Action::Restart),
            KeyCode::Char('s') => return self.request(Action::Start),
            KeyCode::Char('x') => return self.request(Action::Stop),
            KeyCode::Char('d') => return self.request(Action::Delete),
            KeyCode::Char('l') => return self.open(View::Layout),
            KeyCode::Char('D') => return self.open(View::Diff),
            KeyCode::Up | KeyCode::Char('k') => self.selected = self.selected.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => self.selected = (self.selected + 1).min(last),
            KeyCode::Home | KeyCode::Char('g') => self.selected = 0,
            KeyCode::End | KeyCode::Char('G') => self.selected = last,
            _ => (),
        }
        Step::Stay
    }

    /// Layout edits are allowed while a sandbox runs and a diff takes no lock, so any
    /// state can open them.
    fn open(&self, view: View) -> Step {
        self.current()
            .map_or(Step::Stay, |entry| Step::Open(view, entry.name.clone()))
    }

    fn request(&mut self, action: Action) -> Step {
        let Some(entry) = self.current() else {
            return Step::Stay;
        };
        if let Some(reason) = action.refusal(&entry.name, entry.state) {
            self.status = Some(Status::Info(reason));
            return Step::Stay;
        }
        let name = entry.name.clone();
        match action.confirmation(&name, entry.state) {
            Some(question) => {
                self.confirm = Some(Confirm {
                    action,
                    name,
                    question,
                });
                Step::Stay
            }
            None => Step::Run(action, name),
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
    fn stop_and_delete_run_only_after_an_explicit_yes() {
        let mut screen = Screen::new(entries(&[("demo", State::Detached)]));
        for (key, action) in [('x', Action::Stop), ('d', Action::Delete)] {
            for cancel in [KeyCode::Char('n'), KeyCode::Esc, KeyCode::Enter] {
                assert_eq!(screen.key(KeyCode::Char(key)), Step::Stay);
                let pending = screen.confirm.as_ref().expect("a pending confirmation");
                assert_eq!((pending.action, pending.name.as_str()), (action, "demo"));
                assert_eq!(screen.key(cancel), Step::Stay, "{cancel:?}");
                assert_eq!(screen.confirm, None);
            }
            screen.key(KeyCode::Char(key));
            assert_eq!(
                screen.key(KeyCode::Char('y')),
                Step::Run(action, "demo".into())
            );
        }
    }

    #[test]
    fn refused_actions_explain_themselves_and_allowed_ones_run() {
        let mut screen = Screen::new(entries(&[("box", State::Stopped), ("srv", State::Running)]));
        assert_eq!(screen.key(KeyCode::Char('x')), Step::Stay);
        assert_eq!(screen.confirm, None);
        assert_eq!(
            screen.status,
            Some(Status::Info("box is not running".into()))
        );
        screen.key(KeyCode::Down);
        assert_eq!(screen.key(KeyCode::Char('s')), Step::Stay);
        assert_eq!(screen.confirm, None);
        // A launch in a terminal can be stopped from the table too.
        screen.key(KeyCode::Char('x'));
        assert_eq!(
            screen.key(KeyCode::Char('y')),
            Step::Run(Action::Stop, "srv".into())
        );
    }

    #[test]
    fn restart_needs_a_running_sandbox_and_a_confirmation() {
        let mut screen = Screen::new(entries(&[("box", State::Stopped), ("srv", State::Running)]));
        assert_eq!(screen.key(KeyCode::Char('r')), Step::Stay);
        assert_eq!(screen.confirm, None);
        assert_eq!(
            screen.status,
            Some(Status::Info("box is not running · s starts it".into()))
        );
        screen.key(KeyCode::Down);
        assert_eq!(screen.key(KeyCode::Char('r')), Step::Stay);
        assert_eq!(
            screen.key(KeyCode::Char('y')),
            Step::Run(Action::Restart, "srv".into())
        );
    }

    #[test]
    fn layout_and_diff_open_for_the_selected_sandbox_in_any_state() {
        let mut screen = Screen::new(Vec::new());
        assert_eq!(screen.key(KeyCode::Char('l')), Step::Stay);
        assert_eq!(screen.key(KeyCode::Char('D')), Step::Stay);
        screen.reload(entries(&[
            ("box", State::Stopped),
            ("srv", State::Detached),
        ]));
        assert_eq!(
            screen.key(KeyCode::Char('l')),
            Step::Open(View::Layout, "box".into())
        );
        screen.key(KeyCode::Down);
        assert_eq!(
            screen.key(KeyCode::Char('l')),
            Step::Open(View::Layout, "srv".into())
        );
        assert_eq!(
            screen.key(KeyCode::Char('D')),
            Step::Open(View::Diff, "srv".into())
        );
        assert_eq!(screen.confirm, None);
    }

    #[test]
    fn start_runs_without_confirmation() {
        let mut screen = Screen::new(entries(&[("demo", State::Stopped)]));
        assert_eq!(
            screen.key(KeyCode::Char('s')),
            Step::Run(Action::Start, "demo".into())
        );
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
