#![deny(unsafe_op_in_unsafe_fn)]
//! Stable C ABI (`extern "C"`) bindings for `hotlatex`.
//!
//! All future `extern "C"` entrypoints must validate pointers, catch panics at the FFI boundary,
//! and document every `unsafe` block with a `// SAFETY:` justification comment.

use thiserror::Error;

/// Error type for internal FFI boundary operations.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum FfiError {
    /// Placeholder variant returned while crate functionality is not yet implemented.
    #[error("hlx-ffi operation is not yet implemented")]
    NotImplemented,
}

#[cfg(test)]
mod tests {
    use super::FfiError;

    #[test]
    fn error_display_is_non_empty() {
        assert!(!FfiError::NotImplemented.to_string().is_empty());
    }
}
