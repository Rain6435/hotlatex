use thiserror::Error;

use crate::types::FileId;

/// Error type for virtual filesystem operations.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum VfsError {
    /// A path attempted to escape the virtual workspace root or used an absolute prefix.
    #[error("path traversal rejected: {path:?}")]
    PathTraversal {
        /// The offending raw path.
        path: String,
    },

    /// A path could not be normalized into a valid canonical virtual path.
    #[error("invalid virtual path {path:?}: {reason}")]
    InvalidPath {
        /// The offending raw path.
        path: String,
        /// Human-readable reason explaining why the path is invalid.
        reason: &'static str,
    },

    /// Requested file was not found in overlays, mounted files, file provider, or bundle.
    #[error("file not found in VFS: {path:?}")]
    FileNotFound {
        /// Canonical virtual path or formatted identifier.
        path: String,
    },

    /// Provided [`FileId`] is not registered in this [`crate::Vfs`].
    #[error("unknown file id: {file_id}")]
    UnknownFileId {
        /// The unregistered identifier.
        file_id: FileId,
    },

    /// An edit byte range was inverted, out of bounds, or split a UTF-8 code point.
    #[error("invalid byte range {start}..{end} for {file_id} (len {len}): {reason}")]
    InvalidByteRange {
        /// Target file identifier.
        file_id: FileId,
        /// Requested start byte offset.
        start: usize,
        /// Requested end byte offset.
        end: usize,
        /// Current file length in bytes.
        len: usize,
        /// Human-readable reason explaining why the range is invalid.
        reason: &'static str,
    },

    /// Text edit attempted against a file whose current bytes are not valid UTF-8.
    #[error("file {file_id} does not contain valid UTF-8")]
    InvalidUtf8 {
        /// Target file identifier.
        file_id: FileId,
    },

    /// Backing [`crate::FileProvider`] or [`crate::BundleProvider`] failed to read a file.
    #[error("provider error reading {path:?}: {message}")]
    ProviderError {
        /// Canonical virtual path being read.
        path: String,
        /// Provider-supplied error description.
        message: String,
    },

    /// All 20-bit [`FileId`] values supported by `hlx-span::SpanId` have been allocated.
    #[error("file id space exhausted (max {})", FileId::MAX_RAW)]
    FileIdExhausted,
}
