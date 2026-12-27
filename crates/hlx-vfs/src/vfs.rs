use std::collections::BTreeMap;
use std::fmt;
use std::ops::Range;
use std::sync::Arc;

use crate::error::VfsError;
use crate::path::normalize_virtual_path;
use crate::provider::{BundleProvider, EmptyBundleProvider, EmptyFileProvider, FileProvider};
use crate::types::{ContentHash, EditSummary, FileId, FileRevision, ResolutionTier, ResolvedFile};

#[derive(Debug, Clone)]
struct StoredFile {
    bytes: Arc<[u8]>,
    hash: ContentHash,
}

impl StoredFile {
    fn new(bytes: Arc<[u8]>) -> Self {
        let hash = ContentHash::hash_bytes(&bytes);
        Self { bytes, hash }
    }
}

struct BackingFile {
    bytes: Arc<[u8]>,
    hash: ContentHash,
    tier: ResolutionTier,
}

#[derive(Clone)]
struct VfsState {
    next_file_id: u32,
    path_to_id: BTreeMap<Arc<str>, FileId>,
    id_to_path: BTreeMap<FileId, Arc<str>>,
    revisions: BTreeMap<FileId, FileRevision>,
    overlays: BTreeMap<FileId, StoredFile>,
    mounted: BTreeMap<FileId, StoredFile>,
    file_provider: Arc<dyn FileProvider>,
    bundle_provider: Arc<dyn BundleProvider>,
}

impl fmt::Debug for VfsState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VfsState")
            .field("next_file_id", &self.next_file_id)
            .field("file_count", &self.id_to_path.len())
            .field("overlay_count", &self.overlays.len())
            .field("mounted_count", &self.mounted.len())
            .finish()
    }
}

impl VfsState {
    fn new(file_provider: Arc<dyn FileProvider>, bundle_provider: Arc<dyn BundleProvider>) -> Self {
        Self {
            next_file_id: 1,
            path_to_id: BTreeMap::new(),
            id_to_path: BTreeMap::new(),
            revisions: BTreeMap::new(),
            overlays: BTreeMap::new(),
            mounted: BTreeMap::new(),
            file_provider,
            bundle_provider,
        }
    }

    fn path_for_id(&self, file_id: FileId) -> Result<&str, VfsError> {
        self.id_to_path
            .get(&file_id)
            .map(AsRef::as_ref)
            .ok_or(VfsError::UnknownFileId { file_id })
    }

    fn revision_for_id(&self, file_id: FileId) -> Result<FileRevision, VfsError> {
        self.revisions
            .get(&file_id)
            .copied()
            .ok_or(VfsError::UnknownFileId { file_id })
    }

    fn intern_canonical(&mut self, canonical: String) -> Result<FileId, VfsError> {
        if let Some(&id) = self.path_to_id.get(canonical.as_str()) {
            return Ok(id);
        }
        if self.next_file_id > FileId::MAX_RAW {
            return Err(VfsError::FileIdExhausted);
        }
        let id = FileId::from_raw(self.next_file_id);
        self.next_file_id = self.next_file_id.saturating_add(1);
        let shared: Arc<str> = Arc::from(canonical);
        self.path_to_id.insert(Arc::clone(&shared), id);
        self.id_to_path.insert(id, shared);
        self.revisions.insert(id, FileRevision::INITIAL);
        Ok(id)
    }

    fn bump_revision(&mut self, file_id: FileId) -> Result<(FileRevision, FileRevision), VfsError> {
        let entry = self
            .revisions
            .get_mut(&file_id)
            .ok_or(VfsError::UnknownFileId { file_id })?;
        let old = *entry;
        let new = old.next();
        *entry = new;
        Ok((old, new))
    }

    fn resolve_backing_by_path(
        &self,
        canonical_path: &str,
        existing_id: Option<FileId>,
    ) -> Result<Option<BackingFile>, VfsError> {
        if let Some(id) = existing_id
            && let Some(mounted) = self.mounted.get(&id)
        {
            return Ok(Some(BackingFile {
                bytes: Arc::clone(&mounted.bytes),
                hash: mounted.hash,
                tier: ResolutionTier::Mounted,
            }));
        }

        if let Some(bytes) = self.file_provider.read_file(canonical_path)? {
            let hash = ContentHash::hash_bytes(&bytes);
            return Ok(Some(BackingFile {
                bytes,
                hash,
                tier: ResolutionTier::Mounted,
            }));
        }

        if let Some((hash, bytes)) = self.bundle_provider.read_file(canonical_path)? {
            return Ok(Some(BackingFile {
                bytes,
                hash,
                tier: ResolutionTier::Bundle,
            }));
        }

        Ok(None)
    }

    fn resolve_optional(&self, file_id: FileId) -> Result<Option<ResolvedFile>, VfsError> {
        let path = self.path_for_id(file_id)?;
        let revision = self.revision_for_id(file_id)?;

        // Tier 1: In-memory dirty overlays.
        if let Some(overlay) = self.overlays.get(&file_id) {
            return Ok(Some(ResolvedFile {
                file_id,
                bytes: Arc::clone(&overlay.bytes),
                hash: overlay.hash,
                revision,
                tier: ResolutionTier::Overlay,
            }));
        }

        // Tier 2 (mounted + FileProvider) and Tier 3 (BundleProvider).
        if let Some(backing) = self.resolve_backing_by_path(path, Some(file_id))? {
            return Ok(Some(ResolvedFile {
                file_id,
                bytes: backing.bytes,
                hash: backing.hash,
                revision,
                tier: backing.tier,
            }));
        }

        Ok(None)
    }

    fn resolve_required(&self, file_id: FileId) -> Result<ResolvedFile, VfsError> {
        let path = self.path_for_id(file_id)?;
        match self.resolve_optional(file_id)? {
            Some(resolved) => Ok(resolved),
            None => Err(VfsError::FileNotFound {
                path: path.to_owned(),
            }),
        }
    }

    fn resolve_path_with_tiers(
        &self,
        path: &str,
    ) -> Result<Option<crate::types::ResolvedPath>, VfsError> {
        let canonical = normalize_virtual_path(path)?;
        if let Some(&id) = self.path_to_id.get(canonical.as_str()) {
            return match self.resolve_optional(id)? {
                Some(resolved) => Ok(Some(crate::types::ResolvedPath {
                    file_id: Some(id),
                    hash: resolved.hash,
                    bytes: resolved.bytes,
                    tier: resolved.tier,
                })),
                None => Ok(None),
            };
        }
        match self.resolve_backing_by_path(&canonical, None)? {
            Some(backing) => Ok(Some(crate::types::ResolvedPath {
                file_id: None,
                hash: backing.hash,
                bytes: backing.bytes,
                tier: backing.tier,
            })),
            None => Ok(None),
        }
    }
}

/// Read-only interface implemented by [`Vfs`], [`VfsSnapshot`], and [`crate::DependencyRecorder`].
pub trait VfsRead {
    /// Looks up the [`FileId`] associated with `path`, if registered.
    fn file_id(&self, path: &str) -> Result<Option<FileId>, VfsError>;

    /// Returns the canonical POSIX virtual path for `file_id`.
    fn path(&self, file_id: FileId) -> Result<&str, VfsError>;

    /// Resolves `file_id` across Tier 1 (overlay), Tier 2 (mounted/provider), and Tier 3 (bundle).
    fn read(&self, file_id: FileId) -> Result<ResolvedFile, VfsError>;

    /// Resolves and returns the raw shared byte buffer for `file_id`.
    fn read_bytes(&self, file_id: FileId) -> Result<Arc<[u8]>, VfsError> {
        Ok(self.read(file_id)?.bytes)
    }

    /// Computes or retrieves the effective [`ContentHash`] for `file_id`.
    fn content_hash(&self, file_id: FileId) -> Result<ContentHash, VfsError> {
        Ok(self.read(file_id)?.hash)
    }

    /// Returns the current monotonic [`FileRevision`] for `file_id`.
    fn revision(&self, file_id: FileId) -> Result<FileRevision, VfsError>;

    /// Returns `true` if `file_id` currently has an active in-memory dirty overlay.
    fn is_dirty(&self, file_id: FileId) -> Result<bool, VfsError>;
}

impl<T: VfsRead + ?Sized> VfsRead for &T {
    fn file_id(&self, path: &str) -> Result<Option<FileId>, VfsError> {
        (**self).file_id(path)
    }

    fn path(&self, file_id: FileId) -> Result<&str, VfsError> {
        (**self).path(file_id)
    }

    fn read(&self, file_id: FileId) -> Result<ResolvedFile, VfsError> {
        (**self).read(file_id)
    }

    fn read_bytes(&self, file_id: FileId) -> Result<Arc<[u8]>, VfsError> {
        (**self).read_bytes(file_id)
    }

    fn content_hash(&self, file_id: FileId) -> Result<ContentHash, VfsError> {
        (**self).content_hash(file_id)
    }

    fn revision(&self, file_id: FileId) -> Result<FileRevision, VfsError> {
        (**self).revision(file_id)
    }

    fn is_dirty(&self, file_id: FileId) -> Result<bool, VfsError> {
        (**self).is_dirty(file_id)
    }
}

/// Copy-on-write, memory-first virtual filesystem supporting 3-tier resolution.
///
/// Resolution order:
/// 1. In-memory dirty overlays (unsaved editor buffers).
/// 2. Mounted project files and pluggable [`FileProvider`].
/// 3. Read-only content-addressed [`BundleProvider`].
///
/// Creating a [`VfsSnapshot`] via [`Self::snapshot`] is an `O(1)` `Arc` clone so background
/// compilation threads can inspect revision `R` while foreground edits produce revision `R + 1`.
#[derive(Clone)]
pub struct Vfs {
    state: Arc<VfsState>,
}

impl fmt::Debug for Vfs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Vfs").field("state", &self.state).finish()
    }
}

impl Default for Vfs {
    fn default() -> Self {
        Self::new()
    }
}

impl Vfs {
    /// Creates an empty [`Vfs`] with no-op backing and bundle providers.
    #[must_use]
    pub fn new() -> Self {
        Self::with_providers(Arc::new(EmptyFileProvider), Arc::new(EmptyBundleProvider))
    }

    /// Creates a [`Vfs`] wired to the given pluggable Tier 2 and Tier 3 providers.
    #[must_use]
    pub fn with_providers(
        file_provider: Arc<dyn FileProvider>,
        bundle_provider: Arc<dyn BundleProvider>,
    ) -> Self {
        Self {
            state: Arc::new(VfsState::new(file_provider, bundle_provider)),
        }
    }

    /// Replaces the Tier 2 [`FileProvider`].
    pub fn set_file_provider(&mut self, provider: Arc<dyn FileProvider>) {
        Arc::make_mut(&mut self.state).file_provider = provider;
    }

    /// Replaces the Tier 3 [`BundleProvider`].
    pub fn set_bundle_provider(&mut self, provider: Arc<dyn BundleProvider>) {
        Arc::make_mut(&mut self.state).bundle_provider = provider;
    }

    /// Returns a cheaply cloneable immutable snapshot of the current VFS state.
    #[must_use]
    pub fn snapshot(&self) -> VfsSnapshot {
        VfsSnapshot {
            state: Arc::clone(&self.state),
        }
    }

    /// Normalizes `path` and returns its existing or newly allocated [`FileId`].
    pub fn intern_path(&mut self, path: &str) -> Result<FileId, VfsError> {
        let canonical = normalize_virtual_path(path)?;
        if let Some(&id) = self.state.path_to_id.get(canonical.as_str()) {
            return Ok(id);
        }
        Arc::make_mut(&mut self.state).intern_canonical(canonical)
    }

    /// Ensures `path` exists in at least one resolution tier and returns its [`FileId`].
    pub fn open(&mut self, path: &str) -> Result<FileId, VfsError> {
        let canonical = normalize_virtual_path(path)?;
        if let Some(&id) = self.state.path_to_id.get(canonical.as_str()) {
            if self.state.resolve_optional(id)?.is_some() {
                return Ok(id);
            }
            return Err(VfsError::FileNotFound { path: canonical });
        }

        if self
            .state
            .resolve_backing_by_path(&canonical, None)?
            .is_none()
        {
            return Err(VfsError::FileNotFound { path: canonical });
        }

        Arc::make_mut(&mut self.state).intern_canonical(canonical)
    }

    /// Mounts or updates a Tier 2 in-memory project file at `path`.
    ///
    /// If the file is already mounted with byte-identical content, this is a no-op and does
    /// not bump [`FileRevision`].
    pub fn mount_file(
        &mut self,
        path: &str,
        bytes: impl Into<Arc<[u8]>>,
    ) -> Result<FileId, VfsError> {
        let canonical = normalize_virtual_path(path)?;
        let stored = StoredFile::new(bytes.into());

        if let Some(&existing_id) = self.state.path_to_id.get(canonical.as_str())
            && self
                .state
                .mounted
                .get(&existing_id)
                .is_some_and(|m| m.hash == stored.hash)
        {
            return Ok(existing_id);
        }

        let state = Arc::make_mut(&mut self.state);
        let id = state.intern_canonical(canonical)?;
        let already_existed = state.mounted.contains_key(&id);
        let was_initial_only = !already_existed && !state.overlays.contains_key(&id);
        state.mounted.insert(id, stored);
        if !was_initial_only {
            let _ = state.bump_revision(id)?;
        }
        Ok(id)
    }

    /// Removes a Tier 2 mounted entry for `file_id`.
    ///
    /// Returns `Ok(true)` if a mounted entry was removed, or `Ok(false)` if none existed.
    pub fn unmount_file(&mut self, file_id: FileId) -> Result<bool, VfsError> {
        if !self.state.id_to_path.contains_key(&file_id) {
            return Err(VfsError::UnknownFileId { file_id });
        }
        if !self.state.mounted.contains_key(&file_id) {
            return Ok(false);
        }
        let state = Arc::make_mut(&mut self.state);
        state.mounted.remove(&file_id);
        let _ = state.bump_revision(file_id)?;
        Ok(true)
    }

    /// Replaces the Tier 1 dirty overlay for `file_id` with `bytes`.
    ///
    /// If `file_id` already resolves to byte-identical contents, this is a no-op:
    /// [`FileRevision`] is not bumped and the file is not newly marked dirty.
    pub fn set_overlay(
        &mut self,
        file_id: FileId,
        bytes: impl Into<Arc<[u8]>>,
    ) -> Result<EditSummary, VfsError> {
        let new_file = StoredFile::new(bytes.into());
        let existing = self.state.resolve_optional(file_id)?;

        if let Some(current) = existing {
            if current.hash == new_file.hash {
                return Ok(EditSummary {
                    file_id,
                    old_revision: current.revision,
                    new_revision: current.revision,
                    old_hash: current.hash,
                    new_hash: current.hash,
                    byte_delta: 0,
                    affected_range: 0..current.bytes.len(),
                });
            }

            let old_len = current.bytes.len();
            let byte_delta =
                compute_byte_delta(file_id, old_len, new_file.bytes.len(), 0..old_len)?;
            let state = Arc::make_mut(&mut self.state);
            let (old_revision, new_revision) = state.bump_revision(file_id)?;
            let new_hash = new_file.hash;
            state.overlays.insert(file_id, new_file);
            return Ok(EditSummary {
                file_id,
                old_revision,
                new_revision,
                old_hash: current.hash,
                new_hash,
                byte_delta,
                affected_range: 0..old_len,
            });
        }

        let old_hash = ContentHash::hash_bytes(&[]);
        let byte_delta = compute_byte_delta(file_id, 0, new_file.bytes.len(), 0..0)?;
        let state = Arc::make_mut(&mut self.state);
        let (old_revision, new_revision) = state.bump_revision(file_id)?;
        let new_hash = new_file.hash;
        state.overlays.insert(file_id, new_file);
        Ok(EditSummary {
            file_id,
            old_revision,
            new_revision,
            old_hash,
            new_hash,
            byte_delta,
            affected_range: 0..0,
        })
    }

    /// Clears the Tier 1 dirty overlay for `file_id`, falling back to Tier 2/3.
    ///
    /// Returns `Ok(true)` if an overlay was removed, bumping [`FileRevision`] when the
    /// effective resolved content changes (including becoming absent).
    pub fn clear_overlay(&mut self, file_id: FileId) -> Result<bool, VfsError> {
        if !self.state.id_to_path.contains_key(&file_id) {
            return Err(VfsError::UnknownFileId { file_id });
        }
        let Some(removed_hash) = self.state.overlays.get(&file_id).map(|f| f.hash) else {
            return Ok(false);
        };

        let state = Arc::make_mut(&mut self.state);
        state.overlays.remove(&file_id);
        let new_hash = state.resolve_optional(file_id)?.map(|r| r.hash);
        if new_hash != Some(removed_hash) {
            let _ = state.bump_revision(file_id)?;
        }
        Ok(true)
    }

    /// Applies an incremental UTF-8 text edit to `file_id` within `byte_range`.
    ///
    /// Validates bounds and UTF-8 character boundaries without panicking. If the resulting
    /// bytes are identical to the current file contents, [`FileRevision`] is not bumped and
    /// the file is not marked dirty.
    pub fn apply_edit(
        &mut self,
        file_id: FileId,
        byte_range: Range<usize>,
        replacement: &str,
    ) -> Result<EditSummary, VfsError> {
        let current = self.state.resolve_required(file_id)?;
        let text =
            std::str::from_utf8(&current.bytes).map_err(|_| VfsError::InvalidUtf8 { file_id })?;
        let len = text.len();

        if byte_range.start > byte_range.end {
            return Err(VfsError::InvalidByteRange {
                file_id,
                start: byte_range.start,
                end: byte_range.end,
                len,
                reason: "start exceeds end",
            });
        }
        if byte_range.end > len {
            return Err(VfsError::InvalidByteRange {
                file_id,
                start: byte_range.start,
                end: byte_range.end,
                len,
                reason: "end exceeds file length",
            });
        }
        if !text.is_char_boundary(byte_range.start) {
            return Err(VfsError::InvalidByteRange {
                file_id,
                start: byte_range.start,
                end: byte_range.end,
                len,
                reason: "start is not on a UTF-8 char boundary",
            });
        }
        if !text.is_char_boundary(byte_range.end) {
            return Err(VfsError::InvalidByteRange {
                file_id,
                start: byte_range.start,
                end: byte_range.end,
                len,
                reason: "end is not on a UTF-8 char boundary",
            });
        }

        let replaced_slice = &text[byte_range.start..byte_range.end];
        if replaced_slice == replacement {
            return Ok(EditSummary {
                file_id,
                old_revision: current.revision,
                new_revision: current.revision,
                old_hash: current.hash,
                new_hash: current.hash,
                byte_delta: 0,
                affected_range: byte_range,
            });
        }

        let new_len = len
            .checked_sub(replaced_slice.len())
            .and_then(|v| v.checked_add(replacement.len()))
            .ok_or(VfsError::InvalidByteRange {
                file_id,
                start: byte_range.start,
                end: byte_range.end,
                len,
                reason: "resulting file size overflows usize",
            })?;
        let byte_delta = compute_byte_delta(file_id, len, new_len, byte_range.clone())?;

        let mut updated = String::with_capacity(new_len);
        updated.push_str(&text[..byte_range.start]);
        updated.push_str(replacement);
        updated.push_str(&text[byte_range.end..]);

        let new_file = StoredFile::new(Arc::from(updated.into_bytes()));
        let new_hash = new_file.hash;

        let state = Arc::make_mut(&mut self.state);
        let (old_revision, new_revision) = state.bump_revision(file_id)?;
        state.overlays.insert(file_id, new_file);

        Ok(EditSummary {
            file_id,
            old_revision,
            new_revision,
            old_hash: current.hash,
            new_hash,
            byte_delta,
            affected_range: byte_range,
        })
    }

    /// Looks up the [`FileId`] associated with `path`, if registered.
    pub fn file_id(&self, path: &str) -> Result<Option<FileId>, VfsError> {
        VfsRead::file_id(self, path)
    }

    /// Returns the canonical POSIX virtual path for `file_id`.
    pub fn path(&self, file_id: FileId) -> Result<&str, VfsError> {
        VfsRead::path(self, file_id)
    }

    /// Resolves `file_id` across Tier 1 (overlay), Tier 2 (mounted/provider), and Tier 3 (bundle).
    pub fn read(&self, file_id: FileId) -> Result<ResolvedFile, VfsError> {
        VfsRead::read(self, file_id)
    }

    /// Resolves and returns the raw shared byte buffer for `file_id`.
    pub fn read_bytes(&self, file_id: FileId) -> Result<Arc<[u8]>, VfsError> {
        VfsRead::read_bytes(self, file_id)
    }

    /// Computes or retrieves the effective [`ContentHash`] for `file_id`.
    pub fn content_hash(&self, file_id: FileId) -> Result<ContentHash, VfsError> {
        VfsRead::content_hash(self, file_id)
    }

    /// Returns the current monotonic [`FileRevision`] for `file_id`.
    pub fn revision(&self, file_id: FileId) -> Result<FileRevision, VfsError> {
        VfsRead::revision(self, file_id)
    }

    /// Returns `true` if `file_id` currently has an active in-memory dirty overlay.
    pub fn is_dirty(&self, file_id: FileId) -> Result<bool, VfsError> {
        VfsRead::is_dirty(self, file_id)
    }

    /// Resolves `path` across Tier 1 (overlay), Tier 2 (mounted/`FileProvider`), and Tier 3
    /// (`BundleProvider`) without requiring `path` to be pre-interned as a [`FileId`].
    pub fn resolve_path(&self, path: &str) -> Result<Option<crate::types::ResolvedPath>, VfsError> {
        self.state.resolve_path_with_tiers(path)
    }
}

impl VfsRead for Vfs {
    fn file_id(&self, path: &str) -> Result<Option<FileId>, VfsError> {
        let canonical = normalize_virtual_path(path)?;
        Ok(self.state.path_to_id.get(canonical.as_str()).copied())
    }

    fn path(&self, file_id: FileId) -> Result<&str, VfsError> {
        self.state.path_for_id(file_id)
    }

    fn read(&self, file_id: FileId) -> Result<ResolvedFile, VfsError> {
        self.state.resolve_required(file_id)
    }

    fn revision(&self, file_id: FileId) -> Result<FileRevision, VfsError> {
        self.state.revision_for_id(file_id)
    }

    fn is_dirty(&self, file_id: FileId) -> Result<bool, VfsError> {
        if !self.state.id_to_path.contains_key(&file_id) {
            return Err(VfsError::UnknownFileId { file_id });
        }
        Ok(self.state.overlays.contains_key(&file_id))
    }
}

/// Cheaply cloneable, immutable read snapshot of a [`Vfs`].
#[derive(Clone)]
pub struct VfsSnapshot {
    state: Arc<VfsState>,
}

impl fmt::Debug for VfsSnapshot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VfsSnapshot")
            .field("state", &self.state)
            .finish()
    }
}

impl VfsSnapshot {
    /// Looks up the [`FileId`] associated with `path`, if registered.
    pub fn file_id(&self, path: &str) -> Result<Option<FileId>, VfsError> {
        VfsRead::file_id(self, path)
    }

    /// Returns the canonical POSIX virtual path for `file_id`.
    pub fn path(&self, file_id: FileId) -> Result<&str, VfsError> {
        VfsRead::path(self, file_id)
    }

    /// Resolves `file_id` across Tier 1 (overlay), Tier 2 (mounted/provider), and Tier 3 (bundle).
    pub fn read(&self, file_id: FileId) -> Result<ResolvedFile, VfsError> {
        VfsRead::read(self, file_id)
    }

    /// Resolves and returns the raw shared byte buffer for `file_id`.
    pub fn read_bytes(&self, file_id: FileId) -> Result<Arc<[u8]>, VfsError> {
        VfsRead::read_bytes(self, file_id)
    }

    /// Computes or retrieves the effective [`ContentHash`] for `file_id`.
    pub fn content_hash(&self, file_id: FileId) -> Result<ContentHash, VfsError> {
        VfsRead::content_hash(self, file_id)
    }

    /// Returns the current monotonic [`FileRevision`] for `file_id`.
    pub fn revision(&self, file_id: FileId) -> Result<FileRevision, VfsError> {
        VfsRead::revision(self, file_id)
    }

    /// Returns `true` if `file_id` currently has an active in-memory dirty overlay.
    pub fn is_dirty(&self, file_id: FileId) -> Result<bool, VfsError> {
        VfsRead::is_dirty(self, file_id)
    }

    /// Resolves `path` across Tier 1 (overlay), Tier 2 (mounted/`FileProvider`), and Tier 3
    /// (`BundleProvider`) without requiring `path` to be pre-interned as a [`FileId`].
    pub fn resolve_path(&self, path: &str) -> Result<Option<crate::types::ResolvedPath>, VfsError> {
        self.state.resolve_path_with_tiers(path)
    }
}

impl VfsRead for VfsSnapshot {
    fn file_id(&self, path: &str) -> Result<Option<FileId>, VfsError> {
        let canonical = normalize_virtual_path(path)?;
        Ok(self.state.path_to_id.get(canonical.as_str()).copied())
    }

    fn path(&self, file_id: FileId) -> Result<&str, VfsError> {
        self.state.path_for_id(file_id)
    }

    fn read(&self, file_id: FileId) -> Result<ResolvedFile, VfsError> {
        self.state.resolve_required(file_id)
    }

    fn revision(&self, file_id: FileId) -> Result<FileRevision, VfsError> {
        self.state.revision_for_id(file_id)
    }

    fn is_dirty(&self, file_id: FileId) -> Result<bool, VfsError> {
        if !self.state.id_to_path.contains_key(&file_id) {
            return Err(VfsError::UnknownFileId { file_id });
        }
        Ok(self.state.overlays.contains_key(&file_id))
    }
}

fn compute_byte_delta(
    file_id: FileId,
    old_len: usize,
    new_len: usize,
    range: Range<usize>,
) -> Result<isize, VfsError> {
    let diff = (new_len as i128) - (old_len as i128);
    isize::try_from(diff).map_err(|_| VfsError::InvalidByteRange {
        file_id,
        start: range.start,
        end: range.end,
        len: old_len,
        reason: "byte delta overflows isize",
    })
}
