use std::fmt;
use std::ops::Range;

use hlx_vfs::FileId;
use serde::{Deserialize, Serialize};

use crate::error::SpanError;

/// Stable 64-bit syntax node identifier packing `(FileId: 20 bits, NodeNumber: 44 bits)`.
///
/// Value `0` ([`Self::DETACHED`]) is reserved for synthetic or generated elements without a
/// source location. For any single [`FileId`], ordering by `SpanId` matches pre-order source
/// document order.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[repr(transparent)]
pub struct SpanId(u64);

impl SpanId {
    /// Reserved identifier for synthetic/detached nodes with no backing source span.
    pub const DETACHED: Self = Self(0);

    /// Number of high bits allocated to [`FileId`].
    pub const FILE_ID_BITS: u32 = 20;

    /// Number of low bits allocated to the hierarchical node number.
    pub const NODE_NUMBER_BITS: u32 = 44;

    /// Maximum encodable [`FileId`] value (`2^20 - 1`).
    pub const MAX_FILE_ID: u32 = (1 << Self::FILE_ID_BITS) - 1;

    /// Minimum valid node number for non-detached spans.
    pub const MIN_NODE_NUMBER: u64 = 1;

    /// Maximum valid node number for non-detached spans (`2^44 - 1`).
    pub const MAX_NODE_NUMBER: u64 = (1u64 << Self::NODE_NUMBER_BITS) - 1;

    const NODE_NUMBER_MASK: u64 = Self::MAX_NODE_NUMBER;

    /// Packs `(file_id, node_number)` into a validated [`SpanId`].
    pub fn new(file_id: FileId, node_number: u64) -> Result<Self, SpanError> {
        let raw_file_id = file_id.as_u32();
        if raw_file_id > Self::MAX_FILE_ID {
            return Err(SpanError::FileIdOutOfRange { file_id });
        }
        if !(Self::MIN_NODE_NUMBER..=Self::MAX_NODE_NUMBER).contains(&node_number) {
            return Err(SpanError::NodeNumberOutOfRange { node_number });
        }
        let packed = (u64::from(raw_file_id) << Self::NODE_NUMBER_BITS) | node_number;
        Ok(Self(packed))
    }

    /// Returns `true` if this span is [`Self::DETACHED`].
    #[must_use]
    pub const fn is_detached(self) -> bool {
        self.0 == 0
    }

    /// Extracts the packed [`FileId`], or `None` if this span is [`Self::DETACHED`].
    #[must_use]
    pub const fn file_id(self) -> Option<FileId> {
        if self.is_detached() {
            None
        } else {
            Some(FileId::from_raw((self.0 >> Self::NODE_NUMBER_BITS) as u32))
        }
    }

    /// Extracts the 44-bit hierarchical node number (`0` for [`Self::DETACHED`]).
    #[must_use]
    pub const fn node_number(self) -> u64 {
        self.0 & Self::NODE_NUMBER_MASK
    }

    /// Returns the raw packed `u64` representation.
    #[must_use]
    pub const fn into_raw(self) -> u64 {
        self.0
    }

    /// Reconstructs a [`SpanId`] from its raw packed `u64` value.
    #[must_use]
    pub const fn from_raw(raw: u64) -> Self {
        Self(raw)
    }
}

impl Default for SpanId {
    fn default() -> Self {
        Self::DETACHED
    }
}

impl fmt::Debug for SpanId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.is_detached() {
            f.write_str("SpanId(DETACHED)")
        } else {
            write!(
                f,
                "SpanId(file={}, node={})",
                self.0 >> Self::NODE_NUMBER_BITS,
                self.node_number()
            )
        }
    }
}

/// Validated half-open byte range `[start, end)` within a source file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct ByteRange {
    /// Inclusive start byte offset.
    pub start: usize,
    /// Exclusive end byte offset (`end >= start`).
    pub end: usize,
}

impl ByteRange {
    /// Constructs a validated [`ByteRange`], returning an error if `start > end`.
    pub fn new(start: usize, end: usize) -> Result<Self, SpanError> {
        if start > end {
            return Err(SpanError::InvalidByteRange {
                start,
                end,
                reason: "start exceeds end",
            });
        }
        Ok(Self { start, end })
    }

    /// Returns the byte length of this range.
    #[must_use]
    pub const fn len(self) -> usize {
        self.end - self.start
    }

    /// Returns `true` if `start == end`.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.start == self.end
    }

    /// Returns `true` if `start <= offset < end`.
    #[must_use]
    pub const fn contains_offset(self, offset: usize) -> bool {
        self.start <= offset && offset < self.end
    }

    /// Returns `true` if `start <= offset <= end`.
    #[must_use]
    pub const fn contains_inclusive(self, offset: usize) -> bool {
        self.start <= offset && offset <= self.end
    }

    /// Converts this range into a standard [`Range<usize>`].
    #[must_use]
    pub const fn to_range(self) -> Range<usize> {
        self.start..self.end
    }
}

impl TryFrom<Range<usize>> for ByteRange {
    type Error = SpanError;

    fn try_from(value: Range<usize>) -> Result<Self, Self::Error> {
        Self::new(value.start, value.end)
    }
}

impl From<ByteRange> for Range<usize> {
    fn from(value: ByteRange) -> Self {
        value.to_range()
    }
}

/// 0-based line and column coordinates with both UTF-8 byte and UTF-16 code unit columns.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct LineCol {
    /// 0-based line index.
    pub line: u32,
    /// 0-based UTF-8 byte column within `line`.
    pub col_utf8: u32,
    /// 0-based UTF-16 code unit column within `line`.
    pub col_utf16: u32,
}

/// Full resolved source coordinate combining file identity, line/columns, and byte offset.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SourceLocation {
    /// File containing this location.
    pub file_id: FileId,
    /// 0-based line index.
    pub line: u32,
    /// 0-based UTF-8 byte column within `line`.
    pub col_utf8: u32,
    /// 0-based UTF-16 code unit column within `line`.
    pub col_utf16: u32,
    /// 0-based byte offset from the start of the file.
    pub byte_offset: usize,
}
