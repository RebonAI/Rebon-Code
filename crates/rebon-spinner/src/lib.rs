//! # rebon-spinner — spinner glyph and glimmer speed helpers
//!
//! Pure helpers for animated spinner glyph selection and shimmer sweep speed.

#![deny(missing_docs)]

mod glyph;
mod shimmer;

pub use glyph::{GlyphPlatform, glyph_for_frame, tool_call_spinner_glyph};
pub use shimmer::{SpinnerMode, glimmer_speed_for_mode};

#[cfg(test)]
mod compatibility {
    #[test]
    fn no_rebon_deps_in_cargo_toml() {
        let cargo = include_str!("../Cargo.toml");
        for line in cargo.lines() {
            let trimmed = line.trim();
            if trimmed.starts_with('#') {
                continue;
            }
            assert!(
                !trimmed.starts_with("rebon-"),
                "unexpected rebon dep in rebon-spinner; found: {line}"
            );
        }
    }
}
