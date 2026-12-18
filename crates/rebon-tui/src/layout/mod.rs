//! Layout and chrome projection logic — the ratatui-free half of the
//! terminal's frame.

pub mod fullscreen_layout;
pub mod new_messages_pill;
pub mod unseen_divider;

/// Rows of transcript context kept visible above the modal pane's ▔
/// divider.
pub const MODAL_TRANSCRIPT_PEEK: u16 = 2;
