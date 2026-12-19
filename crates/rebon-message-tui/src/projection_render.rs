//! `ratatui` child-projection renderers and shared theme helpers used by
//! [`crate::widget`] and [`crate::widget_subtree`].

use ratatui::{
    style::{Color, Modifier, Style},
    text::{Line, Span, Text},
};
use rebon_design_system::{format_shortcut_hint, theme};

use rebon_render::{
    assistant_text::{AssistantResponseBlock, AssistantTextMessageProjection},
    compact_summary::CompactSummaryDisplay,
    simple_messages::StatusColor,
    teammate_messages::{TeammateMessageContentDisplay, TeammateRenderable},
    thinking::AssistantThinkingMessageProjection,
    user_text::{
        format_user_prompt_hidden_separator, project_user_prompt_display_lines_for_width,
        UserPromptDisplayLine, UserTextProjection, USER_PROMPT_FOLD_DEFAULT_WIDTH,
    },
};

/// Theme-aware neutral-gray style for fold separators (`──── (N lines hidden) ─`).
/// Light themes need the darker ANSI gray to remain visible on the user-message
/// background; dark themes keep the brighter gray.
pub fn fold_separator_style() -> Style {
    Style::new().fg(fold_separator_color(theme::active_theme_name()))
}

fn fold_separator_color(theme_name: theme::ThemeName) -> Color {
    match theme_name {
        theme::ThemeName::Light
        | theme::ThemeName::LightDaltonized
        | theme::ThemeName::LightAnsi => Color::DarkGray,
        theme::ThemeName::Dark | theme::ThemeName::DarkDaltonized | theme::ThemeName::DarkAnsi => {
            Color::Gray
        }
    }
}

/// Small style bag for child renderers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MessagesRenderTheme {
    /// Primary text.
    pub text: Style,
    /// Secondary/dim text.
    pub dim: Style,
    /// Error text.
    pub error: Style,
    /// Warning text.
    pub warning: Style,
    /// Accent text.
    pub accent: Style,
}

impl MessagesRenderTheme {
    /// Deterministic no-style theme.
    pub const fn plain() -> Self {
        Self {
            text: Style::new(),
            dim: Style::new(),
            error: Style::new(),
            warning: Style::new(),
            accent: Style::new(),
        }
    }

    /// Default colored theme derived from the design-system **active**
    /// palette (set via `rebon_design_system::theme::set_active_theme`).
    pub fn default_styled() -> Self {
        let t = theme::get_active_theme();
        Self {
            text: Style::new(),
            dim: Style::new().fg(parse_theme_color(t.inactive)),
            error: Style::new()
                .fg(parse_theme_color(t.error))
                .add_modifier(Modifier::BOLD),
            warning: Style::new().fg(parse_theme_color(t.warning)),
            accent: Style::new().fg(parse_theme_color(t.suggestion)),
        }
    }
}

impl Default for MessagesRenderTheme {
    fn default() -> Self {
        Self::default_styled()
    }
}

/// Render `CompactSummaryDisplay`.
pub fn render_compact_summary_display(
    display: &CompactSummaryDisplay,
    theme: &MessagesRenderTheme,
) -> Text<'static> {
    let mut lines: Vec<Line<'static>> = Vec::new();

    let title_text = display
        .user_prompt
        .as_deref()
        .unwrap_or(display.title.as_str());
    lines.push(Line::from(Span::styled(
        title_text.to_owned(),
        theme.accent,
    )));

    if !display.file_entries.is_empty() {
        for entry in &display.file_entries {
            let label = if let Some(ref count) = entry.line_count {
                format!("\u{23bf}  Read {} ({count})", entry.path)
            } else {
                format!("\u{23bf}  Referenced file {}", entry.path)
            };
            lines.push(Line::from(Span::styled(label, theme.dim)));
        }
    } else if let Some(ref metadata) = display.metadata_line {
        for l in metadata.lines() {
            lines.push(Line::from(Span::styled(l.to_owned(), theme.dim)));
        }
    }

    if let Some(ref context) = display.context_line {
        lines.push(Line::from(Span::styled(context.clone(), theme.dim)));
    }

    if let Some(ref hint) = display.shortcut_hint {
        lines.push(Line::from(Span::styled(hint.clone(), theme.dim)));
    }

    if let Some(ref text) = display.transcript_text {
        for l in text.lines() {
            lines.push(Line::from(Span::raw(l.to_owned())));
        }
    }

    Text::from(lines)
}

/// Render `UserTextProjection` at the fallback width, for a caller with no
/// terminal to ask.
pub fn render_user_text_projection(
    projection: &UserTextProjection,
    theme: &MessagesRenderTheme,
) -> Text<'static> {
    render_user_text_projection_for_width(projection, theme, USER_PROMPT_FOLD_DEFAULT_WIDTH as u16)
}

/// [`render_user_text_projection`] for a row painted `width` columns wide.
pub fn render_user_text_projection_for_width(
    projection: &UserTextProjection,
    theme: &MessagesRenderTheme,
    width: u16,
) -> Text<'static> {
    match projection {
        UserTextProjection::HiddenNoContent
        | UserTextProjection::HiddenTick
        | UserTextProjection::HiddenLocalCommandCaveat => Text::default(),
        UserTextProjection::Plan { plan_content, .. } => Text::from(
            std::iter::once(Line::from(Span::styled("Plan to implement", theme.accent)))
                .chain(
                    plan_content
                        .lines()
                        .map(|line| Line::from(Span::raw(line.to_owned()))),
                )
                .collect::<Vec<_>>(),
        ),
        UserTextProjection::Interrupted => Text::from(Line::from(Span::styled(
            "[interrupted by user]",
            theme.warning,
        ))),
        UserTextProjection::Prompt {
            text,
            verbose,
            is_transcript_mode,
            ..
        } => Text::from(
            project_user_prompt_display_lines_for_width(
                text,
                *verbose,
                *is_transcript_mode,
                width as usize,
            )
            .into_iter()
            .map(|line| match line {
                UserPromptDisplayLine::Text(line) => Line::from(Span::styled(line, theme.text)),
                UserPromptDisplayLine::HiddenSeparator { hidden_line_count } => {
                    Line::from(Span::styled(
                        format_user_prompt_hidden_separator(hidden_line_count, width as usize),
                        fold_separator_style(),
                    ))
                }
            })
            .collect::<Vec<_>>(),
        ),
        UserTextProjection::Teammate(renderables) => {
            render_teammate_renderables(renderables, theme, width as usize)
        }
        UserTextProjection::TaskNotification(notification) => {
            let style = match notification.color {
                StatusColor::Success => theme.accent,
                StatusColor::Error => theme.error,
                StatusColor::Warning => theme.warning,
                StatusColor::Text => theme.text,
            };
            Text::from(
                notification
                    .summary
                    .lines()
                    .map(|line| Line::from(Span::styled(line.to_owned(), style)))
                    .collect::<Vec<_>>(),
            )
        }
        other => Text::from(Line::from(Span::styled(format!("{other:?}"), theme.dim))),
    }
}

// 通用 child accent 是工具标题的粗体样式，不能为 provider 提示改变它的颜色。
pub(crate) fn provider_switch_lines(
    provider: &str,
    model: &str,
    theme: &MessagesRenderTheme,
) -> [Line<'static>; 2] {
    let provider_style = theme
        .text
        .fg(parse_theme_color(theme::get_active_theme().permission));
    [
        Line::from(vec![
            Span::styled("● ", theme.dim),
            Span::styled("Switched to provider ", theme.text),
            Span::styled(provider.to_owned(), provider_style),
        ]),
        Line::from(Span::styled(format!("  ⎿ Using model {model}"), theme.dim)),
    ]
}

/// One plain teammate message: a header naming the sender, then the body.
///
/// The header is `Message from @handle`, and a summary — the sender's own one
/// line about what it sent — rides on it. The body is what the sender wrote;
/// it folds at `width` when it would otherwise push the conversation answering
/// it off screen, and the fold says how to see the rest.
fn render_user_teammate_plain_content(
    plain: &TeammateMessageContentDisplay,
    theme: &MessagesRenderTheme,
    width: usize,
) -> Vec<Line<'static>> {
    let name_style = if plain.color.is_some() {
        theme.accent
    } else {
        theme.text
    };
    let mut header = vec![
        Span::styled("Message from ", theme.dim),
        Span::styled(
            rebon_render::teammate_messages::sender_label(&plain.display_name),
            name_style,
        ),
    ];
    if let Some(summary) = plain
        .summary
        .as_deref()
        .filter(|summary| !summary.is_empty())
    {
        header.push(Span::styled(format!(": {summary}"), theme.text));
    }
    let body =
        rebon_render::project_teammate_body_lines(&plain.content, plain.is_transcript_mode, width);
    let folded = body
        .iter()
        .any(|line| matches!(line, UserPromptDisplayLine::HiddenSeparator { .. }));
    std::iter::once(Line::from(header))
        .chain(std::iter::once(Line::default()))
        .chain(body.into_iter().map(|line| match line {
            UserPromptDisplayLine::Text(line) => Line::from(Span::styled(line, theme.text)),
            UserPromptDisplayLine::HiddenSeparator { hidden_line_count } => {
                Line::from(Span::styled(
                    format_user_prompt_hidden_separator(hidden_line_count, width),
                    fold_separator_style(),
                ))
            }
        }))
        .chain(folded.then(|| {
            Line::from(Span::styled(
                format_shortcut_hint("ctrl+o", "expand", false, false).plain_text,
                theme.dim,
            ))
        }))
        .collect()
}

/// Render the `TeammateRenderable` list
/// [`rebon_render::teammate_messages::project_user_teammate_messages`]
/// produces: one idle notification, plain message, or plan-approval
/// summary per entry.
fn render_teammate_renderables(
    renderables: &[TeammateRenderable],
    theme: &MessagesRenderTheme,
    width: usize,
) -> Text<'static> {
    let lines: Vec<Line<'static>> = renderables
        .iter()
        .flat_map(|renderable| match renderable {
            TeammateRenderable::IdleNotification {
                display_name,
                status_text,
            } => vec![Line::from(vec![
                Span::styled("Teammate ", theme.dim),
                Span::styled(format!("@{display_name}"), theme.accent),
                Span::styled(format!(" {status_text}"), theme.dim),
            ])],
            TeammateRenderable::Plain(plain) => {
                render_user_teammate_plain_content(plain, theme, width)
            }
            TeammateRenderable::PlanApprovalSummary(summary) => {
                vec![Line::from(Span::styled(summary.clone(), theme.accent))]
            }
            TeammateRenderable::ShutdownSummary(summary) => {
                vec![Line::from(Span::styled(summary.clone(), theme.dim))]
            }
            TeammateRenderable::TaskAssignmentSummary(summary) => {
                vec![Line::from(Span::styled(summary.clone(), theme.text))]
            }
            TeammateRenderable::TaskCompleted { display_name, .. } => vec![Line::from(vec![
                Span::styled("Teammate ", theme.dim),
                Span::styled(format!("@{display_name}"), theme.accent),
                Span::styled(" finished", theme.dim),
            ])],
        })
        .collect();
    Text::from(lines)
}

/// Render `AssistantTextMessageProjection`.
pub fn render_assistant_text_projection(
    projection: &AssistantTextMessageProjection,
    theme: &MessagesRenderTheme,
) -> Text<'static> {
    match projection {
        AssistantTextMessageProjection::Hidden => Text::default(),
        AssistantTextMessageProjection::RateLimit(rate_limit) => Text::from(
            std::iter::once(Line::from(Span::styled(
                rate_limit.text.clone(),
                theme.warning,
            )))
            .chain(
                rate_limit
                    .upsell_message
                    .as_ref()
                    .map(|hint| Line::from(Span::styled(hint.clone(), theme.dim))),
            )
            .collect::<Vec<_>>(),
        ),
        AssistantTextMessageProjection::Response(display) => Text::from(
            display
                .blocks
                .iter()
                .map(|block| render_assistant_response_block(block, theme))
                .collect::<Vec<_>>(),
        ),
        AssistantTextMessageProjection::Markdown(display) => Text::from(
            display
                .markdown
                .lines()
                .map(|line| Line::from(Span::styled(line.to_owned(), theme.text)))
                .collect::<Vec<_>>(),
        ),
    }
}

/// Render `AssistantThinkingMessageProjection`.
pub fn render_assistant_thinking_projection(
    projection: &AssistantThinkingMessageProjection,
    theme: &MessagesRenderTheme,
) -> Text<'static> {
    match projection {
        AssistantThinkingMessageProjection::Hidden => Text::default(),
        AssistantThinkingMessageProjection::Collapsed(display) => {
            let mut lines = vec![Line::from(Span::styled(
                display.markdown.clone(),
                theme.dim,
            ))];
            if display.show_expand_hint {
                lines.push(Line::from(Span::styled(
                    format_shortcut_hint("ctrl+o", "expand", false, false).plain_text,
                    theme.dim,
                )));
            }
            Text::from(lines)
        }
        AssistantThinkingMessageProjection::Expanded(display) => {
            let mut lines = Vec::new();
            if display.show_label {
                lines.push(Line::from(Span::styled(display.label, theme.dim)));
            }
            lines.extend(
                display
                    .markdown
                    .lines()
                    .map(|line| Line::from(Span::styled(line.to_owned(), theme.dim))),
            );
            if display.show_expand_hint {
                lines.push(Line::from(Span::styled(
                    format_shortcut_hint("ctrl+o", "expand", false, false).plain_text,
                    theme.dim,
                )));
            }
            Text::from(lines)
        }
    }
}

fn render_assistant_response_block(
    block: &AssistantResponseBlock,
    theme: &MessagesRenderTheme,
) -> Line<'static> {
    match block {
        AssistantResponseBlock::ErrorLine(line) => {
            Line::from(Span::styled(line.clone(), theme.error))
        }
        AssistantResponseBlock::TextLine(line) => {
            Line::from(Span::styled(line.clone(), theme.text))
        }
        AssistantResponseBlock::DimTextLine(line) => {
            Line::from(Span::styled(line.clone(), theme.dim))
        }
        AssistantResponseBlock::InterruptedByUser => {
            Line::from(Span::styled("[interrupted by user]", theme.warning))
        }
        AssistantResponseBlock::ExpandHint => Line::from(Span::styled(
            format_shortcut_hint("ctrl+o", "expand", false, false).plain_text,
            theme.dim,
        )),
    }
}

/// Parse a design-system color string (`"rgb(r,g,b)"`, `"#hex"`,
/// `"ansi256(n)"`, `"ansi:name"`) into a ratatui `Color`.
/// Falls back to `Color::Reset` on parse failure.
pub fn parse_theme_color(s: &str) -> Color {
    if let Some(inner) = s.strip_prefix("rgb(").and_then(|r| r.strip_suffix(')')) {
        let parts: Vec<&str> = inner.split(',').collect();
        if parts.len() == 3 {
            if let (Ok(r), Ok(g), Ok(b)) = (
                parts[0].trim().parse::<u8>(),
                parts[1].trim().parse::<u8>(),
                parts[2].trim().parse::<u8>(),
            ) {
                return Color::Rgb(r, g, b);
            }
        }
    }
    if let Some(hex) = s.strip_prefix('#') {
        if hex.len() == 6 {
            if let (Ok(r), Ok(g), Ok(b)) = (
                u8::from_str_radix(&hex[0..2], 16),
                u8::from_str_radix(&hex[2..4], 16),
                u8::from_str_radix(&hex[4..6], 16),
            ) {
                return Color::Rgb(r, g, b);
            }
        }
    }
    if let Some(inner) = s.strip_prefix("ansi256(").and_then(|r| r.strip_suffix(')')) {
        if let Ok(n) = inner.trim().parse::<u8>() {
            return Color::Indexed(n);
        }
    }
    if let Some(name) = s.strip_prefix("ansi:") {
        return match name {
            "black" => Color::Black,
            "red" => Color::Red,
            "green" => Color::Green,
            "yellow" => Color::Yellow,
            "blue" => Color::Blue,
            "magenta" => Color::Magenta,
            "cyan" => Color::Cyan,
            "white" => Color::White,
            "blackBright" | "gray" | "grey" => Color::DarkGray,
            "redBright" => Color::LightRed,
            "greenBright" => Color::LightGreen,
            "yellowBright" => Color::LightYellow,
            "blueBright" => Color::LightBlue,
            "magentaBright" => Color::LightMagenta,
            "cyanBright" => Color::LightCyan,
            "whiteBright" => Color::White,
            _ => Color::Reset,
        };
    }
    Color::Reset
}

#[cfg(test)]
mod tests {
    use super::*;
    use rebon_render::{
        assistant_text::{AssistantMarkdownDisplay, AssistantResponseDisplay},
        simple_messages::AgentNotificationDisplay,
        thinking::AssistantThinkingExpandedDisplay,
    };

    fn lines(text: Text<'static>) -> Vec<String> {
        text.lines
            .into_iter()
            .map(|line| {
                line.spans
                    .into_iter()
                    .map(|span| span.content.to_string())
                    .collect::<String>()
            })
            .collect()
    }

    #[test]
    fn fold_separator_gray_contrasts_with_light_and_dark_theme_backgrounds() {
        for theme_name in [
            theme::ThemeName::Light,
            theme::ThemeName::LightDaltonized,
            theme::ThemeName::LightAnsi,
        ] {
            assert_eq!(fold_separator_color(theme_name), Color::DarkGray);
        }

        for theme_name in [
            theme::ThemeName::Dark,
            theme::ThemeName::DarkDaltonized,
            theme::ThemeName::DarkAnsi,
        ] {
            assert_eq!(fold_separator_color(theme_name), Color::Gray);
        }
    }

    #[test]
    fn teammate_plain_renderer_uses_message_header_and_body() {
        let rendered = render_user_text_projection(
            &UserTextProjection::Teammate(vec![TeammateRenderable::Plain(
                TeammateMessageContentDisplay {
                    display_name: "fix-d1-transport".into(),
                    color: Some("blue".into()),
                    content: "D1 complete\nHandoff ready.".into(),
                    summary: Some("ignored summary".into()),
                    is_transcript_mode: false,
                },
            )]),
            &MessagesRenderTheme::plain(),
        );

        assert_eq!(
            lines(rendered),
            vec![
                "Message from @fix-d1-transport: ignored summary",
                "",
                "D1 complete",
                "Handoff ready.",
            ]
        );
    }

    fn long_teammate_plain(is_transcript_mode: bool) -> UserTextProjection {
        let content = (0..40)
            .map(|index| format!("line {index}"))
            .collect::<Vec<_>>()
            .join("\n");
        UserTextProjection::Teammate(vec![TeammateRenderable::Plain(
            TeammateMessageContentDisplay {
                display_name: "repo-qrst".into(),
                color: None,
                content,
                summary: Some("a report".into()),
                is_transcript_mode,
            },
        )])
    }

    #[test]
    fn a_long_teammate_body_folds_in_the_live_view_and_not_in_the_transcript() {
        let live = lines(render_user_text_projection(
            &long_teammate_plain(false),
            &MessagesRenderTheme::plain(),
        ));
        assert_eq!(live[0], "Message from @repo-qrst: a report");
        assert!(
            live.iter()
                .any(|line| line.contains("hidden)") || line.contains("hidden) ─")),
            "the fold separator is on screen: {live:?}"
        );
        assert!(
            live.iter().any(|line| line.contains("expand")),
            "the fold says how to expand: {live:?}"
        );
        assert!(live.len() < 40, "the body was folded: {live:?}");

        let transcript = lines(render_user_text_projection(
            &long_teammate_plain(true),
            &MessagesRenderTheme::plain(),
        ));
        assert_eq!(transcript[0], "Message from @repo-qrst: a report");
        assert!(
            !transcript.iter().any(|line| line.contains("hidden)")),
            "a transcript shows the whole body: {transcript:?}"
        );
        assert!(transcript.len() > 40, "every line survives: {transcript:?}");
    }

    #[test]
    fn a_teammate_body_folds_at_the_width_it_is_painted_at() {
        let narrow = 70u16;
        let wide = 120u16;

        let narrow_lines = lines(render_user_text_projection_for_width(
            &long_teammate_plain(false),
            &MessagesRenderTheme::plain(),
            narrow,
        ));
        let wide_lines = lines(render_user_text_projection_for_width(
            &long_teammate_plain(false),
            &MessagesRenderTheme::plain(),
            wide,
        ));

        let separator = |rendered: &[String]| {
            rendered
                .iter()
                .find(|line| line.contains("hidden)"))
                .cloned()
                .unwrap_or_else(|| panic!("no fold separator in {rendered:?}"))
        };
        let narrow_separator = separator(&narrow_lines);
        let wide_separator = separator(&wide_lines);
        assert_ne!(
            narrow_separator, wide_separator,
            "the separator names how many lines are hidden, which depends on the width"
        );
        for line in narrow_lines.iter().chain(wide_lines.iter()) {
            assert!(
                line.chars().count() <= wide as usize,
                "a row may not be painted wider than the row it is drawn in: {line:?}"
            );
        }
        assert!(
            narrow_separator.chars().count() <= narrow as usize,
            "the separator has to fit the narrow row it is drawn in: {narrow_separator:?}"
        );
    }

    #[test]
    fn a_teammate_summary_joins_the_header_and_a_missing_one_leaves_it_alone() {
        let with_summary = lines(render_user_text_projection(
            &UserTextProjection::Teammate(vec![TeammateRenderable::Plain(
                TeammateMessageContentDisplay {
                    display_name: "repo-qrst".into(),
                    color: None,
                    content: "body".into(),
                    summary: Some("build is green".into()),
                    is_transcript_mode: false,
                },
            )]),
            &MessagesRenderTheme::plain(),
        ));
        assert_eq!(with_summary[0], "Message from @repo-qrst: build is green");

        let without = lines(render_user_text_projection(
            &UserTextProjection::Teammate(vec![TeammateRenderable::Plain(
                TeammateMessageContentDisplay {
                    display_name: "repo-qrst".into(),
                    color: None,
                    content: "body".into(),
                    summary: None,
                    is_transcript_mode: false,
                },
            )]),
            &MessagesRenderTheme::plain(),
        ));
        assert_eq!(without[0], "Message from @repo-qrst");
    }

    #[test]
    fn teammate_idle_notification_renderer_uses_finished_summary() {
        let rendered = render_user_text_projection(
            &UserTextProjection::Teammate(vec![TeammateRenderable::IdleNotification {
                display_name: "epub-native-audit".into(),
                status_text: "finished".into(),
            }]),
            &MessagesRenderTheme::plain(),
        );

        assert_eq!(
            lines(rendered),
            vec!["Teammate @epub-native-audit finished"]
        );
    }

    #[test]
    fn teammate_task_completion_renderer_uses_finished_summary() {
        let rendered = render_user_text_projection(
            &UserTextProjection::Teammate(vec![TeammateRenderable::TaskCompleted {
                display_name: "fix-d1-transport".into(),
                task_id: "7".into(),
                task_subject: Some("Fix transport".into()),
            }]),
            &MessagesRenderTheme::plain(),
        );

        assert_eq!(lines(rendered), vec!["Teammate @fix-d1-transport finished"]);
    }

    #[test]
    fn compact_user_and_assistant_renderers_emit_text() {
        let compact = render_compact_summary_display(
            &CompactSummaryDisplay {
                user_prompt: None,
                title: "Compact summary".into(),
                metadata_line: Some("meta".into()),
                context_line: None,
                shortcut_hint: Some("(ctrl+o)".into()),
                transcript_text: Some("body".into()),
                file_entries: Vec::new(),
            },
            &MessagesRenderTheme::plain(),
        );
        assert!(lines(compact).iter().any(|line| line.contains("body")));

        let user = render_user_text_projection(
            &UserTextProjection::Prompt {
                add_margin: false,
                text: "hello".into(),
                verbose: false,
                is_transcript_mode: false,
                timestamp: None,
            },
            &MessagesRenderTheme::plain(),
        );
        assert_eq!(lines(user), vec!["hello"]);

        let notification = render_user_text_projection(
            &UserTextProjection::TaskNotification(AgentNotificationDisplay {
                summary: "Agent \"研究临时 fixture\" failed".into(),
                color: StatusColor::Error,
                margin_top: 1,
            }),
            &MessagesRenderTheme::plain(),
        );
        assert_eq!(
            lines(notification),
            vec!["Agent \"研究临时 fixture\" failed"]
        );

        let assistant = render_assistant_text_projection(
            &AssistantTextMessageProjection::Markdown(AssistantMarkdownDisplay {
                margin_top: 0,
                background: None,
                dot: None,
                markdown: "answer".into(),
            }),
            &MessagesRenderTheme::plain(),
        );
        assert_eq!(lines(assistant), vec!["answer"]);
    }

    #[test]
    fn response_and_thinking_renderers_emit_expand_hints_and_text() {
        let response = render_assistant_text_projection(
            &AssistantTextMessageProjection::Response(AssistantResponseDisplay {
                height: Some(1),
                blocks: vec![
                    AssistantResponseBlock::ErrorLine("boom".into()),
                    AssistantResponseBlock::ExpandHint,
                ],
            }),
            &MessagesRenderTheme::plain(),
        );
        let rendered = lines(response);
        assert!(rendered.iter().any(|line| line.contains("boom")));
        assert!(rendered.iter().any(|line| line.contains("Ctrl+O")));

        let thinking = render_assistant_thinking_projection(
            &AssistantThinkingMessageProjection::Expanded(AssistantThinkingExpandedDisplay {
                margin_top: 0,
                label: "∴ Thinking…",
                markdown: "step 1".into(),
                padding_left: 2,
                gap: 1,
                width: "100%",
                show_label: false,
                show_expand_hint: false,
            }),
            &MessagesRenderTheme::plain(),
        );
        let rendered = lines(thinking);
        assert!(!rendered.iter().any(|line| line.contains("Thinking")));
        assert!(rendered.iter().any(|line| line.contains("step 1")));
    }
}
