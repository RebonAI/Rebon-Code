//! Text-input widget decision logic.

#![deny(missing_docs)]

pub mod argument_hint;
pub mod full_width_digit;
mod highlight_viewport;
pub mod paste_gate;
pub mod placeholder;
pub mod vim_mode_sync;

pub use argument_hint::{ArgumentHintInput, should_show_argument_hint};
pub use full_width_digit::normalize_full_width_digit;
pub(crate) use highlight_viewport::{
    HighlightViewportInput, TextHighlight, filter_and_remap_highlights,
};
pub use paste_gate::{PasteGateEvent, should_swallow_event};
pub use placeholder::{
    PlaceholderDecision, PlaceholderInput, PlaceholderStyle, render_placeholder,
};
pub use vim_mode_sync::{VimMode, needs_mode_sync};
