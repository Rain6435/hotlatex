use hlx_vfs::FileId;
use thiserror::Error;

use crate::span_id::SpanId;

/// Error type for span identifier and source coordinate operations.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum SpanError {
    /// A [`FileId`] exceeded the 20-bit field capacity of [`SpanId`].
    #[error(
        "file id {file_id} exceeds 20-bit SpanId capacity (max {})",
        SpanId::MAX_FILE_ID
    )]
    FileIdOutOfRange {
        /// The out-of-range file identifier.
        file_id: FileId,
    },

    /// A node number was outside the valid 44-bit range `[1, 2^44 - 1]`.
    #[error(
        "node number {node_number} outside valid SpanId range [{}..={}]",
        SpanId::MIN_NODE_NUMBER,
        SpanId::MAX_NODE_NUMBER
    )]
    NodeNumberOutOfRange {
        /// The out-of-range node number.
        node_number: u64,
    },

    /// A byte range was inverted or otherwise invalid.
    #[error("invalid byte range {start}..{end}: {reason}")]
    InvalidByteRange {
        /// Requested start byte offset.
        start: usize,
        /// Requested end byte offset.
        end: usize,
        /// Human-readable reason explaining why the range is invalid.
        reason: &'static str,
    },

    /// A byte offset exceeded the indexed document length.
    #[error("byte offset {offset} out of bounds for length {len}")]
    OffsetOutOfBounds {
        /// Requested byte offset.
        offset: usize,
        /// Indexed document byte length.
        len: usize,
    },

    /// A byte offset fell inside a multi-byte UTF-8 code point.
    #[error("byte offset {offset} is not on a UTF-8 char boundary")]
    InvalidUtf8Boundary {
        /// Offending byte offset.
        offset: usize,
    },

    /// A 0-based line index exceeded the indexed line count.
    #[error("line {line} out of bounds for {line_count} lines")]
    LineOutOfBounds {
        /// Requested 0-based line index.
        line: u32,
        /// Total number of indexed lines.
        line_count: u32,
    },

    /// A column offset exceeded the length of the requested line.
    #[error("column {col} out of bounds on line {line}")]
    ColumnOutOfBounds {
        /// 0-based line index.
        line: u32,
        /// Requested column offset.
        col: u32,
    },

    /// A UTF-16 column offset fell inside a surrogate pair.
    #[error("UTF-16 column {col_utf16} on line {line} splits a surrogate pair")]
    InvalidUtf16Boundary {
        /// 0-based line index.
        line: u32,
        /// Requested 0-based UTF-16 column.
        col_utf16: u32,
    },

    /// A [`SpanId`] was not present in the target [`crate::SpanTable`].
    #[error("unknown span id: {span_id:?}")]
    UnknownSpanId {
        /// The missing span identifier.
        span_id: SpanId,
    },

    /// Two [`SpanId`]s were passed in non-ascending order where `left < right` is required.
    #[error("invalid span order: expected {left:?} < {right:?}")]
    InvalidSpanOrder {
        /// Left bound span identifier.
        left: SpanId,
        /// Right bound span identifier.
        right: SpanId,
    },

    /// Applying a signed byte delta overflowed `usize`.
    #[error("byte offset overflow applying delta {delta} to {offset}")]
    ByteOffsetOverflow {
        /// Base byte offset.
        offset: usize,
        /// Signed byte delta.
        delta: isize,
    },

    /// The 44-bit node numbering space could not accommodate the requested nodes.
    #[error("44-bit SpanId node space exhausted (required {required} nodes)")]
    SpanSpaceExhausted {
        /// Number of nodes requiring unique IDs.
        required: usize,
    },

    /// An integer conversion or depth counter overflowed its storage type.
    #[error("numeric overflow: {reason}")]
    NumericOverflow {
        /// Human-readable description of the overflow.
        reason: &'static str,
    },
}
