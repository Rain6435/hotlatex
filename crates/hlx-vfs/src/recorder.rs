use std::collections::BTreeMap;
use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};

use crate::error::VfsError;
use crate::types::{ContentHash, FileId, FileRevision, ResolvedFile};
use crate::vfs::VfsRead;

/// Wrapper around any [`VfsRead`] that records every `(FileId, ContentHash)` accessed.
///
/// Used during compilation passes so the orchestrator can determine precisely which cached
/// artifacts are invalidated when a file changes.
pub struct DependencyRecorder<V> {
    vfs: V,
    recorded: Mutex<BTreeMap<FileId, ContentHash>>,
}

impl<V: fmt::Debug> fmt::Debug for DependencyRecorder<V> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let deps = self.recorded.lock().unwrap_or_else(PoisonError::into_inner);
        f.debug_struct("DependencyRecorder")
            .field("vfs", &self.vfs)
            .field("recorded_count", &deps.len())
            .finish()
    }
}

impl<V: VfsRead> DependencyRecorder<V> {
    /// Wraps `vfs` with an empty dependency log.
    #[must_use]
    pub fn new(vfs: V) -> Self {
        Self {
            vfs,
            recorded: Mutex::new(BTreeMap::new()),
        }
    }

    /// Returns a reference to the wrapped VFS reader.
    #[must_use]
    pub fn vfs(&self) -> &V {
        &self.vfs
    }

    /// Reads `file_id` from the underlying VFS and records `(file_id, hash)`.
    pub fn read(&self, file_id: FileId) -> Result<ResolvedFile, VfsError> {
        let resolved = self.vfs.read(file_id)?;
        self.record(file_id, resolved.hash);
        Ok(resolved)
    }

    /// Reads the raw bytes of `file_id` and records `(file_id, hash)`.
    pub fn read_bytes(&self, file_id: FileId) -> Result<Arc<[u8]>, VfsError> {
        Ok(self.read(file_id)?.bytes)
    }

    /// Computes or retrieves the effective [`ContentHash`] of `file_id` and records it.
    pub fn content_hash(&self, file_id: FileId) -> Result<ContentHash, VfsError> {
        let hash = self.vfs.content_hash(file_id)?;
        self.record(file_id, hash);
        Ok(hash)
    }

    /// Returns a sorted snapshot of all recorded `(FileId, ContentHash)` dependencies.
    #[must_use]
    pub fn dependencies(&self) -> Vec<(FileId, ContentHash)> {
        self.recorded
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .map(|(&id, &hash)| (id, hash))
            .collect()
    }

    /// Returns a cloned map of all recorded dependencies.
    #[must_use]
    pub fn dependency_map(&self) -> BTreeMap<FileId, ContentHash> {
        self.recorded
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Consumes this recorder and returns the recorded dependency map.
    #[must_use]
    pub fn into_dependencies(self) -> BTreeMap<FileId, ContentHash> {
        self.recorded
            .into_inner()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Clears all recorded dependencies.
    pub fn clear(&self) {
        self.recorded
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
    }

    /// Returns `true` if any recorded dependency's hash differs from `current` (or fails to read).
    #[must_use]
    pub fn has_changed(&self, current: &impl VfsRead) -> bool {
        let deps = self.recorded.lock().unwrap_or_else(PoisonError::into_inner);
        deps.iter().any(|(&file_id, &recorded_hash)| {
            current.content_hash(file_id).ok() != Some(recorded_hash)
        })
    }

    fn record(&self, file_id: FileId, hash: ContentHash) {
        self.recorded
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(file_id, hash);
    }
}

impl<V: VfsRead> VfsRead for DependencyRecorder<V> {
    fn file_id(&self, path: &str) -> Result<Option<FileId>, VfsError> {
        self.vfs.file_id(path)
    }

    fn path(&self, file_id: FileId) -> Result<&str, VfsError> {
        self.vfs.path(file_id)
    }

    fn read(&self, file_id: FileId) -> Result<ResolvedFile, VfsError> {
        DependencyRecorder::read(self, file_id)
    }

    fn read_bytes(&self, file_id: FileId) -> Result<Arc<[u8]>, VfsError> {
        DependencyRecorder::read_bytes(self, file_id)
    }

    fn content_hash(&self, file_id: FileId) -> Result<ContentHash, VfsError> {
        DependencyRecorder::content_hash(self, file_id)
    }

    fn revision(&self, file_id: FileId) -> Result<FileRevision, VfsError> {
        self.vfs.revision(file_id)
    }

    fn is_dirty(&self, file_id: FileId) -> Result<bool, VfsError> {
        self.vfs.is_dirty(file_id)
    }
}
