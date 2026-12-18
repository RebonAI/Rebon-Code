//! Prompt-input pure helpers — state machines and layout decisions.

#![deny(missing_docs)]

pub mod footer_actions;
pub mod footer_motion;
pub mod footer_navigation;
pub mod input_change;
pub mod input_event;
pub mod input_modes;
mod input_paste;
pub mod paste_flow;
pub mod prompt_input_placeholder;
pub mod prompt_input_runtime;
pub mod prompt_surface;
pub mod queue_display;
pub mod queued_commands;
pub mod submit_flow;
pub mod task_list_view;
pub mod text_input_view;
pub mod utils;

pub use footer_actions::{
    FooterCloseAction, FooterCloseInput, FooterOpenSelectedAction, FooterOpenSelectedInput,
    VisibleFooterTask, resolve_footer_close_action, resolve_footer_open_selected_action,
};
pub use footer_motion::{
    FooterMotionInput, FooterMotionPlan, resolve_footer_clear_selection, resolve_footer_down,
    resolve_footer_next, resolve_footer_previous, resolve_footer_up,
};
pub use footer_navigation::{
    EnterFooterFromHistoryResult, FooterItem, FooterNavigationResult, FooterSelectionUpdate,
    FooterVisibility, build_footer_items, clamp_coordinator_task_index, enter_footer_from_history,
    min_coordinator_index, navigate_footer, resolve_visible_footer_selection, select_footer_item,
};
pub use input_change::{
    InputChangeInput, InputChangePlan, NormalizedInputChange, plan_input_change,
};
pub use input_event::{
    InputEventInput, InputEventPlan, InputEventPrimaryAction, OptionMetaHint, plan_input_event,
};
pub use input_modes::{
    HistoryMode, PromptInputMode, get_mode_from_input, get_value_from_input,
    is_input_mode_character, prepend_mode_character_to_input,
};
pub use input_paste::{
    PREVIEW_LENGTH, PastedContent, TRUNCATION_THRESHOLD, TruncateInputResult, TruncatedMessage,
    maybe_truncate_input, maybe_truncate_message_for_input, pasted_text_ref_num_lines,
};
pub use paste_flow::{
    ApplyTextPasteResult, ApplyTextPasteState, ImagePasteInput, ImagePastePlan, PasteBurstBuilder,
    PasteFragment, TextPasteInput, TextPastePlan, apply_text_paste, plan_image_paste,
    plan_text_paste, prune_orphaned_image_ids, should_apply_paste_burst,
};
pub use prompt_input_placeholder::{
    MAX_TEAMMATE_NAME_LENGTH, NUM_TIMES_QUEUE_HINT_SHOWN, PromptPlaceholderInput,
    resolve_prompt_input_placeholder,
};
pub use prompt_input_runtime::{
    PromptInputRuntimeInput, PromptInputRuntimeState, derive_prompt_input_runtime_state,
};
pub use prompt_surface::{
    PromptHighlightInput, PromptReferenceMatch, PromptSurfaceHighlight, SurfaceMessageContentBlock,
    SurfacePromptHistoryMessage, TextRange, ThemeHighlightRange, build_prompt_highlights,
    extract_image_ref_positions, is_cursor_at_image_chip, parse_references,
    snap_cursor_out_of_image_chip,
};
pub use queue_display::{
    QUEUE_STACK_GLYPH, QueueDisplayInput, QueueDisplayItem, QueueDisplayLayout, QueueDisplayLine,
    build_queue_display,
};
pub use queued_commands::{
    MAX_VISIBLE_NOTIFICATIONS, QueuedCommand, QueuedCommandValue,
    create_overflow_notification_message, is_idle_notification, process_queued_commands,
};
pub use submit_flow::{
    DirectMemberMessage, PromptSuggestionState, parse_direct_member_message,
    should_reset_prompt_suggestion_for_timing, should_show_prompt_suggestion,
};
pub use task_list_view::{
    CompletionTimestamp, HiddenSummary, ListTask, RECENT_COMPLETED_TTL_MS, TaskCounts, TaskIcon,
    TaskItemLayout, TaskListLayout, TaskListLayoutInput, TaskListStatus, adjusted_subject_width,
    max_display_rows, owner_display_width, resolve_task_list_layout, should_show_owner, task_icon,
};
pub use text_input_view::{TextInputViewInput, TextInputViewState, build_text_input_view_state};
pub use utils::clamp_cursor_offset;
