// Text width / wrapping helpers
// ---------------------------------------------------------------------------

/// 由实际绘制使用的字素范围计数，避免宽字符在行尾留下的空列导致高度偏小。
pub fn wrap_height(text: &str, width: u16) -> u16 {
    if width == 0 {
        return 1;
    }
    rebon_width::wrapped_line_ranges(text, usize::from(width))
        .take(usize::from(u16::MAX))
        .count() as u16
}

#[cfg(test)]
mod tests {
    use super::wrap_height;

    #[test]
    fn wrap_height_cjk_display_width() {
        assert_eq!(wrap_height("你好", 4), 1);
        assert_eq!(wrap_height("你好", 3), 2);
        assert_eq!(wrap_height("中文汉", 3), 3);
        assert_eq!(wrap_height("ab汉字ab", 3), 4);
    }

    #[test]
    fn wrap_height_accounts_for_word_boundaries_and_empty_rows() {
        assert_eq!(wrap_height("abc def ghi", 6), 3);
        assert_eq!(wrap_height("\n中文汉\n", 3), 5);
        assert_eq!(wrap_height("", 0), 1);
        assert_eq!(wrap_height(&"\n".repeat(70_000), 4), u16::MAX);
    }

    #[test]
    fn wrap_height_emoji_matches_ascii_equivalent() {
        // `🙂🙂` is 4 columns wide; `abcd` is 4 columns wide.
        assert_eq!(wrap_height("🙂🙂", 4), wrap_height("abcd", 4));
    }

    #[test]
    fn wrap_height_combining_marks_are_zero_width() {
        assert_eq!(wrap_height("a\u{0301}", 10), 1);
    }
}
