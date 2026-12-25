#![deny(unsafe_op_in_unsafe_fn)]
//! Unix checkpointed XeTeX/Tectonic bridge backend for `hotlatex`.
//!
//! POSIX process-checkpointing code is gated under `#[cfg(unix)]` so non-Unix targets compile
//! cleanly and report [`TexBridgeError::UnsupportedPlatform`]. Every `unsafe` block introduced in
//! later tasks must carry a `// SAFETY:` justification comment.

use thiserror::Error;

/// Error type for checkpointed TeX bridge operations.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum TexBridgeError {
    /// Returned on non-Unix platforms where POSIX `fork()` checkpointing is unavailable.
    #[error("checkpointed TeX bridge is not supported on this platform")]
    UnsupportedPlatform,
    /// Placeholder variant returned while crate functionality is not yet implemented.
    #[error("hlx-backend-tex operation is not yet implemented")]
    NotImplemented,
}

/// Returns whether the current target supports POSIX checkpointed TeX execution.
#[cfg(unix)]
pub const fn is_platform_supported() -> bool {
    true
}

/// Returns whether the current target supports POSIX checkpointed TeX execution.
#[cfg(not(unix))]
pub const fn is_platform_supported() -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::{TexBridgeError, is_platform_supported};

    #[test]
    fn error_display_is_non_empty() {
        assert!(!TexBridgeError::NotImplemented.to_string().is_empty());
        assert!(!TexBridgeError::UnsupportedPlatform.to_string().is_empty());
    }

    #[test]
    fn platform_support_matches_cfg_unix() {
        assert_eq!(is_platform_supported(), cfg!(unix));
    }
}
