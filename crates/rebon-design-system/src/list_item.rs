/// Pointer glyph marking the focused row (`❯`).
pub const POINTER_GLYPH: &str = "❯";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pointer_glyph_pinned() {
        assert_eq!(POINTER_GLYPH, "❯");
    }
}
