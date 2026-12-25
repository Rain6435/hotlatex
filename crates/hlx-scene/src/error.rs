use thiserror::Error;

use crate::resource::{FontId, ImageId};

/// Error type for scene construction, validation, hashing, and diffing operations.
#[derive(Debug, Error, Clone, PartialEq)]
#[non_exhaustive]
pub enum SceneError {
    /// A coordinate, dimension, transform, color channel, or bounding box was invalid.
    #[error("invalid geometry in {context}: {reason}")]
    InvalidGeometry {
        /// Location or primitive where validation failed.
        context: &'static str,
        /// Human-readable reason explaining the failure.
        reason: &'static str,
    },

    /// Scene or resource metadata failed validation.
    #[error("invalid metadata in {context}: {reason}")]
    InvalidMetadata {
        /// Field or structure where validation failed.
        context: &'static str,
        /// Human-readable reason explaining the failure.
        reason: &'static str,
    },

    /// A [`crate::GlyphRun`] referenced a [`FontId`] missing from [`crate::ResourceRegistry`].
    #[error("unknown font id: {font_id}")]
    UnknownFont {
        /// Missing font handle.
        font_id: FontId,
    },

    /// An [`crate::ImageItem`] referenced an [`ImageId`] missing from [`crate::ResourceRegistry`].
    #[error("unknown image id: {image_id}")]
    UnknownImage {
        /// Missing image handle.
        image_id: ImageId,
    },

    /// A `u32` resource identifier space was exhausted.
    #[error("resource id space exhausted for {kind}")]
    ResourceIdExhausted {
        /// Resource kind (e.g., `"font"` or `"image"`).
        kind: &'static str,
    },

    /// Recursive [`crate::GroupItem`] nesting exceeded [`crate::MAX_GROUP_DEPTH`].
    #[error("group nesting depth exceeded maximum of {max_depth}")]
    NestingTooDeep {
        /// Maximum permitted nesting depth.
        max_depth: usize,
    },

    /// A [`crate::DocumentScene`] contained non-contiguous or out-of-order page indices.
    #[error("invalid page order: expected page_index {expected}, found {found}")]
    InvalidPageOrder {
        /// Expected 0-based page index.
        expected: u32,
        /// Actual `page_index` stored on the [`crate::PageScene`].
        found: u32,
    },
}
