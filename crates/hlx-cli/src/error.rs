use std::path::PathBuf;

use hlx_engine::EngineError;
use hlx_pdf_inc::ComplianceIssue;
use thiserror::Error;

/// Typed error returned by `hlx-cli` commands and disk patch helpers.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum CliError {
    /// Filesystem I/O failure associated with a specific path.
    #[error("I/O error for `{path}`: {source}")]
    Io {
        /// Path being accessed when the error occurred.
        path: PathBuf,
        /// Underlying OS I/O error.
        #[source]
        source: std::io::Error,
    },

    /// Input source file is not valid UTF-8.
    #[error("file `{path}` is not valid UTF-8: {source}")]
    InvalidUtf8 {
        /// Path of the offending file.
        path: PathBuf,
        /// UTF-8 decoding error.
        #[source]
        source: std::str::Utf8Error,
    },

    /// Input path could not be mapped to a valid virtual path.
    #[error("invalid path `{path}`: {reason}")]
    InvalidPath {
        /// Offending filesystem path.
        path: PathBuf,
        /// Explanation of why the path is invalid.
        reason: String,
    },

    /// Error propagated from [`hlx_engine::HotLatexEngine`].
    #[error(transparent)]
    Engine(#[from] EngineError),

    /// Compilation emitted one or more error diagnostics.
    #[error("compilation failed with {error_count} error(s)")]
    CompileFailed {
        /// Number of error-severity diagnostics emitted.
        error_count: usize,
    },

    /// Export failed PDF/A-4 or PDF/UA-2 compliance validation.
    #[error("export failed compliance checks for profile `{profile}`")]
    ComplianceFailed {
        /// Selected export profile name.
        profile: String,
        /// Detailed list of compliance violations reported by the compactor.
        issues: Vec<ComplianceIssue>,
    },

    /// Attempted to append an incremental PDF patch at a mismatched byte offset.
    #[error("patch base offset mismatch: expected {expected}, got {actual}")]
    PatchOffsetMismatch {
        /// Current byte length of the PDF on disk.
        expected: u64,
        /// `base_byte_offset` carried by the patch.
        actual: u64,
    },

    /// Failed to install the graceful Ctrl-C signal handler.
    #[error("failed to register Ctrl-C handler: {reason}")]
    SignalHandler {
        /// Error detail reported by `ctrlc`.
        reason: String,
    },

    /// Semantic validation error for CLI option values.
    #[error("invalid argument: {reason}")]
    InvalidArgument {
        /// Human-readable reason explaining the invalid argument.
        reason: String,
    },
}
