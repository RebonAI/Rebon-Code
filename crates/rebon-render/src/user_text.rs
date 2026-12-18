//! Projection for user text rows: the tag-dispatched branches (plan, bash
//! output, local command output, interrupted, bash input, slash command,
//! memory input, teammate, task notification, resource update, channel)
//! and the plain-prompt fallback with its long-prompt folding.

use crate::simple_messages::{
    AgentNotificationDisplay, BashInputDisplay, BashOutputDisplay, LocalCommandOutputDisplay,
    ResourceUpdateDisplay, UserChannelDisplay, UserCommandDisplay, UserMemoryInputDisplay,
};
use crate::teammate_messages::TeammateRenderable;

/// The placeholder text that marks a user message with no content.
pub const NO_CONTENT_MESSAGE: &str = "(no content)";

/// Number of leading user-prompt lines kept when folding long prompts.
pub const USER_PROMPT_FOLD_HEAD_LINES: usize = 10;

/// Number of trailing user-prompt lines kept when folding long prompts.
pub const USER_PROMPT_FOLD_TAIL_LINES: usize = 10;

/// Minimum line count before a plain user prompt is folded.
pub const USER_PROMPT_FOLD_THRESHOLD_LINES: usize = 24;

/// Rows on screen past which a prompt folds, for the width-aware fold.
/// Tighter than the line-count fold: a delegated task brief of a dozen long
/// paragraphs runs to 20-odd rows and read as a wall on every resume.
pub const USER_PROMPT_FOLD_THRESHOLD_ROWS: usize = 16;

/// Rows kept above the fold by the width-aware fold.
pub const USER_PROMPT_FOLD_HEAD_ROWS: usize = 8;

/// Rows kept below the fold by the width-aware fold.
pub const USER_PROMPT_FOLD_TAIL_ROWS: usize = 4;

/// Fallback separator width for non-widget render paths.
pub const USER_PROMPT_FOLD_DEFAULT_WIDTH: usize = 120;

/// One display line in a possibly folded plain user prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UserPromptDisplayLine {
    /// A visible prompt line.
    Text(String),
    /// A separator summarizing the hidden middle section.
    HiddenSeparator {
        /// Number of hidden lines.
        hidden_line_count: usize,
    },
}

/// The branch one user text row projects to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UserTextProjection {
    /// Hidden because the content is `(no content)`.
    HiddenNoContent,
    /// Hidden because a `<tick>` tag is present.
    HiddenTick,
    /// Hidden because the text only carries the local-command caveat tag.
    HiddenLocalCommandCaveat,
    /// Plan-to-implement branch.
    Plan {
        /// Whether the standard top margin is added above the row.
        add_margin: bool,
        /// Plan markdown content.
        plan_content: String,
    },
    /// Bash output branch.
    BashOutput(BashOutputDisplay),
    /// Local command output branch.
    LocalCommandOutput(LocalCommandOutputDisplay),
    /// Interrupted-by-user branch.
    Interrupted,
    /// Deferred feature-gated GitHub webhook branch.
    GitHubWebhookDeferred,
    /// Bash input branch.
    BashInput(BashInputDisplay),
    /// Slash-command branch.
    Command(UserCommandDisplay),
    /// User memory input branch.
    MemoryInput(UserMemoryInputDisplay),
    /// Teammate-message branch.
    Teammate(Vec<TeammateRenderable>),
    /// Task notification branch.
    TaskNotification(AgentNotificationDisplay),
    /// MCP resource/polling update branch.
    ResourceUpdates(Vec<ResourceUpdateDisplay>),
    /// Deferred feature-gated fork boilerplate branch.
    ForkBoilerplateDeferred,
    /// Channel branch.
    Channel(UserChannelDisplay),
    /// Plain prompt fallback branch.
    Prompt {
        /// Whether the standard top margin is added above the row.
        add_margin: bool,
        /// Raw prompt text.
        text: String,
        /// Verbose flag.
        verbose: bool,
        /// Transcript mode flag.
        is_transcript_mode: bool,
        /// Optional timestamp.
        timestamp: Option<String>,
    },
}

impl UserTextProjection {
    /// Whether this projection contains only teammate task-completion notices.
    pub fn is_teammate_task_completion(&self) -> bool {
        matches!(
            self,
            Self::Teammate(renderables)
                if !renderables.is_empty()
                    && renderables.iter().all(|renderable| {
                        matches!(
                            renderable,
                            TeammateRenderable::TaskCompleted { .. }
                                | TeammateRenderable::IdleNotification { .. }
                        )
                    })
        )
    }

    /// Whether this projection contains only plain teammate messages.
    pub fn is_plain_teammate_message(&self) -> bool {
        matches!(
            self,
            Self::Teammate(renderables)
                if !renderables.is_empty()
                    && renderables
                        .iter()
                        .all(|renderable| matches!(renderable, TeammateRenderable::Plain(_)))
        )
    }
}

/// Input for projecting one user text row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserTextInput {
    /// Whether the standard top margin is added above the row.
    pub add_margin: bool,
    /// Raw text block content.
    pub text: String,
    /// Verbose flag.
    pub verbose: bool,
    /// Optional plan content routed ahead of raw text.
    pub plan_content: Option<String>,
    /// Transcript mode flag.
    pub is_transcript_mode: bool,
    /// Optional timestamp.
    pub timestamp: Option<String>,
    /// Feature gate for GitHub webhook messages.
    pub github_webhooks_enabled: bool,
    /// Feature gate for fork boilerplate messages.
    pub fork_subagent_enabled: bool,
    /// Feature gate for channel messages (`<channel source="…">`).
    pub channels_enabled: bool,
    /// Whether the row has an internal notification source, independent of its text.
    pub internal_notification: bool,
    /// Whether teammate/swarm messages are enabled.
    pub agent_swarms_enabled: bool,
}

/// Dispatch one user text row to its branch, testing the markers in this
/// order.
pub fn project_user_text(input: &UserTextInput) -> UserTextProjection {
    if input.text.trim() == NO_CONTENT_MESSAGE {
        return UserTextProjection::HiddenNoContent;
    }
    if let Some(plan_content) = &input.plan_content {
        return UserTextProjection::Plan {
            add_margin: input.add_margin,
            plan_content: plan_content.clone(),
        };
    }
    if crate::common::extract_tag(&input.text, "tick").is_some() {
        return UserTextProjection::HiddenTick;
    }
    if input.text.contains("<local-command-caveat>") {
        return UserTextProjection::HiddenLocalCommandCaveat;
    }
    if input.text.starts_with("<bash-stdout") || input.text.starts_with("<bash-stderr") {
        return UserTextProjection::BashOutput(
            crate::simple_messages::parse_bash_output_tags(&input.text, input.verbose).unwrap_or(
                BashOutputDisplay {
                    stdout: String::new(),
                    stderr: String::new(),
                    verbose: input.verbose,
                },
            ),
        );
    }
    if input.text.starts_with("<local-command-stdout")
        || input.text.starts_with("<local-command-stderr")
    {
        return UserTextProjection::LocalCommandOutput(
            crate::simple_messages::project_user_local_command_output(&input.text),
        );
    }
    if input.text == crate::tool_results::INTERRUPT_MESSAGE_FOR_TOOL_USE
        || input.text == crate::tool_results::INTERRUPT_MESSAGE
    {
        return UserTextProjection::Interrupted;
    }
    if input.github_webhooks_enabled && input.text.starts_with("<github-webhook-activity>") {
        return UserTextProjection::GitHubWebhookDeferred;
    }
    if input.text.contains("<bash-input>") {
        return UserTextProjection::BashInput(
            crate::simple_messages::project_user_bash_input(&input.text, input.add_margin)
                .unwrap_or(BashInputDisplay {
                    input: String::new(),
                    margin_top: 0,
                }),
        );
    }
    if input.text.contains("<command-message>") {
        return UserTextProjection::Command(
            crate::simple_messages::project_user_command_message(&input.text, input.add_margin)
                .unwrap(),
        );
    }
    if input.text.contains("<user-memory-input>") {
        return UserTextProjection::MemoryInput(
            crate::simple_messages::project_user_memory_input(&input.text, input.add_margin)
                .unwrap(),
        );
    }
    // A cross-session message is a teammate message: it arrives in the same
    // frame, and the `from_session` attribute is what says so. It renders
    // whether or not swarms are on — turning swarms off must not make another
    // session's message vanish from the transcript it was delivered into.
    if input.text.contains("<teammate-message")
        && (input.agent_swarms_enabled || input.text.contains("from_session=\""))
    {
        return UserTextProjection::Teammate(
            crate::teammate_messages::project_user_teammate_messages(
                &input.text,
                input.is_transcript_mode,
            ),
        );
    }
    if input.internal_notification && input.text.contains("<task-notification>") {
        if let Some(notif) =
            crate::simple_messages::project_user_agent_notification(&input.text, input.add_margin)
        {
            return UserTextProjection::TaskNotification(notif);
        }
        // Malformed notification (missing <summary> tag) — fall
        // through to plain text rendering instead of panicking.
    }
    if input.text.contains("<mcp-resource-update") || input.text.contains("<mcp-polling-update") {
        return UserTextProjection::ResourceUpdates(
            crate::simple_messages::project_user_resource_update(&input.text),
        );
    }
    if input.fork_subagent_enabled && input.text.contains("<fork-boilerplate>") {
        return UserTextProjection::ForkBoilerplateDeferred;
    }
    if input.channels_enabled && input.text.contains("<channel source=\"") {
        return UserTextProjection::Channel(
            crate::simple_messages::project_user_channel_message(&input.text, input.add_margin)
                .unwrap(),
        );
    }
    UserTextProjection::Prompt {
        add_margin: input.add_margin,
        text: input.text.clone(),
        verbose: input.verbose,
        is_transcript_mode: input.is_transcript_mode,
        timestamp: input.timestamp.clone(),
    }
}

/// Project a plain user prompt into visible lines, folding long middle sections.
pub fn project_user_prompt_display_lines(
    text: &str,
    verbose: bool,
    _is_transcript_mode: bool,
) -> Vec<UserPromptDisplayLine> {
    let lines = text.lines().map(ToOwned::to_owned).collect::<Vec<_>>();
    if verbose || lines.len() < USER_PROMPT_FOLD_THRESHOLD_LINES {
        return lines.into_iter().map(UserPromptDisplayLine::Text).collect();
    }
    fold_prompt_lines(
        lines,
        USER_PROMPT_FOLD_HEAD_LINES,
        USER_PROMPT_FOLD_TAIL_LINES,
    )
}

/// [`project_user_prompt_display_lines`] for a prompt painted `width`
/// columns wide: the fold counts the rows the prompt takes on screen, so a
/// few very long lines — a delegated task brief — fold like many short ones.
/// A prompt that stays unfolded comes back as its source lines.
pub fn project_user_prompt_display_lines_for_width(
    text: &str,
    verbose: bool,
    is_transcript_mode: bool,
    width: usize,
) -> Vec<UserPromptDisplayLine> {
    if verbose {
        return project_user_prompt_display_lines(text, verbose, is_transcript_mode);
    }
    let rows = text
        .lines()
        .flat_map(|line| wrap_prompt_line(line, width))
        .collect::<Vec<_>>();
    if rows.len() <= USER_PROMPT_FOLD_THRESHOLD_ROWS {
        return text
            .lines()
            .map(|line| UserPromptDisplayLine::Text(line.to_owned()))
            .collect();
    }
    fold_prompt_lines(rows, USER_PROMPT_FOLD_HEAD_ROWS, USER_PROMPT_FOLD_TAIL_ROWS)
}

/// Rows of a teammate message body past which the body folds.
///
/// A cross-session message is somebody else's turn: it can be a whole report,
/// and pasting all of it into the transcript pushes the conversation that
/// answered it off the screen. Folded rather than dropped — the header says
/// what it was, and the hint says how to read the rest.
pub const TEAMMATE_BODY_FOLD_THRESHOLD_ROWS: usize = 12;

/// Rows kept above the fold in a teammate message body.
pub const TEAMMATE_BODY_FOLD_HEAD_ROWS: usize = 6;

/// Rows kept below the fold in a teammate message body.
pub const TEAMMATE_BODY_FOLD_TAIL_ROWS: usize = 3;

/// The body of a teammate message as the transcript draws it.
///
/// Transcript mode shows the whole thing; the live view folds it by the rows it
/// takes at `width`, so a dozen long paragraphs fold like forty short ones.
pub fn project_teammate_body_lines(
    content: &str,
    is_transcript_mode: bool,
    width: usize,
) -> Vec<UserPromptDisplayLine> {
    let lines = content.lines().collect::<Vec<_>>();
    if is_transcript_mode {
        return lines
            .into_iter()
            .map(|line| UserPromptDisplayLine::Text(line.to_owned()))
            .collect();
    }
    let rows = lines
        .iter()
        .flat_map(|line| wrap_prompt_line(line, width))
        .collect::<Vec<_>>();
    if rows.len() <= TEAMMATE_BODY_FOLD_THRESHOLD_ROWS {
        return lines
            .into_iter()
            .map(|line| UserPromptDisplayLine::Text(line.to_owned()))
            .collect();
    }
    fold_prompt_lines(
        rows,
        TEAMMATE_BODY_FOLD_HEAD_ROWS,
        TEAMMATE_BODY_FOLD_TAIL_ROWS,
    )
}

/// Word-wrap one prompt line to `width` columns; a word wider than a row,
/// or a run of CJK with no spaces, breaks between characters.
fn wrap_prompt_line(line: &str, width: usize) -> Vec<String> {
    use rebon_width::WidthStr;
    let width = width.max(1);
    let mut rows = Vec::new();
    let mut row = String::new();
    let mut row_width = 0usize;
    for word in line.split_inclusive(' ') {
        let word_width = word.trim_end().width();
        if row_width > 0 && row_width + word_width > width {
            rows.push(std::mem::take(&mut row).trim_end().to_owned());
            row_width = 0;
        }
        if word_width > width || (row_width == 0 && word.width() > width) {
            for ch in word.chars() {
                let ch_width = ch.to_string().width();
                if row_width > 0 && row_width + ch_width > width {
                    rows.push(std::mem::take(&mut row).trim_end().to_owned());
                    row_width = 0;
                }
                row.push(ch);
                row_width += ch_width;
            }
        } else {
            row.push_str(word);
            row_width += word.width();
        }
    }
    let row = row.trim_end();
    if !row.is_empty() || rows.is_empty() {
        rows.push(row.to_owned());
    }
    rows
}

/// Keep `head` lines and `tail` lines of `lines` around a hidden-count
/// separator.
fn fold_prompt_lines(lines: Vec<String>, head: usize, tail: usize) -> Vec<UserPromptDisplayLine> {
    let hidden_line_count = lines.len().saturating_sub(head + tail);
    if hidden_line_count == 0 {
        return lines.into_iter().map(UserPromptDisplayLine::Text).collect();
    }

    let mut display_lines = Vec::with_capacity(head + 2 + tail);
    display_lines.extend(
        lines
            .iter()
            .take(head)
            .cloned()
            .map(UserPromptDisplayLine::Text),
    );
    display_lines.push(UserPromptDisplayLine::HiddenSeparator { hidden_line_count });
    display_lines.push(UserPromptDisplayLine::Text(String::new()));
    display_lines.extend(
        lines
            .iter()
            .skip(lines.len() - tail)
            .cloned()
            .map(UserPromptDisplayLine::Text),
    );
    display_lines
}

/// Format the folded-prompt separator for the available terminal width.
pub fn format_user_prompt_hidden_separator(hidden_line_count: usize, width: usize) -> String {
    let line_word = if hidden_line_count == 1 {
        "line"
    } else {
        "lines"
    };
    let mut separator = format!("──── ({hidden_line_count} {line_word} hidden) ─");
    let current_width = separator.chars().count();
    if width == 0 {
        return String::new();
    }
    if current_width > width {
        return separator.chars().take(width).collect();
    }
    if width > current_width {
        separator.push_str(&"─".repeat(width - current_width));
    }
    separator
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn width_aware_fold_counts_rows_on_screen() {
        // Ten source lines of long prose: under the line-count threshold,
        // but 30 rows at 40 columns.
        let paragraph = "word ".repeat(24);
        let text = vec![paragraph.trim_end(); 10].join(
            "
",
        );
        assert!(
            project_user_prompt_display_lines(&text, false, false)
                .iter()
                .all(|line| matches!(line, UserPromptDisplayLine::Text(_)))
        );

        let folded = project_user_prompt_display_lines_for_width(&text, false, false, 40);
        assert_eq!(
            folded.len(),
            USER_PROMPT_FOLD_HEAD_ROWS + 2 + USER_PROMPT_FOLD_TAIL_ROWS
        );
        assert_eq!(
            folded[USER_PROMPT_FOLD_HEAD_ROWS],
            UserPromptDisplayLine::HiddenSeparator {
                hidden_line_count: 30 - USER_PROMPT_FOLD_HEAD_ROWS - USER_PROMPT_FOLD_TAIL_ROWS
            }
        );
        for line in &folded {
            if let UserPromptDisplayLine::Text(row) = line {
                assert!(rebon_width::WidthStr::width(row.as_str()) <= 40, "{row:?}");
            }
        }
    }

    #[test]
    fn width_aware_fold_leaves_short_prompts_and_verbose_alone() {
        let text = "one
two
three";
        assert_eq!(
            project_user_prompt_display_lines_for_width(text, false, false, 40),
            project_user_prompt_display_lines(text, false, false)
        );
        let long = vec!["x"; 40].join(
            "
",
        );
        assert_eq!(
            project_user_prompt_display_lines_for_width(&long, true, false, 40).len(),
            40
        );
    }

    #[test]
    fn prompt_rows_break_cjk_runs_between_characters() {
        let rows = wrap_prompt_line("这是一段没有空格的很长中文文本用来测试折行", 10);
        assert!(rows.len() > 1, "{rows:?}");
        assert!(
            rows.iter()
                .all(|row| rebon_width::WidthStr::width(row.as_str()) <= 10)
        );
    }

    fn input(text: &str) -> UserTextInput {
        UserTextInput {
            add_margin: true,
            text: text.to_string(),
            verbose: false,
            plan_content: None,
            is_transcript_mode: false,
            timestamp: Some("ts".into()),
            github_webhooks_enabled: false,
            fork_subagent_enabled: false,
            channels_enabled: false,
            internal_notification: false,
            agent_swarms_enabled: false,
        }
    }

    #[test]
    fn hides_no_content_tick_and_caveat() {
        assert_eq!(
            project_user_text(&input(NO_CONTENT_MESSAGE)),
            UserTextProjection::HiddenNoContent
        );
        assert_eq!(
            project_user_text(&input("<tick>x</tick>")),
            UserTextProjection::HiddenTick
        );
        assert_eq!(
            project_user_text(&input("<local-command-caveat>no</local-command-caveat>")),
            UserTextProjection::HiddenLocalCommandCaveat
        );
    }

    #[test]
    fn routes_plan_and_interrupt_and_prompt() {
        let mut i = input("plain");
        i.plan_content = Some("plan".into());
        assert!(matches!(
            project_user_text(&i),
            UserTextProjection::Plan { .. }
        ));

        assert_eq!(
            project_user_text(&input("[Request interrupted by user]")),
            UserTextProjection::Interrupted
        );

        assert!(matches!(
            project_user_text(&input("plain prompt")),
            UserTextProjection::Prompt { .. }
        ));
    }

    #[test]
    fn routes_bash_command_memory_and_channel_cases() {
        assert!(matches!(
            project_user_text(&input("<bash-input>ls</bash-input>")),
            UserTextProjection::BashInput(_)
        ));
        assert!(matches!(
            project_user_text(&input("<command-message>x</command-message>")),
            UserTextProjection::Command(_)
        ));
        assert!(matches!(
            project_user_text(&input("<user-memory-input>a</user-memory-input>")),
            UserTextProjection::MemoryInput(_)
        ));

        let mut i = input("<channel source=\"srv\">hi</channel>");
        i.channels_enabled = true;
        assert!(matches!(
            project_user_text(&i),
            UserTextProjection::Channel(_)
        ));
    }

    /// A frame that names its sending session came from another session, not
    /// from a swarm teammate — and it must still render when swarms are off.
    /// Turning swarms off is not a reason for a delivered message to vanish
    /// from the transcript it was delivered into.
    #[test]
    fn a_cross_session_message_renders_as_a_teammate_message_with_swarms_off() {
        let i = input(
            "<teammate-message teammate_id=\"main@session:sess-a\" from_session=\"sess-a\" from_handle=\"repo-qrst\">hello</teammate-message>",
        );
        assert!(!i.agent_swarms_enabled);
        match project_user_text(&i) {
            UserTextProjection::Teammate(renderables) => {
                assert_eq!(renderables.len(), 1);
                match &renderables[0] {
                    crate::teammate_messages::TeammateRenderable::Plain(plain) => {
                        assert_eq!(plain.display_name, "repo-qrst");
                        assert_eq!(plain.content, "hello");
                    }
                    other => panic!("expected a plain message, got {other:?}"),
                }
            }
            other => panic!("a cross-session message must render: {other:?}"),
        }
    }

    /// A teammate frame with no session attribute is still gated on swarms, as
    /// it always was.
    #[test]
    fn a_plain_teammate_frame_still_needs_swarms() {
        let i = input("<teammate-message teammate_id=\"a\">plain</teammate-message>");
        assert!(!i.agent_swarms_enabled);
        assert!(matches!(
            project_user_text(&i),
            UserTextProjection::Prompt { .. }
        ));
    }

    #[test]
    fn a_teammate_body_folds_by_rows_at_the_given_width() {
        let content = (0..30)
            .map(|index| format!("line {index}"))
            .collect::<Vec<_>>()
            .join("\n");
        let folded = project_teammate_body_lines(&content, false, 80);
        let hidden = folded
            .iter()
            .find_map(|line| match line {
                UserPromptDisplayLine::HiddenSeparator { hidden_line_count } => {
                    Some(*hidden_line_count)
                }
                _ => None,
            })
            .expect("a long body folds");
        assert_eq!(
            hidden,
            30 - TEAMMATE_BODY_FOLD_HEAD_ROWS - TEAMMATE_BODY_FOLD_TAIL_ROWS
        );
        assert_eq!(
            folded
                .iter()
                .filter(|l| matches!(l, UserPromptDisplayLine::Text(_)))
                .count(),
            TEAMMATE_BODY_FOLD_HEAD_ROWS + TEAMMATE_BODY_FOLD_TAIL_ROWS + 1
        );
    }

    /// A dozen long paragraphs take many rows: the fold counts rows on screen,
    /// not source lines.
    #[test]
    fn a_teammate_body_of_few_long_lines_still_folds() {
        let content = (0..3)
            .map(|_| "word ".repeat(80).trim_end().to_owned())
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(content.lines().count(), 3);
        let folded = project_teammate_body_lines(&content, false, 40);
        assert!(
            folded
                .iter()
                .any(|line| matches!(line, UserPromptDisplayLine::HiddenSeparator { .. })),
            "{folded:?}"
        );
    }

    #[test]
    fn transcript_mode_shows_the_whole_teammate_body() {
        let content = (0..60)
            .map(|index| format!("line {index}"))
            .collect::<Vec<_>>()
            .join("\n");
        let lines = project_teammate_body_lines(&content, true, 80);
        assert_eq!(lines.len(), 60);
        assert!(
            !lines
                .iter()
                .any(|line| matches!(line, UserPromptDisplayLine::HiddenSeparator { .. }))
        );
    }

    #[test]
    fn a_short_teammate_body_is_left_alone() {
        let lines = project_teammate_body_lines("one\ntwo", false, 80);
        assert_eq!(
            lines,
            vec![
                UserPromptDisplayLine::Text("one".into()),
                UserPromptDisplayLine::Text("two".into()),
            ]
        );
    }

    #[test]
    fn quoted_task_notification_remains_a_prompt_without_internal_source() {
        let notification = "<task-notification>\n<task-id>task-1</task-id>\n<status>completed</status>\n<summary>finished</summary>\n</task-notification>";
        for text in [
            notification.to_string(),
            format!("Please explain this:\n{notification}"),
        ] {
            let projected = project_user_text(&input(&text));
            assert!(
                matches!(projected, UserTextProjection::Prompt { text: body, .. } if body == text)
            );
        }
    }

    #[test]
    fn routes_teammate_task_notification_resource_and_deferred_feature_cases() {
        let mut i = input("<teammate-message teammate_id=\"a\">plain</teammate-message>");
        i.agent_swarms_enabled = true;
        assert!(matches!(
            project_user_text(&i),
            UserTextProjection::Teammate(_)
        ));

        let mut completed = input(
            "<teammate-message teammate_id=\"a\">{\"type\":\"idle_notification\",\"idleReason\":\"available\"}</teammate-message>",
        );
        completed.agent_swarms_enabled = true;
        assert!(project_user_text(&completed).is_teammate_task_completion());

        let mut notification = input("<task-notification><summary>x</summary></task-notification>");
        notification.internal_notification = true;
        assert!(matches!(
            project_user_text(&notification),
            UserTextProjection::TaskNotification(_)
        ));
        assert!(matches!(
            project_user_text(&input(
                "<mcp-resource-update server=\"s\" uri=\"file:///a\"></mcp-resource-update>"
            )),
            UserTextProjection::ResourceUpdates(_)
        ));

        let mut g = input("<github-webhook-activity>e</github-webhook-activity>");
        g.github_webhooks_enabled = true;
        assert_eq!(
            project_user_text(&g),
            UserTextProjection::GitHubWebhookDeferred
        );
    }

    #[test]
    fn folds_long_plain_prompt_middle_lines() {
        let text = (1..=46)
            .map(|line| format!("line {line}"))
            .collect::<Vec<_>>()
            .join("\n");

        let folded = project_user_prompt_display_lines(&text, false, false);

        assert_eq!(folded.len(), 22);
        assert_eq!(folded[0], UserPromptDisplayLine::Text("line 1".into()));
        assert_eq!(folded[9], UserPromptDisplayLine::Text("line 10".into()));
        assert_eq!(
            folded[10],
            UserPromptDisplayLine::HiddenSeparator {
                hidden_line_count: 26
            }
        );
        assert_eq!(folded[11], UserPromptDisplayLine::Text(String::new()));
        assert_eq!(folded[12], UserPromptDisplayLine::Text("line 37".into()));
        assert_eq!(folded[21], UserPromptDisplayLine::Text("line 46".into()));
    }

    #[test]
    fn verbose_prompt_display_lines_do_not_fold() {
        let text = (1..=20)
            .map(|line| format!("line {line}"))
            .collect::<Vec<_>>()
            .join("\n");

        let verbose = project_user_prompt_display_lines(&text, true, false);

        assert_eq!(verbose.len(), 20);
        assert!(
            verbose
                .iter()
                .all(|line| matches!(line, UserPromptDisplayLine::Text(_)))
        );
    }

    #[test]
    fn transcript_mode_still_folds_long_prompt() {
        let text = (1..=30)
            .map(|line| format!("line {line}"))
            .collect::<Vec<_>>()
            .join("\n");

        let transcript = project_user_prompt_display_lines(&text, false, true);

        assert_eq!(transcript.len(), 22);
        assert_eq!(
            transcript[10],
            UserPromptDisplayLine::HiddenSeparator {
                hidden_line_count: 10
            }
        );
        assert_eq!(transcript[11], UserPromptDisplayLine::Text(String::new()));
    }

    #[test]
    fn hidden_separator_fills_available_width() {
        let separator = format_user_prompt_hidden_separator(38, 60);

        assert_eq!(separator.chars().count(), 60);
        assert!(separator.starts_with("──── (38 lines hidden) ─"));
    }
}
