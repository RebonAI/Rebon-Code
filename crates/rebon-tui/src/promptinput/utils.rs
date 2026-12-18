//! Small prompt-input helpers: UTF-8 boundary cursor clamping.

/// Clamp a byte cursor to the nearest UTF-8 character boundary at or before it.
pub fn clamp_cursor_offset(input: &str, requested: usize) -> usize {
    let mut cursor = requested.min(input.len());
    while cursor > 0 && !input.is_char_boundary(cursor) {
        cursor -= 1;
    }
    cursor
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
    }
}
