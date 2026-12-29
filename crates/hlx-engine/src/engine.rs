use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::ops::{Range, RangeInclusive};
use std::sync::{Arc, RwLock};

use hlx_backend::{
    BackendError, CancelToken, CompileOutput, CompilerBackend, Diagnostic, DiagnosticCode,
    FontSlot, RustIncrementalBackend, Severity, builtin_font_bytes,
};
#[cfg(feature = "tex-bridge")]
use hlx_backend_tex::CheckpointedTexBackend;
use hlx_pdf_inc::{ExportConfig, IncrementalPdfSession, RevisionPatch};
use hlx_scene::{
    ContentHash, DocumentDiff, DocumentProperties, DocumentScene, PageScene, Point, Rect,
    ResourceRegistry, SceneItem, SceneKind, StructTag, diff_page_lists,
};
use hlx_span::{LineIndex, SpanId, SpanTable};
use hlx_spatial::{
    DocumentSpatialIndex, ForwardLookupOptions, MatchConfidence, PdfLocation, SourceHit,
    compute_dirty_rects,
};
use hlx_vfs::{EditSummary, FileId, FileProvider, Vfs};

use crate::clock::Clock;
use crate::config::{BackendKind, EngineConfig};
use crate::error::EngineError;
use crate::events::{EditTicket, EngineEvent, EngineMetrics, InitialBuild};
use crate::source_target::{self, Layout, SourceTarget};

#[cfg(not(target_arch = "wasm32"))]
use std::time::Duration;

#[cfg(not(target_arch = "wasm32"))]
use crate::worker::{WorkerHandle, WorkerMessage, WorkerSpawnParams};

type EventCallback = Box<dyn Fn(&EngineEvent) + Send + 'static>;

#[derive(Debug, Default)]
struct SpatialSnapshot {
    index: DocumentSpatialIndex,
    sources: BTreeMap<FileId, (SpanTable, LineIndex)>,
}

/// Top-level stateful two-speed hot-reload orchestrator for `hotlatex`.
///
/// Wires together [`Vfs`], `hlx-span`, any [`CompilerBackend`], [`DocumentScene`],
/// [`DocumentSpatialIndex`], and [`IncrementalPdfSession`] behind a clean embeddable API.
///
/// Supports both:
/// - **Deterministic single-threaded execution** (`compile_viewport_now`,
///   `drive_background_convergence`, `step_sync`), ideal for tests, benchmarks, and WASM hosts.
/// - **Background worker execution** on native targets (`EngineConfig::enable_background_worker = true`),
///   polling events via `poll_events` or `wait_for_events`.
pub struct HotLatexEngine {
    config: EngineConfig,
    vfs: Vfs,
    backend: Option<Box<dyn CompilerBackend>>,
    #[cfg(not(target_arch = "wasm32"))]
    worker: Option<WorkerHandle>,
    root_file: Option<FileId>,
    tracked_files: BTreeSet<FileId>,
    mounted_blobs: BTreeMap<ContentHash, Arc<[u8]>>,
    live_line_indices: BTreeMap<FileId, LineIndex>,
    viewport: RangeInclusive<u32>,
    active_cancel: CancelToken,
    edit_revision: u64,
    pending_edits: Vec<EditSummary>,
    pending_vfs_changes: Vec<FileId>,
    viewport_dirty: bool,
    background_dirty: bool,
    pdf_session: IncrementalPdfSession,
    current_doc: Option<DocumentScene>,
    /// Backend pages that `current_doc` holds copies of, to recognize them without comparing.
    committed_pages: Vec<Arc<PageScene>>,
    spatial_snapshot: Arc<RwLock<SpatialSnapshot>>,
    last_diagnostics: Vec<Diagnostic>,
    events: Vec<EngineEvent>,
    callbacks: Vec<EventCallback>,
    metrics: EngineMetrics,
    initialized: bool,
}

impl fmt::Debug for HotLatexEngine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HotLatexEngine")
            .field("config", &self.config)
            .field("root_file", &self.root_file)
            .field("viewport", &self.viewport)
            .field("edit_revision", &self.edit_revision)
            .field("viewport_dirty", &self.viewport_dirty)
            .field("background_dirty", &self.background_dirty)
            .field("initialized", &self.initialized)
            .field("page_count", &self.page_count())
            .field("revision_count", &self.revision_count())
            .field("metrics", &self.metrics)
            .finish()
    }
}

impl HotLatexEngine {
    /// Creates a new [`HotLatexEngine`] with the backend selected by `config.backend_kind`.
    pub fn new(config: EngineConfig) -> Result<Self, EngineError> {
        config.validate()?;
        let backend = Self::create_backend(&config.backend_kind)?;
        Self::with_backend(config, backend)
    }

    /// Creates a new [`HotLatexEngine`] using a caller-supplied [`CompilerBackend`].
    pub fn with_backend(
        config: EngineConfig,
        backend: Box<dyn CompilerBackend>,
    ) -> Result<Self, EngineError> {
        config.validate()?;
        let seed = config.doc_seed.unwrap_or([0u8; 16]);
        let mut pdf_session = IncrementalPdfSession::new(config.pdf_version, seed);
        preload_builtin_fonts(&mut pdf_session);

        Ok(Self {
            config,
            vfs: Vfs::new(),
            backend: Some(backend),
            #[cfg(not(target_arch = "wasm32"))]
            worker: None,
            root_file: None,
            tracked_files: BTreeSet::new(),
            mounted_blobs: BTreeMap::new(),
            live_line_indices: BTreeMap::new(),
            viewport: 0..=0,
            active_cancel: CancelToken::new(),
            edit_revision: 0,
            pending_edits: Vec::new(),
            pending_vfs_changes: Vec::new(),
            viewport_dirty: false,
            background_dirty: false,
            pdf_session,
            current_doc: None,
            committed_pages: Vec::new(),
            spatial_snapshot: Arc::new(RwLock::new(SpatialSnapshot::default())),
            last_diagnostics: Vec::new(),
            events: Vec::new(),
            callbacks: Vec::new(),
            metrics: EngineMetrics::default(),
            initialized: false,
        })
    }

    /// Mounts or updates an in-memory project file inside the engine's [`Vfs`].
    ///
    /// Binary assets (fonts/images) mounted here are also indexed by [`ContentHash`] so the
    /// incremental PDF session can embed them automatically when referenced by a scene.
    pub fn mount_file(
        &mut self,
        path: &str,
        bytes: impl Into<Arc<[u8]>>,
    ) -> Result<FileId, EngineError> {
        let shared: Arc<[u8]> = bytes.into();
        let hash = ContentHash::hash_bytes(&shared);
        self.mounted_blobs.insert(hash, Arc::clone(&shared));

        let file_id = self.vfs.mount_file(path, Arc::clone(&shared))?;
        self.tracked_files.insert(file_id);

        if let Ok(text) = std::str::from_utf8(&shared) {
            self.live_line_indices.insert(file_id, LineIndex::new(text));
        }

        if self.initialized {
            self.active_cancel.cancel();
            self.active_cancel = CancelToken::new();
            self.edit_revision = self.edit_revision.saturating_add(1);
            self.viewport_dirty = true;
            self.background_dirty = true;

            #[cfg(not(target_arch = "wasm32"))]
            if let Some(worker) = &self.worker {
                worker.notify_vfs_change(self.vfs.clone(), file_id, self.active_cancel.clone());
                return Ok(file_id);
            }
            self.pending_vfs_changes.push(file_id);
        }

        Ok(file_id)
    }

    /// Reads project files that are not mounted from `provider`, when the backend asks for them.
    ///
    /// Call this before [`Self::open_root`]. A file that changes later has to be mounted.
    pub fn set_file_provider(&mut self, provider: Arc<dyn FileProvider>) {
        self.vfs.set_file_provider(provider);
    }

    /// Registers raw OpenType/TrueType font bytes keyed by their [`ContentHash`] for PDF embedding.
    pub fn provide_font_bytes(&mut self, content_hash: ContentHash, bytes: impl Into<Vec<u8>>) {
        self.pdf_session.provide_font_bytes(content_hash, bytes);
    }

    /// Registers raw image bytes (PNG, JPEG, or Form XObject) keyed by [`ContentHash`].
    pub fn provide_image_bytes(&mut self, content_hash: ContentHash, bytes: impl Into<Vec<u8>>) {
        self.pdf_session.provide_image_bytes(content_hash, bytes);
    }

    /// Opens `path` as the root document, performs the initial compile, initializes
    /// [`IncrementalPdfSession`] (Revision 0), and builds the initial [`DocumentSpatialIndex`].
    pub fn open_root(&mut self, path: &str) -> Result<InitialBuild, EngineError> {
        let root_file = self.vfs.open(path)?;
        let canonical = self.vfs.path(root_file)?.to_owned();
        self.tracked_files.insert(root_file);
        self.root_file = Some(root_file);

        // Shut down any prior worker and reclaim its backend? Wait: if re-opening, recreate backend
        // cleanly if the old backend moved into a worker thread.
        #[cfg(not(target_arch = "wasm32"))]
        if self.worker.take().is_some() {
            let fresh = Self::create_backend(&self.config.backend_kind)?;
            self.backend = Some(fresh);
        }

        let seed = self
            .config
            .doc_seed
            .unwrap_or_else(|| derive_doc_seed(&canonical));
        let mut fresh_session = IncrementalPdfSession::new(self.config.pdf_version, seed);
        preload_builtin_fonts(&mut fresh_session);

        let backend = self.backend.as_mut().ok_or(EngineError::WorkerTerminated)?;
        backend.open_root(root_file, &self.vfs)?;

        let cancel = CancelToken::new();
        let output = backend.converge_background(&self.vfs, &cancel)?;
        if output.pages.is_empty() {
            return Err(EngineError::EmptyCompileOutput);
        }

        let initial_doc = output.to_document_scene();
        supply_mounted_assets(
            &mut fresh_session,
            &initial_doc.resources,
            &self.mounted_blobs,
        );
        supply_backend_assets(&mut fresh_session, &output);
        let init_patch = fresh_session.initialize(&initial_doc, &initial_doc.resources)?;

        let spatial_index = DocumentSpatialIndex::from_pages(&initial_doc.pages)?;
        let sources = snapshot_backend_sources(backend.as_ref(), &self.tracked_files);
        for (&fid, (_, line_idx)) in &sources {
            self.live_line_indices.insert(fid, line_idx.clone());
        }
        self.publish_spatial_snapshot(spatial_index, sources);

        let page_count = initial_doc.pages.len() as u32;
        let diagnostics = output.diagnostics;
        let converged = output.converged;

        self.pdf_session = fresh_session;
        self.current_doc = Some(initial_doc);
        self.committed_pages = output.pages;
        let diagnostics = self.with_image_diagnostics(diagnostics);
        self.last_diagnostics = diagnostics.clone();
        self.pending_edits.clear();
        self.pending_vfs_changes.clear();
        self.viewport_dirty = false;
        self.background_dirty = !converged;
        self.active_cancel = CancelToken::new();
        self.initialized = true;

        #[cfg(not(target_arch = "wasm32"))]
        if self.config.enable_background_worker
            && let Some(owned_backend) = self.backend.take()
        {
            let worker = WorkerHandle::spawn(
                owned_backend,
                WorkerSpawnParams {
                    vfs: self.vfs.clone(),
                    tracked_files: self.tracked_files.clone(),
                    viewport_end: *self.viewport.end(),
                    debounce_ms: self.config.debounce_ms,
                    active_cancel: self.active_cancel.clone(),
                    pending_edit_rev: self.edit_revision,
                    initial_converged: converged,
                },
            )
            .map_err(|err| EngineError::InvalidConfig {
                reason: format!("failed to spawn background worker thread: {err}"),
            })?;
            self.worker = Some(worker);
        }

        Ok(InitialBuild {
            root_file,
            pdf_bytes: init_patch.appended_bytes,
            page_count,
            diagnostics,
            converged,
        })
    }

    /// Sets the currently visible 0-based page range, prioritizing fast-path compiles up through
    /// the end of the range.
    pub fn set_viewport(&mut self, visible_pages: RangeInclusive<u32>) {
        let start = *visible_pages.start();
        let end = *visible_pages.end();
        self.viewport = if start <= end {
            start..=end
        } else {
            end..=start
        };
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(worker) = &self.worker {
            worker.set_viewport_end(*self.viewport.end());
        }
    }

    /// Returns the currently configured 0-based visible page range.
    #[must_use]
    pub fn viewport(&self) -> RangeInclusive<u32> {
        self.viewport.clone()
    }

    /// Applies an incremental UTF-8 edit to `file_id` at `byte_range`, immediately cancels any
    /// stale in-flight compile, and coalesces the edit for the next compile batch.
    pub fn apply_edit(
        &mut self,
        file_id: FileId,
        byte_range: Range<usize>,
        replacement: &str,
    ) -> Result<EditTicket, EngineError> {
        let summary = self
            .vfs
            .apply_edit(file_id, byte_range.clone(), replacement)?;
        self.tracked_files.insert(file_id);

        if !summary.is_noop() {
            if let Some(line_index) = self.live_line_indices.get_mut(&file_id) {
                if line_index.apply_edit(byte_range, replacement).is_err() {
                    self.refresh_live_line_index(file_id);
                }
            } else {
                self.refresh_live_line_index(file_id);
            }
        }

        Ok(self.schedule_edit(summary))
    }

    /// Replaces the whole content of `file_id`, and schedules a compile like [`Self::apply_edit`].
    ///
    /// The new content does not have to be UTF-8. This is the way to edit a file in another
    /// encoding, which only the TeX backends can read.
    pub fn replace_contents(
        &mut self,
        file_id: FileId,
        bytes: impl Into<Arc<[u8]>>,
    ) -> Result<EditTicket, EngineError> {
        let summary = self.vfs.set_overlay(file_id, bytes)?;
        self.tracked_files.insert(file_id);
        if !summary.is_noop() {
            self.refresh_live_line_index(file_id);
        }
        Ok(self.schedule_edit(summary))
    }

    fn schedule_edit(&mut self, summary: EditSummary) -> EditTicket {
        // Always cancel any stale in-flight compile on new keystrokes.
        self.active_cancel.cancel();
        self.active_cancel = CancelToken::new();

        let was_noop = summary.is_noop();
        if !was_noop {
            self.edit_revision = self.edit_revision.saturating_add(1);
            self.metrics.total_edits_applied = self.metrics.total_edits_applied.saturating_add(1);
            self.viewport_dirty = true;
            self.background_dirty = true;

            #[cfg(not(target_arch = "wasm32"))]
            if let Some(worker) = &self.worker {
                worker.push_edit(
                    self.vfs.clone(),
                    summary.clone(),
                    self.edit_revision,
                    self.active_cancel.clone(),
                );
            } else {
                self.pending_edits.push(summary.clone());
            }

            #[cfg(target_arch = "wasm32")]
            self.pending_edits.push(summary.clone());
        }

        EditTicket {
            edit_revision: self.edit_revision,
            file_id: summary.file_id,
            file_revision: summary.new_revision,
            summary,
            was_noop,
        }
    }

    /// Returns a clone of the current active [`CancelToken`].
    #[must_use]
    pub fn active_cancel_token(&self) -> CancelToken {
        self.active_cancel.clone()
    }

    /// Subscribes a callback notified synchronously whenever an [`EngineEvent`] is emitted.
    pub fn subscribe_events(&mut self, callback: impl Fn(&EngineEvent) + Send + 'static) {
        self.callbacks.push(Box::new(callback));
    }

    /// Drains all pending [`EngineEvent`]s (also integrating any completed background worker
    /// messages on native targets).
    pub fn poll_events(&mut self) -> Vec<EngineEvent> {
        #[cfg(not(target_arch = "wasm32"))]
        self.ingest_worker_messages(None);
        std::mem::take(&mut self.events)
    }

    /// Blocks up to `timeout` waiting for background worker events, applies them, and returns
    /// all queued [`EngineEvent`]s.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn wait_for_events(&mut self, timeout: Duration) -> Vec<EngineEvent> {
        self.ingest_worker_messages(Some(timeout));
        std::mem::take(&mut self.events)
    }

    /// Deterministically runs the fast-path viewport compile for all coalesced pending edits.
    ///
    /// Never runs PDF compaction so keystroke hot-path latency stays minimal.
    pub fn compile_viewport_now(&mut self) -> Result<Option<RevisionPatch>, EngineError> {
        self.ensure_initialized()?;

        #[cfg(not(target_arch = "wasm32"))]
        if self.worker.is_some() {
            self.ingest_worker_messages(None);
            return Ok(None);
        }

        if !self.viewport_dirty
            && self.pending_edits.is_empty()
            && self.pending_vfs_changes.is_empty()
        {
            return Ok(None);
        }

        let viewport_end = *self.viewport.end();
        let cancel = self.active_cancel.clone();
        let edits = std::mem::take(&mut self.pending_edits);
        let vfs_changes = std::mem::take(&mut self.pending_vfs_changes);
        let coalesced_count = edits.len().saturating_sub(1) as u64;

        let t0 = Clock::now();
        let (result, sources) = {
            let backend = self.backend.as_mut().ok_or(EngineError::WorkerTerminated)?;
            for summary in &edits {
                backend.notify_edit(summary, &self.vfs);
            }
            if !vfs_changes.is_empty() {
                backend.notify_vfs_change(&vfs_changes, &self.vfs);
            }
            let res = backend.compile_viewport(&self.vfs, viewport_end, &cancel);
            let srcs = if res.is_ok() {
                snapshot_backend_sources(backend.as_ref(), &self.tracked_files)
            } else {
                BTreeMap::new()
            };
            (res, srcs)
        };
        let latency_ms = t0.elapsed_ms_f32();

        self.viewport_dirty = false;
        self.apply_viewport_result(result, sources, viewport_end, coalesced_count, latency_ms)
    }

    /// Deterministically runs the background convergence pass across all remaining pages and
    /// cross-references, and triggers idle-time PDF compaction when policy thresholds are met.
    pub fn drive_background_convergence(&mut self) -> Result<Option<RevisionPatch>, EngineError> {
        self.ensure_initialized()?;

        #[cfg(not(target_arch = "wasm32"))]
        if self.worker.is_some() {
            self.ingest_worker_messages(None);
            return Ok(None);
        }

        let backend = self.backend.as_ref();
        let has_work = self.background_dirty
            || backend.is_some_and(|backend| backend.has_pending_work())
            || !self.pending_edits.is_empty()
            || !self.pending_vfs_changes.is_empty();
        if !has_work {
            let _ = self.maybe_compact_idle()?;
            return Ok(None);
        }

        let cancel = self.active_cancel.clone();
        let edits = std::mem::take(&mut self.pending_edits);
        let vfs_changes = std::mem::take(&mut self.pending_vfs_changes);
        let coalesced_count = edits.len().saturating_sub(1) as u64;

        let (result, sources) = {
            let backend = self.backend.as_mut().ok_or(EngineError::WorkerTerminated)?;
            for summary in &edits {
                backend.notify_edit(summary, &self.vfs);
            }
            if !vfs_changes.is_empty() {
                backend.notify_vfs_change(&vfs_changes, &self.vfs);
            }
            let res = backend.converge_background(&self.vfs, &cancel);
            let srcs = if res.is_ok() {
                snapshot_backend_sources(backend.as_ref(), &self.tracked_files)
            } else {
                BTreeMap::new()
            };
            (res, srcs)
        };

        self.viewport_dirty = false;
        self.background_dirty = false;
        let patch = self.apply_background_result(result, sources, coalesced_count)?;
        let _ = self.maybe_compact_idle()?;
        Ok(patch)
    }

    /// Alias for [`Self::drive_background_convergence`].
    pub fn drive_to_convergence(&mut self) -> Result<Option<RevisionPatch>, EngineError> {
        self.drive_background_convergence()
    }

    /// Advances the deterministic scheduler by one step: fast-path viewport update first,
    /// otherwise background convergence (plus idle compaction).
    ///
    /// Returns `Ok(true)` if work was performed, or `Ok(false)` if the engine is idle.
    pub fn step_sync(&mut self) -> Result<bool, EngineError> {
        self.ensure_initialized()?;

        #[cfg(not(target_arch = "wasm32"))]
        if self.worker.is_some() {
            let had = self.ingest_worker_messages(None);
            return Ok(had);
        }

        if self.viewport_dirty {
            let _ = self.compile_viewport_now()?;
            return Ok(true);
        }
        if self.background_dirty {
            let _ = self.drive_background_convergence()?;
            return Ok(true);
        }
        self.maybe_compact_idle()
    }

    /// Performs immediate, low-contention forward sync from 0-based `(line, col_utf8)` to PDF
    /// bounding boxes using the latest completed [`DocumentSpatialIndex`].
    #[must_use]
    pub fn forward_sync(&self, file_id: FileId, line: u32, col: u32) -> Vec<PdfLocation> {
        self.forward_sync_with_options(file_id, line, col, ForwardLookupOptions::default())
    }

    /// Performs forward sync like [`Self::forward_sync`], narrowed to the word, math symbol, or
    /// command at that position, with one rectangle per line it occupies.
    ///
    /// Where the position touches nothing that can be traced further than its source line, returns
    /// what [`Self::forward_sync`] does.
    #[must_use]
    pub fn forward_sync_target(&self, file_id: FileId, line: u32, col: u32) -> Vec<PdfLocation> {
        self.narrow_forward_sync(file_id, line, col)
            .filter(|locations| !locations.is_empty())
            .unwrap_or_else(|| self.forward_sync(file_id, line, col))
    }

    fn narrow_forward_sync(
        &self,
        file_id: FileId,
        line: u32,
        col: u32,
    ) -> Option<Vec<PdfLocation>> {
        let pages = &self.current_doc.as_ref()?.pages;
        let source = self.vfs.read(file_id).ok()?;
        let text = std::str::from_utf8(&source.bytes).ok()?;
        let guard = read_unpoison(&self.spatial_snapshot);
        let (table, line_index) = guard.sources.get(&file_id)?;
        // The page still shows an older revision while an edit waits to be compiled.
        if line_index.len() != text.len() {
            return None;
        }
        let offset = line_index.line_col_utf8_to_offset(line, col).ok()?;
        let layout = Layout {
            pages,
            index: &guard.index,
            table,
            text,
        };
        let locations = source_target::locate_drawn(layout, offset)
            .into_iter()
            .map(|(page_index, rect)| PdfLocation {
                page_index,
                rect,
                confidence: MatchConfidence::Exact,
            })
            .collect();
        Some(locations)
    }

    /// Performs immediate forward sync with explicit [`ForwardLookupOptions`].
    #[must_use]
    pub fn forward_sync_with_options(
        &self,
        file_id: FileId,
        line: u32,
        col: u32,
        options: ForwardLookupOptions,
    ) -> Vec<PdfLocation> {
        let guard = read_unpoison(&self.spatial_snapshot);
        guard
            .index
            .forward_lookup_line_col_with_options(file_id, line, col, &guard.sources, options)
            .unwrap_or_default()
    }

    /// Performs immediate, low-contention backward sync from page-space coordinates `(x_pt, y_pt)`
    /// (top-left Y-down, points) to the closest matching source location.
    #[must_use]
    pub fn backward_sync(
        &self,
        page_index: u32,
        x_pt: f64,
        y_pt: f64,
        radius_pt: f64,
    ) -> Option<SourceHit> {
        let point = Point::new(x_pt, y_pt).ok()?;
        let guard = read_unpoison(&self.spatial_snapshot);
        guard
            .index
            .backward_lookup(page_index, point, radius_pt, &guard.sources)
            .ok()
            .flatten()
    }

    /// Performs backward sync like [`Self::backward_sync`], then narrows the result to the word,
    /// math symbol, or command drawn at that point.
    ///
    /// Where the clicked glyph cannot be traced further than its source line, the returned
    /// selection is empty and `hit` is what [`Self::backward_sync`] returns.
    #[must_use]
    pub fn backward_sync_target(
        &self,
        page_index: u32,
        x_pt: f64,
        y_pt: f64,
        radius_pt: f64,
    ) -> Option<SourceTarget> {
        let hit = self.backward_sync(page_index, x_pt, y_pt, radius_pt)?;
        let narrowed =
            self.narrow_source_hit(hit, page_index, Point { x: x_pt, y: y_pt }, radius_pt);
        Some(narrowed.unwrap_or(SourceTarget {
            hit,
            end: hit.location,
        }))
    }

    fn narrow_source_hit(
        &self,
        hit: SourceHit,
        page_index: u32,
        point: Point,
        radius_pt: f64,
    ) -> Option<SourceTarget> {
        let file_id = hit.location.file_id;
        let pages = &self.current_doc.as_ref()?.pages;
        let source = self.vfs.read(file_id).ok()?;
        let text = std::str::from_utf8(&source.bytes).ok()?;
        let guard = read_unpoison(&self.spatial_snapshot);
        let (table, line_index) = guard.sources.get(&file_id)?;
        // The page still shows an older revision while an edit waits to be compiled.
        if line_index.len() != text.len() {
            return None;
        }
        let layout = Layout {
            pages,
            index: &guard.index,
            table,
            text,
        };
        let found = source_target::locate(layout, page_index, point, radius_pt)?;
        // A click inside an image or rule must not select text that merely lies next to it.
        if hit.confidence == MatchConfidence::Exact
            && source_target::block_of(table, found.span)
                != source_target::block_of(table, hit.span)
        {
            return None;
        }
        Some(SourceTarget {
            hit: SourceHit {
                span: found.span,
                location: line_index
                    .source_location(file_id, found.range.start)
                    .ok()?,
                pdf_rect: found.pdf_rect,
                confidence: hit.confidence,
            },
            end: line_index.source_location(file_id, found.range.end).ok()?,
        })
    }

    /// Returns the complete live incremental PDF byte buffer.
    #[must_use]
    pub fn current_pdf_bytes(&self) -> &[u8] {
        self.pdf_session.full_bytes()
    }

    /// Exports a clean, single-xref, font-subsetted PDF 2.0 conforming to `config.profile`
    /// without mutating the live incremental session.
    pub fn export_pdf(&self, config: ExportConfig) -> Result<Vec<u8>, EngineError> {
        let doc = self
            .current_doc
            .as_ref()
            .ok_or(EngineError::DocumentNotOpened)?;
        let bytes = self
            .pdf_session
            .compact_export(doc, &doc.resources, &config)?;
        Ok(bytes)
    }

    /// Returns the active [`EngineConfig`].
    #[must_use]
    pub fn config(&self) -> &EngineConfig {
        &self.config
    }

    /// Returns aggregate engine scheduling and coalescing telemetry.
    #[must_use]
    pub fn metrics(&self) -> EngineMetrics {
        self.metrics
    }

    /// Returns the current page count of the last valid committed document.
    #[must_use]
    pub fn page_count(&self) -> u32 {
        self.current_doc
            .as_ref()
            .map_or(0, |d| d.pages.len() as u32)
    }

    /// Returns the number of incremental revisions appended since Revision 0 (or last compaction).
    #[must_use]
    pub fn revision_count(&self) -> u64 {
        self.pdf_session.revision_count()
    }

    /// Returns the current `dead_bytes / live_bytes` ratio of the live incremental PDF session.
    #[must_use]
    pub fn dead_byte_ratio(&self) -> f32 {
        let total = self.pdf_session.full_bytes().len();
        let dead = self.pdf_session.dead_byte_estimate();
        if dead == 0 {
            return 0.0;
        }
        let live = total.saturating_sub(dead);
        if live == 0 {
            return f32::INFINITY;
        }
        (dead as f32) / (live as f32)
    }

    /// Returns the latest emitted compiler diagnostics.
    #[must_use]
    pub fn diagnostics(&self) -> &[Diagnostic] {
        &self.last_diagnostics
    }

    /// Returns a reference to the last valid committed [`DocumentScene`], if opened.
    #[must_use]
    pub fn current_document(&self) -> Option<&DocumentScene> {
        self.current_doc.as_ref()
    }

    /// Returns a snapshot of the live [`LineIndex`] for `file_id`, if tracked.
    #[must_use]
    pub fn line_index(&self, file_id: FileId) -> Option<LineIndex> {
        self.live_line_indices.get(&file_id).cloned().or_else(|| {
            // Files that are not UTF-8 are mostly images, so their lines are only looked up here.
            let file = self.vfs.read(file_id).ok()?;
            Some(LineIndex::from_bytes(&file.bytes))
        })
    }

    fn ensure_initialized(&self) -> Result<(), EngineError> {
        if self.initialized {
            Ok(())
        } else {
            Err(EngineError::DocumentNotOpened)
        }
    }

    /// Appends a warning for every image that the PDF shows as a placeholder. The warnings come
    /// from the PDF session, so they stay until the image is readable or no longer used.
    fn with_image_diagnostics(&self, mut diagnostics: Vec<Diagnostic>) -> Vec<Diagnostic> {
        let Some(doc) = &self.current_doc else {
            return diagnostics;
        };
        for failure in self.pdf_session.image_failures(&doc.resources) {
            let path = self.tracked_files.iter().find_map(|&file_id| {
                let file = self.vfs.read(file_id).ok()?;
                (file.hash == failure.content_hash).then(|| self.vfs.path(file_id).ok())?
            });
            let name =
                path.map_or_else(|| failure.image_id.to_string(), |path| format!("`{path}`"));
            diagnostics.push(Diagnostic::new(
                Severity::Warning,
                DiagnosticCode::MissingImage,
                SpanId::DETACHED,
                None,
                format!(
                    "image {name} cannot be read and is shown as a placeholder: {}",
                    failure.reason
                ),
                None,
            ));
        }
        diagnostics
    }

    fn refresh_live_line_index(&mut self, file_id: FileId) {
        if let Ok(resolved) = self.vfs.read(file_id) {
            let line_index = LineIndex::from_bytes(&resolved.bytes);
            self.live_line_indices.insert(file_id, line_index);
        }
    }

    fn emit(&mut self, event: EngineEvent) {
        for cb in &self.callbacks {
            cb(&event);
        }
        self.events.push(event);
    }

    fn publish_spatial_snapshot(
        &self,
        index: DocumentSpatialIndex,
        sources: BTreeMap<FileId, (SpanTable, LineIndex)>,
    ) {
        let mut guard = write_unpoison(&self.spatial_snapshot);
        guard.index = index;
        guard.sources = sources;
    }

    fn create_backend(kind: &BackendKind) -> Result<Box<dyn CompilerBackend>, EngineError> {
        match kind {
            BackendKind::RustIncremental => Ok(Box::new(RustIncrementalBackend::new()?)),
            BackendKind::RustIncrementalWithConfig(cfg) => {
                Ok(Box::new(RustIncrementalBackend::with_config(cfg.clone())?))
            }
            #[cfg(feature = "tex-bridge")]
            BackendKind::CheckpointedTex(tex_cfg) => {
                Ok(Box::new(CheckpointedTexBackend::new(tex_cfg.clone())?))
            }
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn ingest_worker_messages(&mut self, wait_timeout: Option<Duration>) -> bool {
        let messages = match &self.worker {
            Some(worker) => match wait_timeout {
                Some(t) => worker.wait_messages(t),
                None => worker.drain_messages(),
            },
            None => return false,
        };
        if messages.is_empty() {
            return false;
        }
        for msg in messages {
            match msg {
                WorkerMessage::ViewportFinished {
                    edit_revision,
                    viewport_end,
                    coalesced_count,
                    latency_ms,
                    sources,
                    result,
                } => {
                    if edit_revision >= self.edit_revision {
                        self.viewport_dirty = false;
                    }
                    let _ = self.apply_viewport_result(
                        result,
                        sources,
                        viewport_end,
                        coalesced_count,
                        latency_ms,
                    );
                }
                WorkerMessage::BackgroundFinished {
                    edit_revision,
                    coalesced_count,
                    sources,
                    result,
                } => {
                    if edit_revision >= self.edit_revision {
                        self.viewport_dirty = false;
                        self.background_dirty = false;
                    }
                    let _ = self.apply_background_result(result, sources, coalesced_count);
                    let _ = self.maybe_compact_idle();
                }
            }
        }
        true
    }

    /// Appends the PDF revision for `output` and makes its pages current.
    ///
    /// Only pages that differ are copied: a deep copy of a long document costs more than the
    /// compile itself. Returns `None`, with the previous revision intact and a diagnostic
    /// emitted, when the PDF session rejects the update.
    fn commit_output(
        &mut self,
        output: &CompileOutput,
        keep_tail: bool,
        sources: BTreeMap<FileId, (SpanTable, LineIndex)>,
        failure: &str,
    ) -> Result<Option<CommittedUpdate>, EngineError> {
        let Some(doc) = self.current_doc.as_mut() else {
            return Err(EngineError::DocumentNotOpened);
        };

        let old_pages: Vec<&PageScene> = doc.pages.iter().collect();
        let mut new_pages: Vec<&PageScene> = output.pages.iter().map(Arc::as_ref).collect();
        if keep_tail {
            new_pages.extend(old_pages.iter().skip(output.pages.len()));
        }
        let diff = diff_page_lists(&old_pages, &doc.resources, &new_pages, &output.resources);
        let dirty_rects = compute_all_dirty_rects(
            &old_pages,
            &new_pages,
            &diff,
            self.config.dirty_rect_padding_pt,
        )?;

        let displaced = advance_document(doc, &self.committed_pages, output, keep_tail);
        supply_mounted_assets(&mut self.pdf_session, &doc.resources, &self.mounted_blobs);
        supply_backend_assets(&mut self.pdf_session, output);
        let patch = match self.pdf_session.apply_diff(&diff, doc, &doc.resources) {
            Ok(patch) => patch,
            Err(err) => {
                displaced.restore(doc);
                let diag = Diagnostic::new(
                    Severity::Error,
                    DiagnosticCode::SyntaxError,
                    SpanId::DETACHED,
                    None,
                    format!("{failure} (previous revision preserved): {err}"),
                    None,
                );
                let diagnostics = self.with_image_diagnostics(vec![diag]);
                self.last_diagnostics = diagnostics.clone();
                self.emit(EngineEvent::DiagnosticsUpdated { diagnostics });
                return Ok(None);
            }
        };

        if !keep_tail {
            self.committed_pages.clear();
        }
        let replaced = output.pages.len().min(self.committed_pages.len());
        self.committed_pages
            .splice(..replaced, output.pages.iter().cloned());

        if let Some(doc) = &self.current_doc {
            self.update_spatial_index(&diff, &doc.pages, sources)?;
        }
        Ok(Some((patch, dirty_rects)))
    }

    fn apply_viewport_result(
        &mut self,
        result: Result<CompileOutput, BackendError>,
        sources: BTreeMap<FileId, (SpanTable, LineIndex)>,
        viewport_end: u32,
        coalesced_count: u64,
        latency_ms: f32,
    ) -> Result<Option<RevisionPatch>, EngineError> {
        let output = match result {
            Ok(out) => out,
            Err(BackendError::Cancelled) => {
                self.metrics.cancelled_compiles = self.metrics.cancelled_compiles.saturating_add(1);
                return Ok(None);
            }
            Err(err) => {
                let diag = synthesize_error_diagnostic(&err);
                let diagnostics = self.with_image_diagnostics(vec![diag]);
                self.last_diagnostics = diagnostics.clone();
                self.emit(EngineEvent::DiagnosticsUpdated { diagnostics });
                return Ok(None);
            }
        };

        if is_unusable_output(&output) {
            let diagnostics = if output.diagnostics.is_empty() {
                vec![Diagnostic::new(
                    Severity::Error,
                    DiagnosticCode::SyntaxError,
                    SpanId::DETACHED,
                    None,
                    "compilation produced no valid page content; preserving previous revision",
                    None,
                )]
            } else {
                output.diagnostics
            };
            let diagnostics = self.with_image_diagnostics(diagnostics);
            self.last_diagnostics = diagnostics.clone();
            self.emit(EngineEvent::DiagnosticsUpdated { diagnostics });
            return Ok(None);
        }

        // Pages after the viewport were not built; they stay as they are until convergence.
        let keep_tail = output.pages.len() == (viewport_end as usize).saturating_add(1);
        let Some((patch_opt, dirty_rects)) =
            self.commit_output(&output, keep_tail, sources, "PDF incremental update failed")?
        else {
            return Ok(None);
        };

        self.metrics.viewport_compiles = self.metrics.viewport_compiles.saturating_add(1);
        self.metrics.coalesced_edits = self.metrics.coalesced_edits.saturating_add(coalesced_count);

        let diagnostics = self.with_image_diagnostics(output.diagnostics);
        let has_error = diagnostics.iter().any(|d| d.severity == Severity::Error);
        let diag_changed = diagnostics != self.last_diagnostics;
        self.last_diagnostics = diagnostics.clone();

        if let Some(patch) = patch_opt.clone() {
            self.emit(EngineEvent::ViewportUpdated {
                revision: patch.revision,
                patch,
                dirty_rects,
                diagnostics: diagnostics.clone(),
                latency_ms,
            });
        }

        if has_error || diag_changed {
            self.emit(EngineEvent::DiagnosticsUpdated { diagnostics });
        }

        Ok(patch_opt)
    }

    fn apply_background_result(
        &mut self,
        result: Result<CompileOutput, BackendError>,
        sources: BTreeMap<FileId, (SpanTable, LineIndex)>,
        coalesced_count: u64,
    ) -> Result<Option<RevisionPatch>, EngineError> {
        let output = match result {
            Ok(out) => out,
            Err(BackendError::Cancelled) => {
                self.metrics.cancelled_compiles = self.metrics.cancelled_compiles.saturating_add(1);
                return Ok(None);
            }
            Err(err) => {
                let diag = synthesize_error_diagnostic(&err);
                let diagnostics = self.with_image_diagnostics(vec![diag]);
                self.last_diagnostics = diagnostics.clone();
                self.emit(EngineEvent::DiagnosticsUpdated { diagnostics });
                return Ok(None);
            }
        };

        if is_unusable_output(&output) {
            let diagnostics = if output.diagnostics.is_empty() {
                vec![Diagnostic::new(
                    Severity::Error,
                    DiagnosticCode::SyntaxError,
                    SpanId::DETACHED,
                    None,
                    "background convergence produced no valid page content; preserving previous revision",
                    None,
                )]
            } else {
                output.diagnostics
            };
            let diagnostics = self.with_image_diagnostics(diagnostics);
            self.last_diagnostics = diagnostics.clone();
            self.emit(EngineEvent::DiagnosticsUpdated { diagnostics });
            return Ok(None);
        }

        let Some((patch_opt, dirty_rects)) =
            self.commit_output(&output, false, sources, "PDF convergence patch failed")?
        else {
            return Ok(None);
        };
        let page_count = self.page_count();

        self.metrics.background_compiles = self.metrics.background_compiles.saturating_add(1);
        self.metrics.coalesced_edits = self.metrics.coalesced_edits.saturating_add(coalesced_count);

        let diagnostics = self.with_image_diagnostics(output.diagnostics);
        let has_error = diagnostics.iter().any(|d| d.severity == Severity::Error);
        let diag_changed = diagnostics != self.last_diagnostics;
        self.last_diagnostics = diagnostics.clone();

        let revision = patch_opt
            .as_ref()
            .map_or_else(|| self.pdf_session.revision_count(), |p| p.revision);
        self.emit(EngineEvent::BackgroundConverged {
            revision,
            patch: patch_opt.clone(),
            dirty_rects,
            page_count,
            converged: output.converged,
        });

        if has_error || diag_changed {
            self.emit(EngineEvent::DiagnosticsUpdated { diagnostics });
        }

        Ok(patch_opt)
    }

    fn update_spatial_index(
        &self,
        diff: &DocumentDiff,
        pages: &[PageScene],
        sources: BTreeMap<FileId, (SpanTable, LineIndex)>,
    ) -> Result<(), EngineError> {
        let mut guard = write_unpoison(&self.spatial_snapshot);
        if diff.inserted_pages.is_empty() && diff.removed_pages.is_empty() {
            if guard.index.page_count() != pages.len() {
                guard.index = DocumentSpatialIndex::from_pages(pages)?;
            } else {
                for m in &diff.modified_pages {
                    if let Some(page) = pages.get(m.page_index as usize) {
                        guard.index.update_page(page)?;
                    }
                }
            }
        } else {
            let mut updated_ok = true;
            for &rem in diff.removed_pages.iter().rev() {
                if guard.index.remove_page(rem).is_err() {
                    updated_ok = false;
                    break;
                }
            }
            if updated_ok {
                for &ins in &diff.inserted_pages {
                    let Some(page) = pages.get(ins as usize) else {
                        updated_ok = false;
                        break;
                    };
                    if guard.index.insert_page(ins, page).is_err() {
                        updated_ok = false;
                        break;
                    }
                }
            }
            if updated_ok {
                for m in &diff.modified_pages {
                    let Some(page) = pages.get(m.page_index as usize) else {
                        updated_ok = false;
                        break;
                    };
                    if guard.index.update_page(page).is_err() {
                        updated_ok = false;
                        break;
                    }
                }
            }
            if !updated_ok || guard.index.page_count() != pages.len() {
                guard.index = DocumentSpatialIndex::from_pages(pages)?;
            }
        }

        if !sources.is_empty() {
            guard.sources = sources;
        }
        Ok(())
    }

    fn maybe_compact_idle(&mut self) -> Result<bool, EngineError> {
        let revision_count = self.pdf_session.revision_count();
        let total_bytes = self.pdf_session.full_bytes().len();
        let dead_bytes = self.pdf_session.dead_byte_estimate();

        if !self
            .config
            .compaction_policy
            .should_compact(revision_count, total_bytes, dead_bytes)
        {
            return Ok(false);
        }

        let Some(doc) = self.current_doc.as_ref() else {
            return Ok(false);
        };
        let prev_len = total_bytes;
        let compacted = self.pdf_session.compact_in_place(doc, &doc.resources)?;
        let new_full_pdf_len = compacted.len();
        let reclaimed_bytes = prev_len.saturating_sub(new_full_pdf_len);
        self.metrics.compactions = self.metrics.compactions.saturating_add(1);
        tracing::debug!(
            prev_len,
            new_full_pdf_len,
            reclaimed_bytes,
            "compacted live incremental PDF session"
        );
        self.emit(EngineEvent::SessionCompacted {
            new_full_pdf_len,
            reclaimed_bytes,
        });
        Ok(true)
    }
}

fn preload_builtin_fonts(session: &mut IncrementalPdfSession) {
    for slot in FontSlot::ALL {
        let bytes = builtin_font_bytes(slot);
        let hash = ContentHash::hash_bytes(&bytes);
        session.provide_font_bytes(hash, bytes.to_vec());
    }
}

fn supply_mounted_assets(
    session: &mut IncrementalPdfSession,
    resources: &ResourceRegistry,
    mounted_blobs: &BTreeMap<ContentHash, Arc<[u8]>>,
) {
    for fid in resources.font_ids() {
        if let Some(res) = resources.font(fid)
            && !session.has_font_bytes(res.content_hash)
            && let Some(bytes) = mounted_blobs.get(&res.content_hash)
        {
            session.provide_font_bytes(res.content_hash, bytes.to_vec());
        }
    }
    for iid in resources.image_ids() {
        if let Some(res) = resources.image(iid)
            && !session.has_image_bytes(res.content_hash)
            && let Some(bytes) = mounted_blobs.get(&res.content_hash)
        {
            session.provide_image_bytes(res.content_hash, bytes.to_vec());
        }
    }
}

/// Hands over the files that the backend loaded itself, such as fonts of a TeX installation.
fn supply_backend_assets(session: &mut IncrementalPdfSession, output: &CompileOutput) {
    for (&content_hash, bytes) in &output.font_data {
        if !session.has_font_bytes(content_hash) {
            session.provide_font_bytes(content_hash, bytes.to_vec());
        }
    }
    for (&content_hash, bytes) in &output.image_data {
        if !session.has_image_bytes(content_hash) {
            session.provide_image_bytes(content_hash, bytes.to_vec());
        }
    }
}

fn derive_doc_seed(canonical_path: &str) -> [u8; 16] {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"hlx-engine-doc-seed-v1\0");
    hasher.update(canonical_path.as_bytes());
    let digest = hasher.finalize();
    let mut seed = [0u8; 16];
    seed.copy_from_slice(&digest.as_bytes()[..16]);
    seed
}

fn snapshot_backend_sources(
    backend: &dyn CompilerBackend,
    tracked_files: &BTreeSet<FileId>,
) -> BTreeMap<FileId, (SpanTable, LineIndex)> {
    let mut out = BTreeMap::new();
    for &file_id in tracked_files {
        if let (Some(table), Some(line_idx)) =
            (backend.span_table(file_id), backend.line_index(file_id))
        {
            out.insert(file_id, (table, line_idx));
        }
    }
    out
}

/// PDF patch (if any bytes were appended) and dirty rectangles per page of one committed compile.
type CommittedUpdate = (Option<RevisionPatch>, Vec<(u32, Vec<Rect>)>);

/// Parts of a [`DocumentScene`] replaced by [`advance_document`], kept until the PDF accepts them.
struct DisplacedScene {
    resources: ResourceRegistry,
    /// Replaced pages with their indices.
    pages: Vec<(usize, PageScene)>,
    /// Pages cut from the end of a document that became shorter.
    tail: Vec<PageScene>,
    page_count: usize,
    properties: Option<DocumentProperties>,
}

impl DisplacedScene {
    fn restore(self, doc: &mut DocumentScene) {
        doc.resources = self.resources;
        if let Some(properties) = self.properties {
            doc.properties = properties;
        }
        doc.pages.truncate(self.page_count - self.tail.len());
        doc.pages.extend(self.tail);
        for (index, page) in self.pages {
            doc.pages[index] = page;
        }
    }
}

/// Moves `doc` to the pages in `output`, copying only those that differ. With `keep_tail`, pages
/// beyond the output stay unchanged; otherwise they are removed.
fn advance_document(
    doc: &mut DocumentScene,
    committed: &[Arc<PageScene>],
    output: &CompileOutput,
    keep_tail: bool,
) -> DisplacedScene {
    let page_count = doc.pages.len();
    let mut pages = Vec::new();
    for (index, new_page) in output.pages.iter().enumerate() {
        if index < page_count
            && committed
                .get(index)
                .is_some_and(|page| Arc::ptr_eq(page, new_page))
        {
            continue;
        }
        match doc.pages.get_mut(index) {
            Some(current) if *current == **new_page => {}
            Some(current) => {
                pages.push((index, std::mem::replace(current, (**new_page).clone())));
            }
            None => doc.pages.push((**new_page).clone()),
        }
    }
    let tail = if keep_tail || page_count <= output.pages.len() {
        Vec::new()
    } else {
        doc.pages.split_off(output.pages.len())
    };
    DisplacedScene {
        resources: std::mem::replace(&mut doc.resources, (*output.resources).clone()),
        pages,
        tail,
        page_count,
        properties: (doc.properties != *output.properties)
            .then(|| std::mem::replace(&mut doc.properties, (*output.properties).clone())),
    }
}

fn compute_all_dirty_rects(
    old_pages: &[&PageScene],
    new_pages: &[&PageScene],
    diff: &DocumentDiff,
    padding_pt: f64,
) -> Result<Vec<(u32, Vec<Rect>)>, EngineError> {
    let mut out = Vec::new();
    for m in &diff.modified_pages {
        if !m.visual_changed {
            continue;
        }
        if let (Some(old_page), Some(new_page)) = (
            old_pages.get(m.old_page_index as usize),
            new_pages.get(m.page_index as usize),
        ) {
            let rects = compute_dirty_rects(old_page, new_page, padding_pt)?;
            if !rects.is_empty() {
                out.push((m.page_index, rects));
            }
        }
    }
    for &page_index in &diff.inserted_pages {
        if let Some(new_page) = new_pages.get(page_index as usize) {
            out.push((page_index, vec![new_page.size.to_rect()]));
        }
    }
    out.sort_by_key(|(page_idx, _)| *page_idx);
    Ok(out)
}

fn is_unusable_output(output: &CompileOutput) -> bool {
    if output.pages.is_empty() {
        return true;
    }
    let has_error = output
        .diagnostics
        .iter()
        .any(|d| d.severity == Severity::Error);
    has_error
        && output
            .pages
            .iter()
            .all(|page| !has_non_artifact_content(&page.items))
}

fn has_non_artifact_content(items: &[SceneItem]) -> bool {
    items.iter().any(|item| {
        if matches!(item.struct_tag, Some(StructTag::Artifact)) {
            return false;
        }
        match &item.kind {
            SceneKind::Group(g) => has_non_artifact_content(&g.children),
            _ => true,
        }
    })
}

fn synthesize_error_diagnostic(err: &BackendError) -> Diagnostic {
    Diagnostic::new(
        Severity::Error,
        DiagnosticCode::SyntaxError,
        SpanId::DETACHED,
        None,
        err.to_string(),
        None,
    )
}

fn read_unpoison<T>(lock: &RwLock<T>) -> std::sync::RwLockReadGuard<'_, T> {
    match lock.read() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

fn write_unpoison<T>(lock: &RwLock<T>) -> std::sync::RwLockWriteGuard<'_, T> {
    match lock.write() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}
