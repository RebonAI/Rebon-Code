//! Pure status behavior helpers — session background hint and shortcut hint data.

#![deny(missing_docs)]

pub mod session_background_hint;
pub mod shortcut_hint;

pub use session_background_hint::{
    BackgroundPressOutcome, SessionBackgroundInputs, session_background_keybinding_active,
    session_background_press,
};
pub use shortcut_hint::KeyboardShortcutHint;
