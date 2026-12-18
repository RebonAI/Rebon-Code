//! Submit-path helpers: direct-member message parsing and prompt-suggestion gating.

/// Minimal prompt-suggestion state read by the submit flow.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PromptSuggestionState {
    /// Suggested text when present.
    pub text: Option<String>,
    /// Non-zero once the suggestion has actually been shown to the user.
    pub shown_at: u64,
}

/// Parsed `@agent message` direct-message shape.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectMemberMessage {
    /// Recipient agent name after the leading `@`.
    pub recipient_name: String,
    /// Trimmed message text.
    pub message: String,
}

/// Parse a leading `@agent message` into its two parts.
pub fn parse_direct_member_message(input: &str) -> Option<DirectMemberMessage> {
    let rest = input.strip_prefix('@')?;
    let split_at = rest.find(char::is_whitespace)?;
    let recipient_name = &rest[..split_at];
    if recipient_name.is_empty()
        || !recipient_name
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-')
    {
        return None;
    }
    let message = rest[split_at..].trim();
    if message.is_empty() {
        return None;
    }
    Some(DirectMemberMessage {
        recipient_name: recipient_name.to_string(),
        message: message.to_string(),
    })
}

/// Whether the prompt suggestion should be shown at all.
pub fn should_show_prompt_suggestion(
    mode: &str,
    suggestion_count: usize,
    prompt_suggestion_present: bool,
    viewing_agent_task_id_present: bool,
) -> bool {
    mode == "prompt"
        && suggestion_count == 0
        && prompt_suggestion_present
        && !viewing_agent_task_id_present
}

/// Whether the prompt suggestion's timing suppression should reset.
pub fn should_reset_prompt_suggestion_for_timing(
    prompt_suggestion_text_present: bool,
    prompt_suggestion_renderable: bool,
    shown_at: u64,
    viewing_agent_task_id_present: bool,
) -> bool {
    prompt_suggestion_text_present
        && !prompt_suggestion_renderable
        && shown_at == 0
        && !viewing_agent_task_id_present
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_direct_member_message_rules() {
        assert_eq!(
            parse_direct_member_message("@alice hi there"),
            Some(DirectMemberMessage {
                recipient_name: String::from("alice"),
                message: String::from("hi there"),
            })
        );
        assert_eq!(parse_direct_member_message("@alice   "), None);
        assert_eq!(parse_direct_member_message("alice hi"), None);
        assert_eq!(parse_direct_member_message("@ali.ce hi"), None);
    }

    #[test]
    fn prompt_suggestion_visibility_and_timing_reset_gates() {
        assert!(should_show_prompt_suggestion("prompt", 0, true, false));
        assert!(!should_show_prompt_suggestion("bash", 0, true, false));
        assert!(!should_show_prompt_suggestion("prompt", 1, true, false));
        assert!(!should_show_prompt_suggestion("prompt", 0, true, true));

        assert!(should_reset_prompt_suggestion_for_timing(
            true, false, 0, false
        ));
        assert!(!should_reset_prompt_suggestion_for_timing(
            true, true, 0, false
        ));
        assert!(!should_reset_prompt_suggestion_for_timing(
            true, false, 1, false
        ));
        assert!(!should_reset_prompt_suggestion_for_timing(
            true, false, 0, true
        ));
    }
}
