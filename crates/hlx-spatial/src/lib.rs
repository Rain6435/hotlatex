#![forbid(unsafe_code)]
//! Per-page spatial index and dirty-rectangle invalidation for `hotlatex`.
//!
//! All fallible operations in this crate return typed [`SpatialError`] values rather than panicking
//! on out-of-bounds coordinates or invalid query rectangles.

use thiserror::Error;

/// Error type for spatial indexing and lookup operations.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum SpatialError {
    /// Placeholder variant returned while crate functionality is not yet implemented.
    #[error("hlx-spatial operation is not yet implemented")]
    NotImplemented,
}

#[cfg(test)]
mod tests {
    use super::SpatialError;

    #[test]
    fn error_display_is_non_empty() {
        assert!(!SpatialError::NotImplemented.to_string().is_empty());
    }
}
