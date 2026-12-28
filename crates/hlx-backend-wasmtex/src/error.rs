use std::path::PathBuf;

use hlx_backend::BackendError;
use hlx_backend_tex::TexBridgeError;
use hlx_vfs::VfsError;
use thiserror::Error;

/// Error type of the WebAssembly TeX backend.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum WasmTexError {
    /// The bundle lacks a file that every document needs, such as an engine.
    #[error("`{name}` is missing in the TeX files at {location}")]
    BundleFileMissing {
        /// Name of the file in the bundle.
        name: String,
        /// Where the bundle is.
        location: String,
    },

    /// A file of the bundle could not be read.
    #[error("cannot read {path}: {source}")]
    BundleIo {
        /// Path of the file.
        path: PathBuf,
        /// Underlying I/O error.
        #[source]
        source: std::io::Error,
    },

    /// A file of the bundle is not what its name or checksum promises.
    #[error("the TeX file `{name}` is damaged: {reason}")]
    BundleCorrupt {
        /// Name of the file in the bundle.
        name: String,
        /// What is wrong with it.
        reason: String,
    },

    /// Wasmtime could not be set up or does not accept an engine.
    #[error("cannot load the TeX engine `{name}`: {reason}")]
    EngineRejected {
        /// Name of the engine's file.
        name: String,
        /// Explanation by Wasmtime.
        reason: String,
    },

    /// TeX read no new line and finished no page for a long time.
    #[error("the document seems to contain an endless loop")]
    Stalled,

    /// One run over the document took longer than allowed.
    #[error("typesetting took longer than {seconds} s")]
    TimeLimit {
        /// The limit.
        seconds: u64,
    },

    /// TeX needs more memory than allowed.
    #[error("the document needs more memory than allowed ({limit} bytes)")]
    MemoryLimit {
        /// The limit in bytes.
        limit: usize,
    },

    /// TeX wrote more than allowed.
    #[error("the document writes more output than allowed ({limit} bytes)")]
    OutputLimit {
        /// The limit in bytes.
        limit: usize,
    },

    /// The document has more pages than allowed.
    #[error("the document has more than {limit} pages")]
    PageLimit {
        /// The limit.
        limit: usize,
    },

    /// The engine broke off in a way that TeX itself does not know.
    #[error("the TeX engine crashed: {0}")]
    Crashed(String),

    /// The engine did something that its host does not expect.
    #[error("the TeX engine does not fit this version of hotlatex: {0}")]
    Protocol(String),

    /// TeX ended without a page.
    #[error("LaTeX produced no pages: {0}")]
    NoPages(String),

    /// Compilation was aborted because its token was cancelled.
    #[error("compilation cancelled")]
    Cancelled,

    /// Error raised by the virtual file system.
    #[error("vfs error: {0}")]
    Vfs(#[from] VfsError),

    /// Error raised while the pages were translated.
    #[error(transparent)]
    Bridge(#[from] TexBridgeError),
}

impl From<WasmTexError> for BackendError {
    fn from(error: WasmTexError) -> Self {
        match error {
            WasmTexError::Cancelled => Self::Cancelled,
            WasmTexError::Vfs(error) => Self::Vfs(error),
            WasmTexError::Bridge(error) => error.into_backend_error(),
            other => Self::BackendFailure(other.to_string()),
        }
    }
}
