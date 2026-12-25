#![forbid(unsafe_code)]
//! Per-page scene intermediate representation, deterministic hashing, and page diffing.
//!
//! All fallible operations in this crate return typed [`SceneError`] values rather than panicking
//! on malformed geometry or invalid scene metadata.

use thiserror::Error;

/// Error type for scene construction, validation, and diffing operations.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum SceneError {
    /// Placeholder variant returned while crate functionality is not yet implemented.
    #[error("hlx-scene operation is not yet implemented")]
    NotImplemented,
}

#[cfg(test)]
mod tests {
    use super::SceneError;

    #[test]
    fn error_display_is_non_empty() {
        assert!(!SceneError::NotImplemented.to_string().is_empty());
    }
}
