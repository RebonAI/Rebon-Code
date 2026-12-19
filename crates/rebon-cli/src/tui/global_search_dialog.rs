//! TUI host for `rebon-dialog::global_search`.

use std::path::{Path, PathBuf};
use std::time::Instant;

use rebon_customselect::{
    NavigationAction, NavigationProps, NavigationState, OptionWithDescription,
};
use rebon_dialog::global_search::{self, GlobalSearchMatch};
use rebon_dialog::model::{
    DialogAction, DialogKey, DialogModel, DialogOutcome, KeyPress, RowTone, SearchFooterSegment,
    SearchLayout, SearchRow, SearchView, ViewSpec,
};

use crate::tui::dialog_support::{read_preview_lines, truncate_to_width};

pub const DIALOG_ID: &str = "global-search";
pub const ACTION_APPLY: &str = "apply";

#[derive(Debug, Clone, PartialEq, Eq)]
struct Preview {
    file: String,
    line: u64,
    start_line: usize,
    lines: Vec<String>,
}

/// Search request the runner should execute in the background.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchRequest {
    pub generation: u64,
    pub query: String,
}

/// Cloneable render + reducer state for the global-search dialog.
#[derive(Debug, Clone)]
pub struct GlobalSearchDialogState {
    pub query: String,
    pub is_searching: bool,
    search_error: Option<String>,
    matches: Vec<GlobalSearchMatch>,
    truncated: bool,
    nav: Option<NavigationState<String>>,
    preview: Option<Preview>,
    generation: u64,
    last_query_change: Instant,
    pending_search: bool,
    viewport_rows: u16,
    viewport_cols: u16,
}

impl GlobalSearchDialogState {
    pub fn open() -> Self {
        Self {
            query: String::new(),
            is_searching: false,
            search_error: None,
            matches: Vec::new(),
            truncated: false,
            nav: None,
            preview: None,
            generation: 0,
            last_query_change: Instant::now(),
            pending_search: false,
            viewport_rows: 20,
            viewport_cols: 100,
        }
    }

    pub fn maybe_take_search_request(&mut self) -> Option<SearchRequest> {
        if !self.pending_search {
            return None;
        }
        if self.query.trim().is_empty() {
            self.pending_search = false;
            self.is_searching = false;
            return None;
        }
        if self.last_query_change.elapsed().as_millis() < global_search::DEBOUNCE_MS as u128 {
            return None;
        }
        self.pending_search = false;
        Some(SearchRequest {
            generation: self.generation,
            query: self.query.clone(),
        })
    }

    pub fn apply_search_results(
        &mut self,
        generation: u64,
        matches: Vec<GlobalSearchMatch>,
        truncated: bool,
        cwd: &Path,
    ) {
        if generation != self.generation {
            return;
        }
        self.matches = matches;
        self.search_error = None;
        self.truncated = truncated;
        self.is_searching = false;
        let focus = self.selected_match().map(global_search::match_key);
        self.reset_nav(focus);
        self.sync_preview(cwd);
    }

    pub fn apply_search_failure(&mut self, generation: u64, reason: impl Into<String>) {
        if generation != self.generation {
            return;
        }
        self.matches.clear();
        self.search_error = Some(reason.into());
        self.truncated = false;
        self.nav = None;
        self.preview = None;
        self.is_searching = false;
    }

    pub fn sync_preview(&mut self, cwd: &Path) {
        let Some(m) = self.selected_match().cloned() else {
            self.preview = None;
            return;
        };
        let full_path = if Path::new(&m.file).is_absolute() {
            PathBuf::from(&m.file)
        } else {
            cwd.join(&m.file)
        };
        let start_line = m
            .line
            .saturating_sub(global_search::PREVIEW_CONTEXT_LINES as u64 + 1)
            as usize;
        let lines = read_preview_lines(
            &full_path,
            start_line,
            global_search::PREVIEW_CONTEXT_LINES * 2 + 1,
        );
        self.preview = Some(Preview {
            file: m.file,
            line: m.line,
            start_line,
            lines,
        });
    }

    fn note_query_change(&mut self) {
        self.generation = self.generation.saturating_add(1);
        self.last_query_change = Instant::now();
        self.pending_search = !self.query.trim().is_empty();
        self.is_searching = self.pending_search;
        self.search_error = None;
        self.matches.clear();
        self.truncated = false;
        self.nav = None;
        self.preview = None;
    }

    fn selected_match(&self) -> Option<&GlobalSearchMatch> {
        let key = self
            .nav
            .as_ref()
            .and_then(NavigationState::validated_focused_value)?;
        self.matches
            .iter()
            .find(|m| global_search::match_key(m) == key)
    }

    fn reset_nav(&mut self, focus: Option<String>) {
        if self.matches.is_empty() {
            self.nav = None;
            return;
        }
        let options = self
            .matches
            .iter()
            .map(|m| {
                OptionWithDescription::text(
                    global_search::match_key(m),
                    global_search::match_key(m),
                )
            })
            .collect();
        self.nav = Some(NavigationState::new(NavigationProps {
            visible_option_count: Some(global_search::VISIBLE_RESULTS),
            options,
            initial_focus_value: None,
            focus_value: focus,
        }));
    }

    fn apply_outcome(&self, mode: &str) -> DialogOutcome {
        let Some(m) = self.selected_match() else {
            return DialogOutcome::None;
        };
        DialogOutcome::Action(DialogAction::closing_many(
            DIALOG_ID,
            ACTION_APPLY,
            vec![
                mode.to_string(),
                m.file.clone(),
                m.line.to_string(),
                m.text.clone(),
            ],
        ))
    }
}

impl DialogModel for GlobalSearchDialogState {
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
        match press.key {
            DialogKey::Escape => DialogOutcome::Close,
            DialogKey::Enter => self.apply_outcome("select"),
            DialogKey::Tab => self.apply_outcome("mention"),
            DialogKey::BackTab => self.apply_outcome("insert"),
            DialogKey::Up => {
                rebon_dialog::model::dispatch_nav(
                    &mut self.nav,
                    NavigationAction::FocusPreviousOption,
                );
                DialogOutcome::None
            }
            DialogKey::Down => {
                rebon_dialog::model::dispatch_nav(&mut self.nav, NavigationAction::FocusNextOption);
                DialogOutcome::None
            }
            DialogKey::PageUp => {
                rebon_dialog::model::dispatch_nav(
                    &mut self.nav,
                    NavigationAction::FocusPreviousPage,
                );
                DialogOutcome::None
            }
            DialogKey::PageDown => {
                rebon_dialog::model::dispatch_nav(&mut self.nav, NavigationAction::FocusNextPage);
                DialogOutcome::None
            }
            DialogKey::Backspace => {
                self.query.pop();
                self.note_query_change();
                DialogOutcome::None
            }
            DialogKey::Delete => {
                self.query.clear();
                self.note_query_change();
                DialogOutcome::None
            }
            DialogKey::Char {
                value: ch,
                plain: true,
            } => {
                self.query.push(ch);
                self.note_query_change();
                DialogOutcome::None
            }
            _ => DialogOutcome::None,
        }
    }

    fn view(&self) -> ViewSpec {
        let (_, max_path_width, max_text_width, preview_width) =
            global_search::compute_layout(self.viewport_cols);
        let focused = self
            .nav
            .as_ref()
            .and_then(NavigationState::validated_focused_value);
        let rows = self
            .nav
            .as_ref()
            .map(NavigationState::visible_options)
            .unwrap_or_default()
            .into_iter()
            .filter_map(|row| {
                let key = row.option.value().clone();
                let m = self
                    .matches
                    .iter()
                    .find(|item| global_search::match_key(item) == key)?;
                Some(SearchRow {
                    focused: focused.as_ref() == Some(&key),
                    text: format!(
                        "{}:{} {}",
                        truncate_to_width(&m.file, max_path_width),
                        m.line,
                        truncate_to_width(m.text.trim_start(), max_text_width),
                    ),
                })
            })
            .collect();

        let empty_message = self
            .search_error
            .clone()
            .unwrap_or_else(|| global_search::empty_message(&self.query, self.is_searching).into());

        let (preview_header, preview) = match &self.preview {
            Some(preview) => {
                let header = Some(truncate_to_width(
                    &format!("{}:{}", preview.file, preview.line),
                    preview_width,
                ));
                let lines = preview
                    .lines
                    .iter()
                    .enumerate()
                    .map(|(idx, line)| {
                        let absolute_line = preview.start_line + idx + 1;
                        let marker = if absolute_line as u64 == preview.line {
                            ">"
                        } else {
                            " "
                        };
                        format!(
                            "{marker}{absolute_line:>4} {}",
                            truncate_to_width(line, preview_width.saturating_sub(6)),
                        )
                    })
                    .collect();
                (header, lines)
            }
            None => (None, Vec::new()),
        };

        let preview_empty_message = if self.is_searching {
            "Searching...".into()
        } else {
            "(preview unavailable)".into()
        };

        let body_height = self.viewport_rows.saturating_sub(2);
        let preview_on_right = global_search::preview_on_right(self.viewport_cols);
        ViewSpec::Search(SearchView {
            title: format!(" {} ", global_search::TITLE),
            list_title: Some(global_search::match_label(
                self.matches.len(),
                self.truncated,
                self.is_searching,
            )),
            query: self.query.clone(),
            placeholder: global_search::PLACEHOLDER.into(),
            rows,
            empty_message,
            preview_header,
            preview,
            preview_tone: RowTone::Normal,
            preview_empty_message,
            preview_more: 0,
            footer: vec![
                segment(" Enter ", true),
                segment(global_search::SELECT_ACTION, false),
                segment(" · Tab ", true),
                segment("mention", false),
                segment(" · shift+tab ", true),
                segment("insert path", false),
                segment(" · Esc ", true),
                segment("close", false),
            ],
            layout: SearchLayout {
                list_width: (self.viewport_cols as usize) / 2,
                preview_rows: global_search::PREVIEW_CONTEXT_LINES * 2 + 2,
                preview_on_right,
                stacked_list_rows: Some(global_search::compute_visible_rows(body_height)),
                body_min_rows: 4,
            },
        })
    }
}

fn segment(text: &str, emphasis: bool) -> SearchFooterSegment {
    SearchFooterSegment {
        text: text.to_string(),
        emphasis,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typing_marks_search_pending() {
        let mut state = GlobalSearchDialogState::open();
        state.on_key(DialogKey::plain('f').into());
        assert_eq!(state.query, "f");
        assert!(state.is_searching);
        assert!(state.pending_search);
    }

    #[test]
    fn applying_results_focuses_first_match() {
        let mut state = GlobalSearchDialogState::open();
        state.on_key(DialogKey::plain('f').into());
        state.apply_search_results(
            state.generation,
            vec![GlobalSearchMatch {
                file: "src/main.rs".into(),
                line: 7,
                text: "fn foo()".into(),
            }],
            false,
            Path::new("."),
        );
        assert_eq!(state.selected_match().unwrap().file, "src/main.rs");
        assert!(state.search_error.is_none());
    }

    #[test]
    fn applying_failure_preserves_actionable_message() {
        let mut state = GlobalSearchDialogState::open();
        state.on_key(DialogKey::plain('f').into());
        state.apply_search_failure(
            state.generation,
            "Search unavailable: install ripgrep or set REBON_RIPGREP_PATH.",
        );

        assert!(!state.is_searching);
        assert_eq!(
            state.search_error.as_deref(),
            Some("Search unavailable: install ripgrep or set REBON_RIPGREP_PATH.")
        );
        assert!(state.matches.is_empty());
    }
}
