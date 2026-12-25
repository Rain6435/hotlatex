#![forbid(unsafe_code)]
//! `CompilerBackend` trait and pure-Rust incremental LaTeX frontend for `hotlatex`.
//!
//! All fallible operations in this crate return typed [`BackendError`] values rather than
//! panicking on malformed LaTeX input or missing resources.

use thiserror::Error;

/// Error type for compiler backend execution operations.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum BackendError {
    /// Placeholder variant returned while crate functionality is not yet implemented.
    #[error("hlx-backend operation is not yet implemented")]
    NotImplemented,
}

#[cfg(test)]
mod tests {
    use super::BackendError;

    #[test]
    fn error_display_is_non_empty() {
        assert!(!BackendError::NotImplemented.to_string().is_empty());
    }
}
