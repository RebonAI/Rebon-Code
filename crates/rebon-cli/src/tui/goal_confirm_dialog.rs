use rebon_dialog::model::{
    DialogAction, DialogKey, DialogModel, DialogOutcome, KeyPress, ListAccent, ListRow, ListView,
    ViewSpec,
};
use rebon_width::truncate_to_ellipsis;

pub const DIALOG_ID: &str = "goal-confirm";
pub const ACTION_REPLACE: &str = "replace";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GoalConfirmDialogState {
    pub prompt: String,
    pub max_sessions: Option<u32>,
    pub selected: GoalConfirmSelection,
    viewport_cols: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GoalConfirmSelection {
    Replace,
    Cancel,
}

impl GoalConfirmDialogState {
    pub fn new(prompt: String, max_sessions: Option<u32>) -> Self {
        Self {
            prompt,
            max_sessions,
            selected: GoalConfirmSelection::Replace,
            viewport_cols: 80,
        }
    }
}

impl DialogModel for GoalConfirmDialogState {
    rebon_dialog::dialog_plumbing!();

    fn id(&self) -> &'static str {
        DIALOG_ID
    }

    fn note_viewport(&mut self, _rows: u16, cols: u16) {
        if cols > 0 {
            self.viewport_cols = cols;
        }
    }

    fn on_key(&mut self, press: KeyPress) -> DialogOutcome {
        match press.key {
            DialogKey::Up
            | DialogKey::Down
            | DialogKey::Left
            | DialogKey::Right
            | DialogKey::Tab
            | DialogKey::BackTab => {
                self.selected = match self.selected {
                    GoalConfirmSelection::Replace => GoalConfirmSelection::Cancel,
                    GoalConfirmSelection::Cancel => GoalConfirmSelection::Replace,
                };
                DialogOutcome::None
            }
            DialogKey::Enter => match self.selected {
                GoalConfirmSelection::Replace => DialogOutcome::Action(DialogAction::closing_many(
                    DIALOG_ID,
                    ACTION_REPLACE,
                    vec![
                        self.prompt.clone(),
                        self.max_sessions
                            .map(|value| value.to_string())
                            .unwrap_or_default(),
                    ],
                )),
                GoalConfirmSelection::Cancel => DialogOutcome::Close,
            },
            DialogKey::Escape => DialogOutcome::Close,
            _ => DialogOutcome::None,
        }
    }

    fn view(&self) -> ViewSpec {
        let prompt =
            truncate_to_ellipsis(&self.prompt, self.viewport_cols.saturating_sub(14) as usize);
        ViewSpec::List(ListView {
            title: " Replace goal? ".into(),
            header: vec![
                "A completed or archived goal already exists in this session.".into(),
                String::new(),
                format!("New goal: {prompt}"),
                String::new(),
            ],
            rows: vec![
                ListRow {
                    label: "Replace goal".into(),
                    ..ListRow::default()
                },
                ListRow {
                    label: "Cancel".into(),
                    ..ListRow::default()
                },
            ],
            selected: match self.selected {
                GoalConfirmSelection::Replace => 0,
                GoalConfirmSelection::Cancel => 1,
            },
            footer: vec!["Enter confirm · ↑/↓ choose · Esc cancel".into()],
            max_visible: None,
            accent: ListAccent::Success,
            detail_follows_selection: false,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enter_confirms_selected_replace() {
        let mut dialog = GoalConfirmDialogState::new("ship it".into(), Some(3));
        let outcome = dialog.on_key(DialogKey::Enter.into());
        assert_eq!(
            outcome,
            DialogOutcome::Action(DialogAction::closing_many(
                DIALOG_ID,
                ACTION_REPLACE,
                vec!["ship it".into(), "3".into()],
            ))
        );
    }

    #[test]
    fn arrows_toggle_to_cancel() {
        let mut dialog = GoalConfirmDialogState::new("ship it".into(), None);
        dialog.on_key(DialogKey::Down.into());
        assert_eq!(dialog.selected, GoalConfirmSelection::Cancel);
        assert_eq!(dialog.on_key(DialogKey::Enter.into()), DialogOutcome::Close);
    }
}
