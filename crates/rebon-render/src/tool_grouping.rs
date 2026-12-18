//! Tool-call grouping helpers.
//!
//! Groups related tool-use and tool-result messages for transcript display.
use std::collections::{HashMap, HashSet};

/// One grouped-tool-use input entry after the outer lookups are erased.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupedToolUseInput {
    /// Tool name.
    pub tool_name: String,
    /// Tool use id.
    pub tool_use_id: String,
    /// Progress messages, already filtered by the caller.
    pub progress_messages: Vec<String>,
}

/// One grouped-tool-use output row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupedToolUseData {
    /// Tool use id.
    pub tool_use_id: String,
    /// Resolved state.
    pub is_resolved: bool,
    /// Error state.
    pub is_error: bool,
    /// In-progress state.
    pub is_in_progress: bool,
    /// Progress messages for this id.
    pub progress_messages: Vec<String>,
    /// Optional serialized result payload.
    pub result_payload: Option<String>,
}

/// Consumer-facing render request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupedToolUseRenderRequest {
    /// Tool name.
    pub tool_name: String,
    /// Whether animation should run.
    pub should_animate: bool,
    /// Per-tool-use entries.
    pub entries: Vec<GroupedToolUseData>,
}

/// Build the per-tool-use flags, payloads and animation flag for one tool
/// name. Animation is reported only when `should_animate` is set AND at
/// least one entry is still in progress.
pub fn build_grouped_tool_use_data(
    tool_name: &str,
    entries: &[GroupedToolUseInput],
    resolved_tool_use_ids: &HashSet<String>,
    errored_tool_use_ids: &HashSet<String>,
    in_progress_tool_use_ids: &HashSet<String>,
    result_payloads: &HashMap<String, String>,
    should_animate: bool,
) -> GroupedToolUseRenderRequest {
    let built_entries = entries
        .iter()
        .map(|entry| GroupedToolUseData {
            tool_use_id: entry.tool_use_id.clone(),
            is_resolved: resolved_tool_use_ids.contains(&entry.tool_use_id),
            is_error: errored_tool_use_ids.contains(&entry.tool_use_id),
            is_in_progress: in_progress_tool_use_ids.contains(&entry.tool_use_id),
            progress_messages: entry.progress_messages.clone(),
            result_payload: result_payloads.get(&entry.tool_use_id).cloned(),
        })
        .collect::<Vec<_>>();

    let any_in_progress = built_entries.iter().any(|d| d.is_in_progress);
    GroupedToolUseRenderRequest {
        tool_name: tool_name.to_string(),
        should_animate: should_animate && any_in_progress,
        entries: built_entries,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grouped_tool_use_builds_entry_flags_and_animation() {
        let entries = vec![GroupedToolUseInput {
            tool_name: "Agent".into(),
            tool_use_id: "u1".into(),
            progress_messages: vec!["p".into()],
        }];
        let resolved = HashSet::from(["u1".to_string()]);
        let errors = HashSet::new();
        let in_progress = HashSet::from(["u1".to_string()]);
        let result_payloads = HashMap::from([("u1".to_string(), "done".to_string())]);
        let req = build_grouped_tool_use_data(
            "Agent",
            &entries,
            &resolved,
            &errors,
            &in_progress,
            &result_payloads,
            true,
        );
        assert!(req.should_animate);
        assert_eq!(req.entries[0].result_payload.as_deref(), Some("done"));
        assert!(req.entries[0].is_resolved);
    }
}
