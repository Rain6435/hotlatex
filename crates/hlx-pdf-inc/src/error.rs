use hlx_scene::{ContentHash, FontId, ImageId, SceneError};
use thiserror::Error;

/// Error type for incremental PDF construction, page tree management, and resource registries.
#[derive(Debug, Error, Clone, PartialEq)]
#[non_exhaustive]
pub enum PdfError {
    /// Indirect object ID allocator reached its safe maximum (`i32::MAX - 1`).
    #[error("PDF indirect object ID space exhausted")]
    ObjectIdExhausted,

    /// Invalid B-tree branching factor supplied to [`crate::BalancedPageTree`].
    #[error(
        "invalid page tree branching factor: min_children={min_children}, max_children={max_children} (expected min >= 2 and max >= 2 * min)"
    )]
    InvalidBranchingFactor {
        /// Requested minimum child count for non-root branches.
        min_children: usize,
        /// Requested maximum child count for any branch.
        max_children: usize,
    },

    /// Operation would produce an empty PDF document, which ISO 32000-2 §7.7.3 forbids.
    #[error("document must contain at least one page per ISO 32000-2 §7.7.3")]
    EmptyDocument,

    /// Requested page index lies outside the valid range for the operation.
    #[error("page index {page_index} out of bounds for {page_count} pages")]
    PageIndexOutOfBounds {
        /// Requested 0-based page index.
        page_index: usize,
        /// Current number of pages in the tree.
        page_count: usize,
    },

    /// Total page count would exceed `u32::MAX`.
    #[error("page count exceeds u32::MAX")]
    PageCountOverflow,

    /// Structural invariant check failed on the balanced page tree.
    #[error("page tree invariant violation: {reason}")]
    TreeInvariantViolation {
        /// Human-readable description of the broken invariant.
        reason: String,
    },

    /// Supplied font binary could not be safely parsed or lacked required tables.
    #[error("invalid font{}: {reason}", font_id.map(|id| format!(" {id}")).unwrap_or_default())]
    InvalidFont {
        /// Associated scene font handle, if known.
        font_id: Option<FontId>,
        /// Human-readable explanation of the parse or validation error.
        reason: String,
    },

    /// Font handle was not found in the registry.
    #[error("unknown font id: {font_id}")]
    UnknownFont {
        /// Missing font handle.
        font_id: FontId,
    },

    /// Font content hash was not found in the registry.
    #[error("unknown font content hash: {content_hash}")]
    UnknownFontHash {
        /// Missing font content hash.
        content_hash: ContentHash,
    },

    /// Supplied image metadata failed validation.
    #[error("invalid image{}: {reason}", image_id.map(|id| format!(" {id}")).unwrap_or_default())]
    InvalidImage {
        /// Associated scene image handle, if known.
        image_id: Option<ImageId>,
        /// Human-readable explanation of the validation error.
        reason: String,
    },

    /// Image handle was not found in the registry.
    #[error("unknown image id: {image_id}")]
    UnknownImage {
        /// Missing image handle.
        image_id: ImageId,
    },

    /// Image content hash was not found in the registry.
    #[error("unknown image content hash: {content_hash}")]
    UnknownImageHash {
        /// Missing image content hash.
        content_hash: ContentHash,
    },

    /// Error propagated from `hlx-scene`.
    #[error(transparent)]
    Scene(#[from] SceneError),
}
