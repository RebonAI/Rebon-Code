//! Theme and text-normalization helpers shared by [`crate::widget`] and
//! [`crate::widget_subtree`].

use crate::projection_render::parse_theme_color;
use ratatui::{
    style::{Color, Modifier, Style},
    text::{Line, Span},
};
use rebon_design_system::theme;
use rebon_render::MetadataLabelProjection;
use rebon_width::WidthStr;

/// Strip any leading `<system-reminder>…</system-reminder>` blocks from `text`.
pub fn strip_leading_system_reminders(text: &str) -> String {
    const CLOSE: &str = "</system-reminder>";
    let mut current = text.trim_start();
    while current.starts_with("<system-reminder>") {
        let Some(end) = current.find(CLOSE) else {
            break;
        };
        current = current[end + CLOSE.len()..].trim_start();
    }
    current.to_string()
}

/// Normalize an assistant text block for display: strip leading
/// system-reminder blocks, then collapse a leaked side-channel
/// `{"summary":"…"}` envelope (see
/// [`rebon_render::summary_envelope`]) to its summary sentence so
/// affected transcripts don't render raw JSON.
pub fn normalize_assistant_display_text(text: &str) -> String {
    let stripped = strip_leading_system_reminders(text);
    rebon_render::summary_envelope::display_text_for_summary_envelope(&stripped)
}

/// Minimal style bag for ratatui message rendering.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MessageRenderTheme {
    /// User gutter / label style.
    pub user: Style,
    /// Assistant gutter / label style (dim).
    pub assistant: Style,
    /// Assistant body text style (normal color).
    pub assistant_text: Style,
    /// Accent used only by assistant markdown links and inline code.
    pub markdown_accent: Style,
    /// System text style.
    pub system: Style,
    /// Dim metadata style.
    pub metadata: Style,
    /// Error style.
    pub error: Style,
    /// Secondary hint style.
    pub hint: Style,
    /// Placeholder style.
    pub placeholder: Style,
}

impl MessageRenderTheme {
    /// Deterministic theme without role colors. The markdown accent keeps a
    /// neutral background so inline code remains visually distinct.
    pub const fn plain() -> Self {
        Self {
            user: Style::new(),
            assistant: Style::new(),
            assistant_text: Style::new(),
            markdown_accent: Style::new().bg(Color::Indexed(236)),
            system: Style::new(),
            metadata: Style::new(),
            error: Style::new(),
            hint: Style::new(),
            placeholder: Style::new(),
        }
    }

    /// Default colored theme derived from the design-system **active**
    /// palette (set via `rebon_design_system::theme::set_active_theme`).
    /// Each field is taken from one palette entry.
    pub fn default_styled() -> Self {
        let t = theme::get_active_theme();
        Self {
            // The `❯` pointer takes the theme's `suggestion` colour.
            user: Style::new()
                .fg(parse_theme_color(t.suggestion))
                .add_modifier(Modifier::BOLD),
            // The `⎿` prefix takes the inactive colour.
            assistant: Style::new().fg(parse_theme_color(t.inactive)),
            // Assistant body text takes the default text colour.
            // Use terminal default (no explicit fg) instead of
            // `Color::Rgb(255,255,255)` — some terminals collapse
            // explicit white to their theme's ANSI "white" which is
            // often a mid-gray on dark themes.
            assistant_text: Style::new(),
            markdown_accent: Style::new().fg(parse_theme_color(t.permission)),
            // System text takes the inactive colour.
            system: Style::new().fg(parse_theme_color(t.inactive)),
            metadata: Style::new().fg(parse_theme_color(t.subtle)),
            error: Style::new()
                .fg(parse_theme_color(t.error))
                .add_modifier(Modifier::BOLD),
            hint: Style::new().fg(parse_theme_color(t.warning)),
            placeholder: Style::new().fg(parse_theme_color(t.autoAccept)),
        }
    }
}

impl Default for MessageRenderTheme {
    fn default() -> Self {
        Self::default_styled()
    }
}

/// Render the transcript metadata line used by `MessageRow`.
pub fn render_metadata_line(
    width: u16,
    timestamp: Option<&MetadataLabelProjection>,
    model: Option<&MetadataLabelProjection>,
    theme: &MessageRenderTheme,
) -> Option<Line<'static>> {
    let mut parts = Vec::new();
    if let Some(timestamp) = timestamp {
        parts.push(timestamp.text.clone());
    }
    if let Some(model) = model {
        parts.push(model.text.clone());
    }
    if parts.is_empty() {
        return None;
    }
    let text = parts.join(" ");
    let text_width = WidthStr::width(text.as_str());
    let padding = width.saturating_sub(text_width as u16) as usize;
    Some(Line::from(vec![
        Span::raw(" ".repeat(padding)),
        Span::styled(text, theme.metadata),
    ]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_assistant_display_text_collapses_summary_envelopes() {
        assert_eq!(
            normalize_assistant_display_text(
                r#"{"summary":"fixed mobile chat refresh when desktop session is paused"}"#
            ),
            "fixed mobile chat refresh when desktop session is paused"
        );
        // Reminder stripping still applies before the envelope check.
        assert_eq!(
            normalize_assistant_display_text(
                "<system-reminder>noise</system-reminder>\n{\"summary\":\"tidy\"}"
            ),
            "tidy"
        );
        // Ordinary answers — including ones that merely mention such
        // JSON — pass through unchanged.
        assert_eq!(
            normalize_assistant_display_text(r#"Done: {"summary":"x"}"#),
            r#"Done: {"summary":"x"}"#
        );
        assert_eq!(normalize_assistant_display_text("plain"), "plain");
    }

    #[test]
    fn child_themes_use_inactive_for_dim_details_in_light_and_dark() {
        for theme_name in [theme::ThemeName::Light, theme::ThemeName::Dark] {
            let palette = theme::get_theme(theme_name);
            let inactive = Style::new().fg(parse_theme_color(palette.inactive));
            let subtle = Style::new().fg(parse_theme_color(palette.subtle));
            let parent = MessageRenderTheme {
                assistant: inactive,
                metadata: subtle,
                ..MessageRenderTheme::plain()
            };

            assert_ne!(inactive, subtle);
            assert_eq!(
                crate::widget_subtree::child_theme_for(&parent).dim,
                inactive
            );
        }
    }

    #[test]
    fn render_metadata_line_right_aligns_timestamp_and_model() {
        let timestamp = MetadataLabelProjection {
            text: "01:23 PM".into(),
            min_width: 8,
        };
        let model = MetadataLabelProjection {
            text: "sonnet".into(),
            min_width: 6,
        };
        let line = render_metadata_line(
            20,
            Some(&timestamp),
            Some(&model),
            &MessageRenderTheme::plain(),
        )
        .unwrap();
        let text = line
            .spans
            .into_iter()
            .map(|span| span.content.to_string())
            .collect::<String>();
        assert!(text.ends_with("01:23 PM sonnet"));
        assert_eq!(text.len(), 20);
    }

    #[test]
    fn metadata_line_formats_timestamp_and_model() {
        let timestamp = Some(MetadataLabelProjection {
            text: "01:23 PM".into(),
            min_width: 8,
        });
        let model = Some(MetadataLabelProjection {
            text: "sonnet".into(),
            min_width: 14,
        });
        let line = render_metadata_line(
            20,
            timestamp.as_ref(),
            model.as_ref(),
            &MessageRenderTheme::plain(),
        )
        .unwrap();
        let text = line
            .spans
            .into_iter()
            .map(|span| span.content.to_string())
            .collect::<String>();
        assert!(text.ends_with("01:23 PM sonnet"));
    }
}
