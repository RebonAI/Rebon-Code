//! Shared data types and utilities for rebon.
//!
//! This crate houses the content-block, tool-call, session-update, slash-command,
//! permission, and other wire-compatible structures used by several rebon crates.
//! Keeping them here avoids forcing those consumers into a dependency on the full
//! ACP transport layer.

mod app_visual_effect;
mod cancel;
pub mod claude_mod;
mod constant_time;
pub mod dsh_client;
pub mod effort_indicator;
pub mod env;
mod file_mention;
mod kernel_plugin;
pub mod node_command;
mod paste_content;
mod person_channel;
pub mod prompt_profile;
mod reasoning_effort;
mod secure_token;
mod session_id;
pub mod sibling_binary;
mod sub_agent_model;
mod summary_envelope;
mod task_status;
mod text;
mod time_fmt;
mod transcript_row_id;
mod types;
mod ultraplan_manifest;
mod ultraplan_plan;
mod ultraplan_run;

pub use app_visual_effect::*;
pub use cancel::PromptCancel;
pub use claude_mod::*;
pub use constant_time::constant_time_eq;
pub use dsh_client::{DshClientManifest, DshClientMedia};
pub use file_mention::{
    FileMentionLocation, FileMentionQuery, FileMentionQueryError, MAX_FILE_MENTION_QUERY_BYTES,
};
pub use kernel_plugin::*;
pub use paste_content::PromptPasteContent;
pub use reasoning_effort::{ParseReasoningEffortError, ReasoningEffort};
pub use secure_token::secure_random_hex_token;
pub use session_id::new_session_id;
pub use sub_agent_model::{SubAgentModelConfig, SubAgentModelSelection};
pub use summary_envelope::{display_text_for_summary_envelope, summary_envelope_text};
pub use task_status::{ListTask, TaskListStatus, TaskStatus};
pub use text::{truncate_chars, xml_escape, xml_unescape};
pub use time_fmt::{format_system_time_iso_ms, wall_clock_ms, wall_clock_ms_u128};
pub use person_channel::{
    tell_person_message, TELL_PERSON_MESSAGE_FIELD, TELL_PERSON_TOOL_NAME,
};
pub use transcript_row_id::{is_task_notification_row_uuid, TASK_NOTIFICATION_ROW_UUID_PREFIX};
pub use types::*;
pub use ultraplan_manifest::*;
pub use ultraplan_plan::*;
pub use ultraplan_run::*;
