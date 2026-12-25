use thiserror::Error;

/// Error type for spatial indexing, lookup, and dirty-rectangle operations.
#[derive(Debug, Error, Clone, PartialEq)]
#[non_exhaustive]
pub enum SpatialError {
    /// A coordinate, radius, padding, or bounding rectangle was invalid.
    #[error("invalid geometry in {context}: {reason}")]
    InvalidGeometry {
        /// Function or type where validation failed.
        context: &'static str,
        /// Human-readable reason explaining the failure.
        reason: &'static str,
    },

    /// Recursive group nesting exceeded [`hlx_scene::MAX_GROUP_DEPTH`].
    #[error("group nesting depth exceeded maximum of {max_depth}")]
    NestingTooDeep {
        /// Maximum permitted nesting depth.
        max_depth: usize,
    },

    /// A page index was outside the valid range for the requested mutation.
    #[error("page index {page_index} out of bounds for {page_count} pages")]
    PageIndexOutOfBounds {
        /// Requested 0-based page index.
        page_index: u32,
        /// Current number of indexed pages.
        page_count: usize,
    },

    /// Error propagated from `hlx-span` while resolving source locations.
    #[error(transparent)]
    Span(#[from] hlx_span::SpanError),

    /// Error propagated from `hlx-scene` while validating geometry or path bounds.
    #[error(transparent)]
    Scene(#[from] hlx_scene::SceneError),
}
