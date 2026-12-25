#![forbid(unsafe_code)]
//! Stable syntax node span identifiers and incremental line/column indexing for `hotlatex`.
//!
//! All fallible operations in this crate return typed [`SpanError`] values rather than panicking
//! on out-of-bounds offsets or invalid UTF-8 boundaries.

use thiserror::Error;

/// Error type for span identifier and source coordinate operations.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum SpanError {
    /// Placeholder variant returned while crate functionality is not yet implemented.
    #[error("hlx-span operation is not yet implemented")]
    NotImplemented,
}

#[cfg(test)]
mod tests {
    use super::SpanError;

    #[test]
    fn error_display_is_non_empty() {
        assert!(!SpanError::NotImplemented.to_string().is_empty());
    }
}
