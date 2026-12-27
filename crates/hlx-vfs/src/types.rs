use std::fmt;
use std::ops::Range;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

/// Compact, copyable identifier mapped bidirectionally to a canonical virtual path.
///
/// The numeric range is capped at [`Self::MAX_RAW`] (20 bits) so `hlx-span::SpanId` can pack
/// `(FileId: 20 bits, NodeNumber: 44 bits)` into a single `u64`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[repr(transparent)]
pub struct FileId(pub u32);

impl FileId {
    /// Maximum valid `FileId` value (20-bit unsigned maximum: `2^20 - 1`).
    pub const MAX_RAW: u32 = (1 << 20) - 1;

    /// Constructs a [`FileId`] from its raw `u32` representation.
    #[must_use]
    pub const fn from_raw(raw: u32) -> Self {
        Self(raw)
    }

    /// Returns the raw `u32` representation of this identifier.
    #[must_use]
    pub const fn as_u32(self) -> u32 {
        self.0
    }
}

impl fmt::Display for FileId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "FileId({})", self.0)
    }
}

/// Monotonically increasing version number tracked per [`FileId`].
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
#[repr(transparent)]
pub struct FileRevision(pub u64);

impl FileRevision {
    /// Initial revision assigned when a file is first registered.
    pub const INITIAL: Self = Self(0);

    /// Returns the next monotonic revision value.
    #[must_use]
    pub const fn next(self) -> Self {
        Self(self.0.saturating_add(1))
    }

    /// Returns the raw `u64` revision counter.
    #[must_use]
    pub const fn as_u64(self) -> u64 {
        self.0
    }
}

impl fmt::Display for FileRevision {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "r{}", self.0)
    }
}

/// Deterministic `blake3` digest over a file's raw byte contents.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[repr(transparent)]
pub struct ContentHash(pub [u8; 32]);

impl ContentHash {
    /// Computes the `blake3` content hash for `bytes`.
    #[must_use]
    pub fn hash_bytes(bytes: &[u8]) -> Self {
        Self(*blake3::hash(bytes).as_bytes())
    }

    /// Returns the underlying 32-byte digest.
    #[must_use]
    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// Encodes this digest as a 64-character lowercase hexadecimal string.
    #[must_use]
    pub fn to_hex(&self) -> String {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut out = String::with_capacity(64);
        for &byte in &self.0 {
            out.push(HEX[(byte >> 4) as usize] as char);
            out.push(HEX[(byte & 0x0f) as usize] as char);
        }
        out
    }
}

impl fmt::Debug for ContentHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ContentHash({})", self.to_hex())
    }
}

impl fmt::Display for ContentHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

/// Resolution tier from which a file's effective contents were loaded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ResolutionTier {
    /// Tier 1: In-memory dirty overlay (unsaved editor buffer).
    Overlay,
    /// Tier 2: Mounted project file or pluggable [`crate::FileProvider`].
    Mounted,
    /// Tier 3: Read-only content-addressed [`crate::BundleProvider`].
    Bundle,
}

/// Snapshot of a resolved file read from the virtual filesystem.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedFile {
    /// Stable identifier of the resolved file.
    pub file_id: FileId,
    /// Shared, immutable file byte buffer.
    pub bytes: Arc<[u8]>,
    /// Content hash of `bytes`.
    pub hash: ContentHash,
    /// Current monotonic revision of the file.
    pub revision: FileRevision,
    /// Tier that satisfied the lookup.
    pub tier: ResolutionTier,
}

/// Result of resolving a virtual path across VFS tiers without requiring an interned [`FileId`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedPath {
    /// Interned [`FileId`], if the path was already registered in the VFS.
    pub file_id: Option<FileId>,
    /// Content hash of `bytes`.
    pub hash: ContentHash,
    /// Shared, immutable file byte buffer.
    pub bytes: Arc<[u8]>,
    /// Tier that satisfied the lookup.
    pub tier: ResolutionTier,
}

/// Summary returned after applying an incremental text edit or overlay update.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EditSummary {
    /// Identifier of the edited file.
    pub file_id: FileId,
    /// Revision before the edit.
    pub old_revision: FileRevision,
    /// Revision after the edit (unchanged for no-op edits).
    pub new_revision: FileRevision,
    /// Content hash before the edit.
    pub old_hash: ContentHash,
    /// Content hash after the edit (unchanged for no-op edits).
    pub new_hash: ContentHash,
    /// Signed change in file byte length (`new_len - old_len`).
    pub byte_delta: isize,
    /// Affected byte range in the pre-edit document.
    pub affected_range: Range<usize>,
}

impl EditSummary {
    /// Returns `true` if the edit produced identical file contents and did not bump revision.
    #[must_use]
    pub fn is_noop(&self) -> bool {
        self.old_revision == self.new_revision && self.old_hash == self.new_hash
    }
}
