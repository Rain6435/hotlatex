use hlx_backend::BackendError;
#[cfg(feature = "tex-bridge")]
use hlx_backend_tex::TexBridgeError;
use hlx_pdf_inc::PdfError;
use hlx_scene::SceneError;
use hlx_span::SpanError;
use hlx_spatial::SpatialError;
use hlx_vfs::VfsError;
use thiserror::Error;

/// Error type for high-level engine orchestration operations.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum EngineError {
    /// Operation requires an open root document via [`crate::HotLatexEngine::open_root`].
    #[error("no root document has been opened")]
    DocumentNotOpened,

    /// Engine configuration parameter failed validation.
    #[error("invalid engine configuration: {reason}")]
    InvalidConfig {
        /// Human-readable validation failure reason.
        reason: String,
    },

    /// Compiler backend produced zero pages on initial document compilation.
    #[error("compiler backend produced an empty document scene")]
    EmptyCompileOutput,

    /// Background compilation worker thread terminated unexpectedly.
    #[error("background compilation worker thread terminated")]
    WorkerTerminated,

    /// Error raised by the virtual filesystem.
    #[error("vfs error: {0}")]
    Vfs(#[from] VfsError),

    /// Error raised while updating syntax spans or line indices.
    #[error("span error: {0}")]
    Span(#[from] SpanError),

    /// Error raised while constructing or validating scene IR nodes.
    #[error("scene error: {0}")]
    Scene(#[from] SceneError),

    /// Error raised while updating spatial indices or computing dirty rectangles.
    #[error("spatial error: {0}")]
    Spatial(#[from] SpatialError),

    /// Error raised by the incremental PDF session or compliance compactor.
    #[error("pdf error: {0}")]
    Pdf(#[from] PdfError),

    /// Error raised by the active compiler backend.
    #[error("backend error: {0}")]
    Backend(#[from] BackendError),

    /// Error raised while initializing the checkpointed TeX bridge backend.
    #[cfg(feature = "tex-bridge")]
    #[error("tex bridge error: {0}")]
    TexBridge(#[from] TexBridgeError),
}
