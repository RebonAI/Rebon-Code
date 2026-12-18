//! Spinner glyph dispatch and platform-specific character choices.
//!
//! The twelve spinner frames are the six base characters followed by the
//! same six in reverse, indexed by `frame % 12`. Which six base
//! characters apply depends on the platform / terminal:
//!
//! * Ghostty: `·`, `✢`, `✳`, `✶`, `✻`, `*` — Ghostty renders the sixth glyph
//!   slightly offset, so it uses `*` instead.
//! * macOS: `·`, `✢`, `✳`, `✶`, `✻`, `✽`.
//! * everything else (the linux variant): `·`, `✢`, `*`, `✶`, `✻`, `✽` — the
//!   `*` at index 2 is the only difference from the macOS set.
//!
//! Reading `TERM` and the process platform happens in the caller, which passes
//! a [`GlyphPlatform`].

/// Caller-supplied platform / terminal hint: which of the three base
/// character sets applies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GlyphPlatform {
    /// The terminal is Ghostty.
    Ghostty,
    /// The platform is macOS.
    Darwin,
    /// Anything else (linux, windows, msys, …).
    Other,
}

fn default_characters(platform: GlyphPlatform) -> [&'static str; 6] {
    match platform {
        GlyphPlatform::Ghostty => ["·", "✢", "✳", "✶", "✻", "*"],
        GlyphPlatform::Darwin => ["·", "✢", "✳", "✶", "✻", "✽"],
        GlyphPlatform::Other => ["·", "✢", "*", "✶", "✻", "✽"],
    }
}

fn spinner_frames(platform: GlyphPlatform) -> [&'static str; 12] {
    let base = default_characters(platform);
    [
        base[0], base[1], base[2], base[3], base[4], base[5], base[5], base[4], base[3], base[2],
        base[1], base[0],
    ]
}

/// Pick the spinner glyph for `frame`, wrapping modulo the twelve
/// frames.
pub fn glyph_for_frame(platform: GlyphPlatform, frame: u64) -> &'static str {
    let frames = spinner_frames(platform);
    frames[(frame as usize) % frames.len()]
}

const TOOL_CALL_SPINNER_FRAMES: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
const TOOL_CALL_SPINNER_FRAME_MS: u64 = 80;

fn tool_call_spinner_frame(time_ms: u64) -> usize {
    ((time_ms / TOOL_CALL_SPINNER_FRAME_MS) % TOOL_CALL_SPINNER_FRAMES.len() as u64) as usize
}

/// Return the dedicated Braille spinner glyph for an active tool call.
pub fn tool_call_spinner_glyph(time_ms: u64) -> &'static str {
    TOOL_CALL_SPINNER_FRAMES[tool_call_spinner_frame(time_ms)]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ghostty_glyphs_pinned() {
        assert_eq!(
            default_characters(GlyphPlatform::Ghostty),
            ["·", "✢", "✳", "✶", "✻", "*"]
        );
    }

    #[test]
    fn darwin_glyphs_pinned() {
        assert_eq!(
            default_characters(GlyphPlatform::Darwin),
            ["·", "✢", "✳", "✶", "✻", "✽"]
        );
    }

    #[test]
    fn other_glyphs_pinned() {
        assert_eq!(
            default_characters(GlyphPlatform::Other),
            ["·", "✢", "*", "✶", "✻", "✽"]
        );
    }

    #[test]
    fn spinner_frames_length_is_twelve() {
        assert_eq!(spinner_frames(GlyphPlatform::Darwin).len(), 12);
    }

    #[test]
    fn spinner_frames_first_six_are_forward() {
        let f = spinner_frames(GlyphPlatform::Darwin);
        let base = default_characters(GlyphPlatform::Darwin);
        for i in 0..6 {
            assert_eq!(f[i], base[i]);
        }
    }

    #[test]
    fn spinner_frames_second_six_are_reverse() {
        let f = spinner_frames(GlyphPlatform::Darwin);
        let base = default_characters(GlyphPlatform::Darwin);
        for i in 0..6 {
            assert_eq!(f[6 + i], base[5 - i]);
        }
    }

    #[test]
    fn glyph_for_frame_zero_is_first_char() {
        assert_eq!(glyph_for_frame(GlyphPlatform::Darwin, 0), "·");
    }

    #[test]
    fn glyph_for_frame_six_is_last_char() {
        assert_eq!(glyph_for_frame(GlyphPlatform::Darwin, 6), "✽");
    }

    #[test]
    fn glyph_for_frame_wraps_at_twelve() {
        let g0 = glyph_for_frame(GlyphPlatform::Darwin, 0);
        let g12 = glyph_for_frame(GlyphPlatform::Darwin, 12);
        let g24 = glyph_for_frame(GlyphPlatform::Darwin, 24);
        assert_eq!(g0, g12);
        assert_eq!(g0, g24);
    }

    #[test]
    fn glyph_for_frame_wraparound_large() {
        assert_eq!(
            glyph_for_frame(GlyphPlatform::Darwin, 1000_000_005),
            glyph_for_frame(GlyphPlatform::Darwin, 1000_000_005 % 12),
        );
    }

    #[test]
    fn tool_call_spinner_uses_braille_orbit() {
        let frames = (0..10)
            .map(|frame| tool_call_spinner_glyph(frame * TOOL_CALL_SPINNER_FRAME_MS))
            .collect::<Vec<_>>();
        assert_eq!(frames, ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"]);
    }

    #[test]
    fn tool_call_spinner_holds_and_wraps_frames() {
        assert_eq!(tool_call_spinner_frame(0), 0);
        assert_eq!(tool_call_spinner_frame(79), 0);
        assert_eq!(tool_call_spinner_frame(80), 1);
        assert_eq!(tool_call_spinner_frame(799), 9);
        assert_eq!(tool_call_spinner_frame(800), 0);
        assert_eq!(tool_call_spinner_glyph(800), "⠋");
    }
}
