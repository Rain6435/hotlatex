use std::collections::BTreeMap;
use std::sync::Arc;

use crate::error::VfsError;
use crate::path::normalize_virtual_path;
use crate::types::ContentHash;

/// Pluggable Tier 2 backing store for lazily loading project files without requiring `std::fs`.
pub trait FileProvider: Send + Sync {
    /// Attempts to read the canonical POSIX relative path.
    ///
    /// Returns `Ok(None)` if the file does not exist in this backing store.
    fn read_file(&self, canonical_path: &str) -> Result<Option<Arc<[u8]>>, VfsError>;
}

/// Content-addressed bundle lookup result pairing a file's hash with its shared byte buffer.
pub type BundleEntry = (ContentHash, Arc<[u8]>);

/// Pluggable Tier 3 read-only content-addressed package bundle store (e.g., `.sty`/`.cls` assets).
pub trait BundleProvider: Send + Sync {
    /// Resolves a canonical virtual package path to its content hash, if present.
    fn resolve_hash(&self, canonical_path: &str) -> Option<ContentHash>;

    /// Reads the raw bytes corresponding to `hash`, if available in the bundle.
    fn read_by_hash(&self, hash: ContentHash) -> Result<Option<Arc<[u8]>>, VfsError>;

    /// Convenience helper combining [`Self::resolve_hash`] and [`Self::read_by_hash`].
    fn read_file(&self, canonical_path: &str) -> Result<Option<BundleEntry>, VfsError> {
        let Some(hash) = self.resolve_hash(canonical_path) else {
            return Ok(None);
        };
        match self.read_by_hash(hash)? {
            Some(bytes) => Ok(Some((hash, bytes))),
            None => Ok(None),
        }
    }
}

/// Default no-op [`FileProvider`] containing no files.
#[derive(Debug, Default, Clone, Copy)]
pub struct EmptyFileProvider;

impl FileProvider for EmptyFileProvider {
    fn read_file(&self, _canonical_path: &str) -> Result<Option<Arc<[u8]>>, VfsError> {
        Ok(None)
    }
}

/// Default no-op [`BundleProvider`] containing no package entries.
#[derive(Debug, Default, Clone, Copy)]
pub struct EmptyBundleProvider;

impl BundleProvider for EmptyBundleProvider {
    fn resolve_hash(&self, _canonical_path: &str) -> Option<ContentHash> {
        None
    }

    fn read_by_hash(&self, _hash: ContentHash) -> Result<Option<Arc<[u8]>>, VfsError> {
        Ok(None)
    }
}

/// In-memory, WASM-safe [`FileProvider`] backed by normalized paths.
#[derive(Debug, Default, Clone)]
pub struct MemoryFileProvider {
    files: BTreeMap<String, Arc<[u8]>>,
}

impl MemoryFileProvider {
    /// Creates an empty in-memory file provider.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Inserts or replaces a file at `path` after normalizing it.
    pub fn insert(&mut self, path: &str, bytes: impl Into<Arc<[u8]>>) -> Result<String, VfsError> {
        let canonical = normalize_virtual_path(path)?;
        self.files.insert(canonical.clone(), bytes.into());
        Ok(canonical)
    }

    /// Removes a file at `path` after normalizing it, returning whether it existed.
    pub fn remove(&mut self, path: &str) -> Result<bool, VfsError> {
        let canonical = normalize_virtual_path(path)?;
        Ok(self.files.remove(&canonical).is_some())
    }

    /// Returns the number of stored files.
    #[must_use]
    pub fn len(&self) -> usize {
        self.files.len()
    }

    /// Returns `true` if no files are stored.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }
}

impl FileProvider for MemoryFileProvider {
    fn read_file(&self, canonical_path: &str) -> Result<Option<Arc<[u8]>>, VfsError> {
        Ok(self.files.get(canonical_path).cloned())
    }
}

/// Content-addressed, in-memory, WASM-safe [`BundleProvider`].
///
/// Identical byte payloads share a single stored `Arc<[u8]>` blob keyed by [`ContentHash`].
#[derive(Debug, Default, Clone)]
pub struct MemoryBundleProvider {
    path_to_hash: BTreeMap<String, ContentHash>,
    blobs: BTreeMap<ContentHash, Arc<[u8]>>,
}

impl MemoryBundleProvider {
    /// Creates an empty in-memory bundle provider.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Inserts a package file into the bundle, deduplicating identical byte blobs by hash.
    pub fn insert(
        &mut self,
        path: &str,
        bytes: impl Into<Arc<[u8]>>,
    ) -> Result<ContentHash, VfsError> {
        let canonical = normalize_virtual_path(path)?;
        let data: Arc<[u8]> = bytes.into();
        let hash = ContentHash::hash_bytes(&data);
        self.blobs.entry(hash).or_insert(data);
        self.path_to_hash.insert(canonical, hash);
        Ok(hash)
    }

    /// Returns the number of virtual paths registered in the bundle index.
    #[must_use]
    pub fn path_count(&self) -> usize {
        self.path_to_hash.len()
    }

    /// Returns the number of unique deduplicated blobs stored in the bundle.
    #[must_use]
    pub fn blob_count(&self) -> usize {
        self.blobs.len()
    }
}

impl BundleProvider for MemoryBundleProvider {
    fn resolve_hash(&self, canonical_path: &str) -> Option<ContentHash> {
        self.path_to_hash.get(canonical_path).copied()
    }

    fn read_by_hash(&self, hash: ContentHash) -> Result<Option<Arc<[u8]>>, VfsError> {
        Ok(self.blobs.get(&hash).cloned())
    }
}
