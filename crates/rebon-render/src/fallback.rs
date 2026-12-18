//! Fallback render projections for a tool use that failed and whose tool has
//! no renderer of its own.

/// Pure display projection for the fallback tool-error row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FallbackToolUseErrorProjection {
    /// Final error text after cleanup and truncation.
    pub error_text: String,
    /// Number of hidden lines beyond the 10-line cap.
    pub hidden_line_count: usize,
    /// Footer hint shown only when hidden lines exist.
    pub footer: Option<String>,
}
