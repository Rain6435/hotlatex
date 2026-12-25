#![forbid(unsafe_code)]
//! Two-speed hot-reload orchestrator for `hotlatex`.
//!
//! Coordinates the virtual filesystem, span index, compiler backend, scene IR, spatial index,
//! incremental PDF session, and renderer. All fallible operations return typed [`EngineError`]
//! values rather than panicking.

use thiserror::Error;

/// Error type for high-level engine orchestration operations.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum EngineError {
    /// Placeholder variant returned while crate functionality is not yet implemented.
    #[error("hlx-engine operation is not yet implemented")]
    NotImplemented,
}

#[cfg(test)]
mod tests {
    use super::EngineError;

    #[test]
    fn error_display_is_non_empty() {
        assert!(!EngineError::NotImplemented.to_string().is_empty());
    }
}
