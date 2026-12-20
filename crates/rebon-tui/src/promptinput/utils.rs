//! 提示输入、粘贴和历史恢复使用统一的光标边界。

/// 将字节偏移向前对齐到完整字素簇，保持与输入框绘制和方向键导航一致。
pub fn clamp_cursor_offset(input: &str, requested: usize) -> usize {
    rebon_width::floor_grapheme_boundary(input, requested)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursor_offset_clamps_past_end() {
        assert_eq!(clamp_cursor_offset("abc", usize::MAX), 3);
        assert_eq!(clamp_cursor_offset("", 7), 0);
    }

    #[test]
    fn cursor_offset_snaps_to_previous_utf8_boundary() {
        assert_eq!(clamp_cursor_offset("你a", 1), 0);
        assert_eq!(clamp_cursor_offset("你a", 2), 0);
        assert_eq!(clamp_cursor_offset("你a", 3), 3);
        assert_eq!(clamp_cursor_offset("你a", 4), 4);
        assert_eq!(clamp_cursor_offset("ae\u{301}b", 2), 1);
        assert_eq!(clamp_cursor_offset("a👩‍💻b", "a👩".len()), 1);
        assert_eq!(clamp_cursor_offset("a\r\nb", 2), 1);
    }
}
