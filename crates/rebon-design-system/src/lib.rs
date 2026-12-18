//! # rebon-design-system
//!
//! Pure logic for the terminal UI design system: theme palettes, platform
//! shortcut formatting, and shared UI glyphs. No IO and no dependencies.

pub mod list_item;
pub mod shortcut_hint;
pub mod theme;

pub use shortcut_hint::{
    ShortcutHint, format_shortcut_for_current_platform, format_shortcut_hint,
    format_shortcut_spaced_for_current_platform,
};
pub use theme::{Theme, ThemeName, get_theme};
