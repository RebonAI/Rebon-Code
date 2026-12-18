//! Label projection for metadata shown beside an assistant message.

/// Display text plus the minimum width the renderer should reserve for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MetadataLabelProjection {
    /// Final display text.
    pub text: String,
    /// Minimum render width.
    pub min_width: usize,
}
