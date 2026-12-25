#![forbid(unsafe_code)]
//! Incremental tile and page rasterizer for `hotlatex`.
//!
//! All fallible operations in this crate return typed [`RenderError`] values rather than panicking
//! on corrupt PDF bytes or out-of-range page/tile requests.

use thiserror::Error;

/// Error type for PDF rasterization and tile cache operations.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum RenderError {
    /// Placeholder variant returned while crate functionality is not yet implemented.
    #[error("hlx-render operation is not yet implemented")]
    NotImplemented,
}

#[cfg(test)]
mod tests {
    use super::RenderError;

    #[test]
    fn error_display_is_non_empty() {
        assert!(!RenderError::NotImplemented.to_string().is_empty());
    }
}
