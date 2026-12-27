use std::path::PathBuf;

use hlx_scene::SceneError;
use hlx_span::SpanError;
use hlx_vfs::{FileId, VfsError};
use thiserror::Error;

/// Error type for compiler backend execution operations.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum BackendError {
    /// Compilation was requested before [`crate::CompilerBackend::open_root`] was called.
    #[error("no root document has been opened")]
    RootNotOpened,

    /// Compilation was aborted promptly because the [`crate::CancelToken`] was signaled.
    #[error("compilation cancelled")]
    Cancelled,

    /// The requested backend is not supported on the current target platform.
    #[error("backend `{backend}` is not supported on this platform")]
    UnsupportedPlatform {
        /// Identifier of the unsupported backend.
        backend: &'static str,
    },

    /// Failed to locate an external TeX worker binary during discovery.
    #[error(
        "TeX worker binary not found (searched: {}); install `texpresso-xetex` on PATH or set `HLX_XETEX_BIN`",
        searched_paths
            .iter()
            .map(|p| p.display().to_string())
            .collect::<Vec<_>>()
            .join(", ")
    )]
    WorkerNotFound {
        /// Candidate filesystem paths inspected during discovery.
        searched_paths: Vec<PathBuf>,
    },

    /// An external TeX worker failed to complete its startup IPC handshake.
    #[error("TeX worker handshake failed: {reason}")]
    WorkerHandshakeFailed {
        /// Human-readable reason for the handshake failure or timeout.
        reason: String,
    },

    /// Error raised by the virtual filesystem.
    #[error("vfs error: {0}")]
    Vfs(#[from] VfsError),

    /// Error raised while maintaining syntax spans or line/column indices.
    #[error("span error: {0}")]
    Span(#[from] SpanError),

    /// Error raised while constructing or validating `hlx-scene` IR nodes.
    #[error("scene error: {0}")]
    Scene(#[from] SceneError),

    /// A source file contained invalid UTF-8 bytes.
    #[error("file {file_id} contains invalid UTF-8")]
    InvalidUtf8 {
        /// Identifier of the offending file.
        file_id: FileId,
    },

    /// The underlying incremental parser failed to initialize.
    #[error("parser initialization failed: {0}")]
    ParserInit(String),

    /// Failed to parse or register an OpenType/TrueType font resource.
    #[error("font error: {0}")]
    FontError(String),

    /// Generic backend failure used by pluggable implementations.
    #[error("backend failure: {0}")]
    BackendFailure(String),
}
