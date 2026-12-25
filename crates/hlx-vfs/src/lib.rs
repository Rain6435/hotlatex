#![forbid(unsafe_code)]
//! Virtual filesystem, in-memory overlay tracking, and content hashing for `hotlatex`.
//!
//! All fallible operations in this crate return typed [`VfsError`] values rather than panicking
//! on malformed paths, invalid UTF-8 byte ranges, or missing files.

use thiserror::Error;

/// Error type for virtual filesystem operations.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum VfsError {
    /// Placeholder variant returned while crate functionality is not yet implemented.
    #[error("hlx-vfs operation is not yet implemented")]
    NotImplemented,
}

#[cfg(test)]
mod tests {
    use super::VfsError;

    #[test]
    fn error_display_is_non_empty() {
        assert!(!VfsError::NotImplemented.to_string().is_empty());
    }
}
