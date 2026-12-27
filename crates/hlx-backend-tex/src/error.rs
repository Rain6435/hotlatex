use std::path::PathBuf;

use hlx_backend::BackendError;
use hlx_scene::SceneError;
use hlx_span::SpanError;
use hlx_vfs::VfsError;
use thiserror::Error;

/// Error type for checkpointed TeX bridge operations.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum TexBridgeError {
    /// Returned on non-Unix platforms where POSIX `fork()` checkpointing is unavailable.
    #[error("checkpointed TeX bridge is not supported on this platform")]
    UnsupportedPlatform,

    /// Compilation was requested before opening a root document.
    #[error("no root document has been opened")]
    RootNotOpened,

    /// Compilation was aborted promptly because the cancellation token was signaled.
    #[error("compilation cancelled")]
    Cancelled,

    /// Underlying I/O error on sockets, pipes, or process streams.
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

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

    /// Worker process failed to complete the startup IPC handshake (timeout, crash, or mismatch).
    #[error("TeX worker handshake failed: {reason}")]
    WorkerHandshakeFailed {
        /// Human-readable reason for the handshake failure.
        reason: String,
    },

    /// Protocol version magic mismatch during worker handshake.
    #[error("protocol handshake mismatch: expected `{expected}`, got `{actual}`")]
    HandshakeMismatch {
        /// Expected handshake magic token.
        expected: String,
        /// Received handshake magic token.
        actual: String,
    },

    /// Malformed or unexpected wire protocol frame.
    #[error("protocol error: {0}")]
    Protocol(String),

    /// Failed to spawn the configured TeX worker executable.
    #[error("failed to spawn TeX worker: {0}")]
    WorkerSpawn(String),

    /// Worker process terminated unexpectedly.
    #[error("TeX worker crashed (exit_code={exit_code:?}, signal={signal:?})")]
    WorkerCrashed {
        /// Process exit code, if terminated normally.
        exit_code: Option<i32>,
        /// Terminating POSIX signal number, if killed by a signal.
        signal: Option<i32>,
    },

    /// Failed to signal, monitor, or reap a worker or snapshot process.
    #[error("process control error: {0}")]
    ProcessControl(String),

    /// Error decoding a streaming DVI/XDV byte sequence.
    #[error("XDV parse error at byte offset {offset}: {message}")]
    XdvParse {
        /// Byte offset within the current XDV stream where parsing failed.
        offset: usize,
        /// Human-readable error description.
        message: String,
    },

    /// Error decoding a streaming SyncTeX record.
    #[error("SyncTeX parse error on line {line}: {message}")]
    SyncTexParse {
        /// 1-based line number within the SyncTeX stream.
        line: usize,
        /// Human-readable error description.
        message: String,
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
}

impl TexBridgeError {
    /// Converts this bridge error into the backend-agnostic [`BackendError`] contract.
    #[must_use]
    pub fn into_backend_error(self) -> BackendError {
        match self {
            Self::UnsupportedPlatform => BackendError::UnsupportedPlatform {
                backend: "hlx-backend-tex",
            },
            Self::RootNotOpened => BackendError::RootNotOpened,
            Self::Cancelled => BackendError::Cancelled,
            Self::WorkerNotFound { searched_paths } => {
                BackendError::WorkerNotFound { searched_paths }
            }
            Self::WorkerHandshakeFailed { reason } => {
                BackendError::WorkerHandshakeFailed { reason }
            }
            Self::HandshakeMismatch { expected, actual } => BackendError::WorkerHandshakeFailed {
                reason: format!(
                    "protocol handshake mismatch: expected `{expected}`, got `{actual}`"
                ),
            },
            Self::Vfs(err) => BackendError::Vfs(err),
            Self::Span(err) => BackendError::Span(err),
            Self::Scene(err) => BackendError::Scene(err),
            other => BackendError::BackendFailure(other.to_string()),
        }
    }
}

impl From<TexBridgeError> for BackendError {
    fn from(err: TexBridgeError) -> Self {
        err.into_backend_error()
    }
}
