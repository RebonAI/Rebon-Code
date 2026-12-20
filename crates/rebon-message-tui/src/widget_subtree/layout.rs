use std::borrow::Cow;

use ratatui::{
    buffer::Buffer,
    layout::{Constraint, Direction, Layout, Rect},
    style::Style,
    text::{Line, Span, Text},
    widgets::{Paragraph, Widget},
};
use rebon_width::{floor_grapheme_boundary, str_width, wrapped_line_ranges};
use unicode_segmentation::{GraphemeCursor, GraphemeIncomplete, UnicodeSegmentation};

/// Gutter label column width (`"● "`, `"◆ "`, `"❯ "` = 2 columns).
pub const GUTTER_WIDTH: u16 = 2;

pub(in crate::widget_subtree) fn gutter_label(prefix: &'static str, style: Style) -> Line<'static> {
    Line::from(Span::styled(format!("{prefix} "), style))
}

pub(in crate::widget_subtree) fn measure_text_height(text: &Text<'static>, width: u16) -> u16 {
    if width == 0 {
        return 0;
    }
    text.lines
        .iter()
        .map(|line| line_row_height(line, width))
        .fold(0, u16::saturating_add)
}

pub(in crate::widget_subtree) fn split_gutter(area: Rect) -> (Rect, Rect) {
    if area.width <= GUTTER_WIDTH {
        (area, Rect::new(area.x, area.y, 0, area.height))
    } else {
        let chunks = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Length(GUTTER_WIDTH), Constraint::Min(0)])
            .split(area);
        (chunks[0], chunks[1])
    }
}

pub(in crate::widget_subtree) fn paint_line_into(
    area: Rect,
    buf: &mut Buffer,
    line: Line<'static>,
) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    paint_text_into(area, buf, Text::from(line));
}

pub(in crate::widget_subtree) fn paint_text_into(
    area: Rect,
    buf: &mut Buffer,
    text: Text<'static>,
) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    Paragraph::new(wrap_terminal_text(text, area.width)).render(area, buf);
}

pub(in crate::widget_subtree) fn line_row_height(line: &Line<'static>, width: u16) -> u16 {
    if width == 0 {
        return 0;
    }
    if !needs_wrap(line, width) {
        return 1;
    }
    wrapped_line_ranges(&line_content(line), usize::from(width))
        .take(usize::from(u16::MAX))
        .count() as u16
}

fn needs_wrap(line: &Line<'_>, width: u16) -> bool {
    let mut used = 0;
    let mut previous = "";
    for span in &line.spans {
        let text = span.content.as_ref();
        if text.is_empty() {
            continue;
        }
        used += str_width(text);
        if used > usize::from(width) || text.contains(['\n', '\r']) {
            return true;
        }
        // Ratatui 按 Span 独立切字素。即使整行放得下，也要合并被样式切断的
        // 重音、变体选择符和 ZWJ 表情。只检查相邻的非空段，无需分配整行。
        if !previous.is_empty()
            && (!text.as_bytes()[0].is_ascii()
                || !previous.as_bytes()[previous.len() - 1].is_ascii())
        {
            let at = previous.len();
            let mut cursor = GraphemeCursor::new(at, at + text.len(), true);
            let mut boundary = cursor.is_boundary(text, at);
            if boundary == Err(GraphemeIncomplete::PreContext(at)) {
                cursor.provide_context(previous, 0);
                boundary = cursor.is_boundary(text, at);
            }
            if boundary != Ok(true) {
                return true;
            }
        }
        previous = text;
    }
    false
}

/// 取出未被 Display 去掉换行符的原始内容，保证样式、链接和公式的字节范围一致。
pub fn line_content<'a>(line: &'a Line<'_>) -> Cow<'a, str> {
    match line.spans.as_slice() {
        [] => Cow::Borrowed(""),
        [span] => Cow::Borrowed(span.content.as_ref()),
        _ => Cow::Owned(
            line.spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect(),
        ),
    }
}

/// 按终端显示列预先拆行，保留样式和对齐信息。正文、链接和公式遮罩共享这些断点。
///
/// Ratatui 的自动换行可能把一个双列字素塞进末尾的一列。先在完整文本上分行，
/// 再映射回样式段，避免同一文本因高亮或链接分段不同而得到不同的行数。
pub fn wrap_terminal_text(mut text: Text<'static>, width: u16) -> Text<'static> {
    if width == 0 {
        return text;
    }
    let Some(first) = text.lines.iter().position(|line| needs_wrap(line, width)) else {
        return text;
    };
    // 常见的短行直接复用，只有确实换行的部分需要新建 Span。
    for (index, line) in text.lines.split_off(first).into_iter().enumerate() {
        if index > 0 && !needs_wrap(&line, width) {
            text.lines.push(line);
            continue;
        }
        let plain = line_content(&line);
        let mut span_end = 0;
        let mut spans = line.spans.iter();
        let mut style = Style::default();
        for range in wrapped_line_ranges(&plain, usize::from(width)) {
            let mut row = Line {
                style: line.style,
                alignment: line.alignment,
                ..Line::default()
            };
            let mut at = range.start;
            while at < range.end {
                while at >= span_end {
                    let span = spans.next().expect("range is within the source line");
                    span_end += span.content.len();
                    style = span.style;
                }
                let mut end = range.end.min(span_end);
                if end < range.end {
                    // 样式边界若位于字素内部，整簇沿用首字符的样式。
                    let boundary = floor_grapheme_boundary(&plain, end);
                    if boundary < end {
                        let symbol = plain[boundary..].graphemes(true).next().unwrap();
                        end = boundary + symbol.len();
                    }
                }
                row.spans
                    .push(Span::styled(plain[at..end].to_owned(), style));
                at = end;
            }
            text.lines.push(row);
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{layout::Alignment, style::Color};

    #[test]
    fn short_styled_rows_keep_composed_glyphs_when_no_wrap_is_needed() {
        let area = Rect::new(0, 0, 40, 1);
        let mut buffer = Buffer::empty(area);
        let red = Style::new().fg(Color::Red);
        let blue = Style::new().fg(Color::Blue);
        let line = Line::from(vec![
            Span::styled("e", red),
            Span::raw(""),
            Span::styled("\u{301}👩", blue),
            Span::styled("\u{200d}", red),
            Span::styled("💻", red),
            Span::styled("x", blue),
        ]);
        assert_eq!(line_row_height(&line, area.width), 1);
        paint_line_into(area, &mut buffer, line);
        assert_eq!(buffer[(0, 0)].symbol(), "e\u{301}");
        assert_eq!(buffer[(0, 0)].fg, Color::Red);
        assert_eq!(buffer[(1, 0)].symbol(), "👩‍💻");
        assert_eq!(buffer[(1, 0)].fg, Color::Blue);
        assert_eq!(buffer[(3, 0)].symbol(), "x");
    }

    #[test]
    fn styled_rows_keep_graphemes_and_alignment_across_narrow_wraps() {
        let red = Style::new().fg(Color::Red);
        let blue = Style::new().fg(Color::Blue);
        let text = Text::from(
            Line::from(vec![
                Span::styled("a👩", red),
                Span::styled("\u{200d}💻中文", blue),
            ])
            .right_aligned(),
        );
        assert_eq!(measure_text_height(&text, 3), 3);
        let wrapped = wrap_terminal_text(text, 3);
        assert_eq!(wrapped.lines[0].to_string(), "a👩‍💻");
        assert_eq!(wrapped.lines[1].to_string(), "中");
        assert_eq!(wrapped.lines[2].to_string(), "文");
        assert_eq!(wrapped.lines[0].spans[0].style, red);
        assert_eq!(wrapped.lines[1].spans[0].style, blue);
        assert!(wrapped
            .lines
            .iter()
            .all(|line| line.alignment == Some(Alignment::Right)));
    }

    #[test]
    fn narrow_terminal_never_drops_a_wide_character_into_the_gutter() {
        let area = Rect::new(1, 1, 3, 4);
        let mut buffer = Buffer::empty(Rect::new(0, 0, 6, 6));
        let text = Text::from("中文👩‍💻ｶﾞ");
        assert_eq!(measure_text_height(&text, area.width), area.height);
        paint_text_into(area, &mut buffer, text);
        for (index, expected) in ["中", "文", "👩‍💻", "ｶﾞ"].into_iter().enumerate() {
            let y = area.y + index as u16;
            assert_eq!(buffer[(area.x, y)].symbol(), expected);
            assert_eq!(buffer[(area.x + 2, y)].symbol(), " ");
            assert_eq!(buffer[(area.right(), y)].symbol(), " ");
        }
    }

    #[test]
    fn embedded_line_breaks_do_not_shift_the_next_styled_span() {
        let accent = Style::new().fg(Color::Red);
        let line = Line::from(vec![Span::raw("A\r\n"), Span::styled("世界", accent)]);
        assert_eq!(line_content(&line), "A\r\n世界");
        assert_eq!(line_row_height(&line, 5), 2);
        let wrapped = wrap_terminal_text(Text::from(line), 5);
        assert_eq!(wrapped.lines[0].to_string(), "A");
        assert_eq!(wrapped.lines[1].to_string(), "世界");
        assert_eq!(wrapped.lines[1].spans[0].style, accent);
    }
}
