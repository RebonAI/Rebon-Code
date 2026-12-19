use rebon_dialog::model::{
    DialogAction, DialogKey, DialogModel, DialogOutcome, KeyPress, PanelPane, PanelRow, PanelView,
    RowTone, TextSpan, ViewSpec,
};
use rebon_picker::message_selector::{
    build_restore_code_confirmation, build_restore_options, first_visible_index, handle_escape,
    handle_restore_option, handle_select_current, is_summarize_option,
    project_user_message_display, restore_option_conversation_text, DiffStats,
    MessageSelectorAction, MessageSelectorScreen, MessageSelectorState, RestoreCodeConfirmation,
    RestoreOption, UserMessageDisplay,
};

use crate::tui::dialog_support::truncate_to_width;

pub const DIALOG_ID: &str = "rewind";
pub const ACTION_RESTORE: &str = "restore";

const TITLE: &str = "Rewind";
const INCLUDE_SUMMARIZE_UP_TO: bool =
    rebon_picker::message_selector::INCLUDE_SUMMARIZE_UP_TO_FOR_ANT;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RewindMessageOption {
    pub label: String,
    pub raw_text: String,
    pub diff_stats: Option<DiffStats>,
    pub file_restore: rebon_session::FileRestoreCapability,
}

#[derive(Debug, Clone)]
pub struct RewindDialogState {
    pub selector: MessageSelectorState,
    pub options: Vec<RewindMessageOption>,
    pub selected_message_index: usize,
    pub selected_restore_index: usize,
    pub summarize_from_feedback: String,
    pub summarize_up_to_feedback: String,
    pub restore_options: Vec<RestoreOption>,
    viewport_rows: u16,
    viewport_cols: u16,
}

impl RewindDialogState {
    pub fn open(options: Vec<RewindMessageOption>) -> Self {
        let total_options = options.len().max(1);
        let mut this = Self {
            selector: MessageSelectorState::new(total_options, false),
            options,
            selected_message_index: total_options.saturating_sub(1),
            selected_restore_index: 0,
            summarize_from_feedback: String::new(),
            summarize_up_to_feedback: String::new(),
            restore_options: Vec::new(),
            viewport_rows: 16,
            viewport_cols: 80,
        };
        this.sync_restore_options();
        this
    }

    pub fn selected_diff_stats(&self) -> Option<&DiffStats> {
        self.options
            .get(self.selected_message_index)
            .and_then(|option| option.diff_stats.as_ref())
    }

    fn sync_restore_options(&mut self) {
        let can_restore_code =
            self.options
                .get(self.selected_message_index)
                .is_some_and(|option| {
                    matches!(
                        option.file_restore,
                        rebon_session::FileRestoreCapability::Clean(_)
                    )
                });
        self.restore_options = build_restore_options(can_restore_code, INCLUDE_SUMMARIZE_UP_TO);
        if self.selected_restore_index >= self.restore_options.len() {
            self.selected_restore_index = 0;
        }
    }

    fn restore_outcome(
        selected_index: usize,
        option: RestoreOption,
        feedback: Option<String>,
    ) -> DialogOutcome {
        let mut values = vec![
            selected_index.to_string(),
            encode_restore_option(option).to_string(),
        ];
        if let Some(feedback) = feedback {
            values.push(feedback);
        }
        DialogOutcome::Action(DialogAction::closing_many(
            DIALOG_ID,
            ACTION_RESTORE,
            values,
        ))
    }

    fn handle_pick_list_key(&mut self, key: DialogKey) -> DialogOutcome {
        match key {
            DialogKey::Escape => match handle_escape(&self.selector) {
                MessageSelectorAction::Close => DialogOutcome::Close,
                _ => DialogOutcome::None,
            },
            DialogKey::Up => {
                self.selector.move_up();
                self.selected_message_index = self.selector.selected_index;
                self.sync_restore_options();
                DialogOutcome::None
            }
            DialogKey::Down => {
                self.selector.move_down();
                self.selected_message_index = self.selector.selected_index;
                self.sync_restore_options();
                DialogOutcome::None
            }
            DialogKey::Home => {
                self.selector.jump_to_top();
                self.selected_message_index = self.selector.selected_index;
                self.sync_restore_options();
                DialogOutcome::None
            }
            DialogKey::End => {
                self.selector.jump_to_bottom();
                self.selected_message_index = self.selector.selected_index;
                self.sync_restore_options();
                DialogOutcome::None
            }
            DialogKey::Enter => match handle_select_current(self.selector.selected_index, true) {
                MessageSelectorAction::OpenConfirm { message_index } => {
                    self.selected_message_index = message_index;
                    self.selector.selected_index = message_index;
                    self.selector.screen = MessageSelectorScreen::Confirm;
                    self.sync_restore_options();
                    self.selected_restore_index = 0;
                    DialogOutcome::None
                }
                MessageSelectorAction::Restore { option, feedback } => {
                    Self::restore_outcome(self.selector.selected_index, option, feedback)
                }
                _ => DialogOutcome::None,
            },
            _ => DialogOutcome::None,
        }
    }

    fn handle_confirm_key(&mut self, key: DialogKey) -> DialogOutcome {
        match key {
            DialogKey::Escape => match handle_escape(&self.selector) {
                MessageSelectorAction::DismissConfirm => {
                    self.selector.screen = MessageSelectorScreen::PickList;
                    DialogOutcome::None
                }
                MessageSelectorAction::Close => DialogOutcome::Close,
                _ => DialogOutcome::None,
            },
            DialogKey::Up => {
                self.selected_restore_index = self.selected_restore_index.saturating_sub(1);
                DialogOutcome::None
            }
            DialogKey::Down => {
                if self.selected_restore_index + 1 < self.restore_options.len() {
                    self.selected_restore_index += 1;
                }
                DialogOutcome::None
            }
            DialogKey::Enter => {
                let Some(option) = self
                    .restore_options
                    .get(self.selected_restore_index)
                    .copied()
                else {
                    return DialogOutcome::None;
                };
                match handle_restore_option(
                    option,
                    &self.summarize_from_feedback,
                    &self.summarize_up_to_feedback,
                ) {
                    MessageSelectorAction::DismissConfirm => {
                        self.selector.screen = MessageSelectorScreen::PickList;
                        DialogOutcome::None
                    }
                    MessageSelectorAction::Restore { option, feedback } => {
                        Self::restore_outcome(self.selected_message_index, option, feedback)
                    }
                    _ => DialogOutcome::None,
                }
            }
            DialogKey::Char {
                value: ch,
                plain: true,
            } => {
                if let Some(option) = self
                    .restore_options
                    .get(self.selected_restore_index)
                    .copied()
                {
                    if is_summarize_option(option) {
                        match option {
                            RestoreOption::Summarize => self.summarize_from_feedback.push(ch),
                            RestoreOption::SummarizeUpTo => self.summarize_up_to_feedback.push(ch),
                            _ => {}
                        }
                    }
                }
                DialogOutcome::None
            }
            DialogKey::Backspace => {
                if let Some(option) = self
                    .restore_options
                    .get(self.selected_restore_index)
                    .copied()
                {
                    match option {
                        RestoreOption::Summarize => {
                            self.summarize_from_feedback.pop();
                        }
                        RestoreOption::SummarizeUpTo => {
                            self.summarize_up_to_feedback.pop();
                        }
                        _ => {}
                    }
                }
                DialogOutcome::None
            }
            _ => DialogOutcome::None,
        }
    }

    fn pick_list_view(&self) -> PanelView {
        let mut rows = Vec::new();
        let inner_width = self.viewport_cols.saturating_sub(4) as usize;
        if !self.options.is_empty() {
            let first = first_visible_index(self.selected_message_index, self.options.len());
            let max_rows = self.viewport_rows.saturating_sub(2).max(1) as usize;
            for (idx, option) in self
                .options
                .iter()
                .enumerate()
                .skip(first)
                .take(max_rows)
            {
                let is_focused = idx == self.selected_message_index;
                let tone = if is_focused {
                    RowTone::Focus
                } else {
                    RowTone::Normal
                };
                let prefix = if is_focused { "> " } else { "  " };
                rows.push(PanelRow::spans(vec![
                    TextSpan::new(prefix, tone),
                    TextSpan::new(truncate_to_width(&option.label, inner_width), tone),
                ]));
            }
        }
        PanelView {
            title: format!(" {TITLE} "),
            body: PanelPane {
                rows,
                empty_text: Some("No messages available to rewind.".into()),
                ..PanelPane::default()
            },
            footer: vec![
                TextSpan::new(" Enter ", RowTone::Focus),
                TextSpan::dim("choose"),
                TextSpan::new(" · Esc ", RowTone::Focus),
                TextSpan::dim("close"),
            ],
            ..PanelView::default()
        }
    }

    fn confirm_view(&self) -> PanelView {
        let selected_message = self
            .options
            .get(self.selected_message_index)
            .map(|option| option.label.as_str())
            .unwrap_or("Current prompt");
        let mut rows = vec![
            PanelRow::spans(vec![
                TextSpan::dim("Selected: "),
                TextSpan::normal(selected_message),
            ]),
            PanelRow::blank(),
        ];

        for (idx, option) in self.restore_options.iter().enumerate() {
            let is_focused = idx == self.selected_restore_index;
            let tone = if is_focused {
                RowTone::Focus
            } else {
                RowTone::Normal
            };
            let prefix = if is_focused { "> " } else { "  " };
            rows.push(PanelRow::spans(vec![
                TextSpan::new(prefix, tone),
                TextSpan::new(option.label(), tone),
            ]));
        }

        if let Some(option) = self
            .restore_options
            .get(self.selected_restore_index)
            .copied()
        {
            rows.push(PanelRow::blank());
            rows.push(PanelRow::one(TextSpan::dim(
                restore_option_conversation_text(option),
            )));
            if matches!(option, RestoreOption::Both | RestoreOption::Code) {
                match build_restore_code_confirmation(self.selected_diff_stats()) {
                    RestoreCodeConfirmation::NotLoaded => {}
                    RestoreCodeConfirmation::NoChanges => rows.push(PanelRow::one(TextSpan::dim(
                        "The code has not changed (nothing will be restored).",
                    ))),
                    RestoreCodeConfirmation::Restorable {
                        file_label,
                        diff_text,
                    } => rows.push(PanelRow::one(TextSpan::dim(format!(
                        "The code will be restored {diff_text} in {file_label}."
                    )))),
                }
            } else if !is_summarize_option(option) {
                rows.push(PanelRow::one(TextSpan::dim("The code will be unchanged.")));
            }
            if is_summarize_option(option) {
                let feedback = match option {
                    RestoreOption::Summarize => &self.summarize_from_feedback,
                    RestoreOption::SummarizeUpTo => &self.summarize_up_to_feedback,
                    _ => unreachable!(),
                };
                rows.push(PanelRow::spans(vec![
                    TextSpan::dim("Feedback: "),
                    TextSpan::normal(feedback.clone()),
                ]));
            }
        }

        PanelView {
            title: format!(" {TITLE} "),
            body: PanelPane {
                rows,
                wrap: true,
                ..PanelPane::default()
            },
            footer: vec![
                TextSpan::new(" Enter ", RowTone::Focus),
                TextSpan::dim("apply"),
                TextSpan::new(" · Esc ", RowTone::Focus),
                TextSpan::dim("back"),
            ],
            ..PanelView::default()
        }
    }

    fn error_view(&self, message: &str) -> PanelView {
        PanelView {
            title: format!(" {TITLE} "),
            body: PanelPane {
                rows: vec![PanelRow::one(TextSpan::normal(message))],
                wrap: true,
                ..PanelPane::default()
            },
            footer: vec![
                TextSpan::new(" Enter ", RowTone::Focus),
                TextSpan::dim("back"),
                TextSpan::new(" · Esc ", RowTone::Focus),
                TextSpan::dim("back"),
            ],
            ..PanelView::default()
        }
    }
}

impl DialogModel for RewindDialogState {
    rebon_dialog::dialog_plumbing!();

    fn id(&self) -> &'static str {
        DIALOG_ID
    }

    fn note_viewport(&mut self, rows: u16, cols: u16) {
        if rows > 0 {
            self.viewport_rows = rows;
        }
        if cols > 0 {
            self.viewport_cols = cols;
        }
    }

    fn on_key(&mut self, press: KeyPress) -> DialogOutcome {
        match &self.selector.screen {
            MessageSelectorScreen::PickList => self.handle_pick_list_key(press.key),
            MessageSelectorScreen::Confirm => self.handle_confirm_key(press.key),
            MessageSelectorScreen::Error(_) => match press.key {
                DialogKey::Escape | DialogKey::Enter => {
                    self.selector.screen = MessageSelectorScreen::PickList;
                    DialogOutcome::None
                }
                _ => DialogOutcome::None,
            },
        }
    }

    fn view(&self) -> ViewSpec {
        ViewSpec::Panel(match &self.selector.screen {
            MessageSelectorScreen::PickList => self.pick_list_view(),
            MessageSelectorScreen::Confirm => self.confirm_view(),
            MessageSelectorScreen::Error(message) => self.error_view(message),
        })
    }
}

pub fn encode_restore_option(option: RestoreOption) -> &'static str {
    match option {
        RestoreOption::Both => "both",
        RestoreOption::Conversation => "conversation",
        RestoreOption::Code => "code",
        RestoreOption::Summarize => "summarize",
        RestoreOption::SummarizeUpTo => "summarize-up-to",
        RestoreOption::Nevermind => "nevermind",
    }
}

pub fn decode_restore_option(value: &str) -> Option<RestoreOption> {
    match value {
        "both" => Some(RestoreOption::Both),
        "conversation" => Some(RestoreOption::Conversation),
        "code" => Some(RestoreOption::Code),
        "summarize" => Some(RestoreOption::Summarize),
        "summarize-up-to" => Some(RestoreOption::SummarizeUpTo),
        "nevermind" => Some(RestoreOption::Nevermind),
        _ => None,
    }
}

pub fn build_message_option_label(raw_text: &str, columns: usize) -> String {
    match project_user_message_display(
        false,
        raw_text.trim().is_empty(),
        raw_text,
        columns,
        Some(8),
    ) {
        UserMessageDisplay::Current => "Current prompt".to_string(),
        UserMessageDisplay::Empty => "<empty message>".to_string(),
        UserMessageDisplay::BashInput { input } => format!("! {input}"),
        UserMessageDisplay::Command { name, args } => {
            if args.is_empty() {
                format!("/{name}")
            } else {
                format!("/{name} {args}")
            }
        }
        UserMessageDisplay::Skill { name } => format!("Skill({name})"),
        UserMessageDisplay::Text { text } => text,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clean_capability() -> rebon_session::FileRestoreCapability {
        rebon_session::FileRestoreCapability::Clean(rebon_session::FileRestorePreflight {
            message_id: "u-1".into(),
            paths: Vec::new(),
            writes: 1,
            deletes: 0,
            unchanged: 0,
            conflicts: 0,
        })
    }

    fn unavailable_capability() -> rebon_session::FileRestoreCapability {
        rebon_session::FileRestoreCapability::Unavailable(
            rebon_session::FileRestoreUnavailableReason::MissingManifest,
        )
    }

    #[test]
    fn open_enables_code_restore_options_when_capability_is_clean() {
        let state = RewindDialogState::open(vec![RewindMessageOption {
            label: "msg".into(),
            raw_text: "hello".into(),
            diff_stats: Some(DiffStats {
                files_changed: vec!["src/main.rs".into()],
                insertions: 3,
                deletions: 1,
            }),
            file_restore: clean_capability(),
        }]);

        assert!(state.restore_options.contains(&RestoreOption::Code));
        assert!(state.restore_options.contains(&RestoreOption::Both));
    }

    #[test]
    fn moving_selection_recomputes_code_restore_options() {
        let mut state = RewindDialogState::open(vec![
            RewindMessageOption {
                label: "plain".into(),
                raw_text: "one".into(),
                diff_stats: None,
                file_restore: unavailable_capability(),
            },
            RewindMessageOption {
                label: "changed".into(),
                raw_text: "two".into(),
                diff_stats: Some(DiffStats {
                    files_changed: vec!["src/main.rs".into()],
                    insertions: 1,
                    deletions: 1,
                }),
                file_restore: clean_capability(),
            },
        ]);

        assert!(state.restore_options.contains(&RestoreOption::Code));
        state.on_key(DialogKey::Up.into());
        assert!(!state.restore_options.contains(&RestoreOption::Code));
        assert!(!state.restore_options.contains(&RestoreOption::Both));
    }
}
