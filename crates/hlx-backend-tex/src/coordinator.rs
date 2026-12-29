//! Unix snapshot coordinator managing checkpointed TeX worker processes, 3-tier asset
//! resolution, logarithmic snapshot retention, `.aux`/`.toc`/`.bbl` convergence, and streaming
//! XDV + SyncTeX assembly.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::time::Instant;

use hlx_backend::{
    CancelToken, CompileMetrics, CompileOutput, Diagnostic, DiagnosticCode, Severity,
};
use hlx_scene::{DocumentProperties, PageScene, ResourceRegistry};
use hlx_span::{LineIndex, SpanId, SpanTable};
use hlx_vfs::{ContentHash, EditSummary, FileId, Vfs};

use crate::asset_resolver::{AssetTier, TexAssetResolver, tex_search_env};
use crate::backend::{TexBridgeConfig, TexCompileStats};
use crate::bibliography::{Bibliography, BibliographyRunner};
use crate::channel::{WorkerChannel, WorkerRequest};
use crate::document::DocumentRecord;
use crate::error::TexBridgeError;
use crate::graphics::XdvWarning;
use crate::launcher::WorkerLauncher;
use crate::log_parser::{parse_tex_log, resolve_diag_location, resolve_path};
use crate::media::PicBoundsCache;
use crate::protocol::{ClientMessage, HandshakeMode, OpenMode, ServerMessage};
use crate::retention::select_eviction_victim;
use crate::specials::{DestinationTable, resolve_named_links};
use crate::synctex::{SourceSpanStore, SyncTexSheet, SyncTexStream, correlate_page_with_synctex};
use crate::unix_ipc::terminate_and_reap;
use crate::xdv::XdvTranslator;

/// Maximum number of automatic `.aux`/`.toc`/`.bbl` convergence passes during
/// `converge_background`.
const MAX_CONVERGENCE_PASSES: u32 = 5;

/// Per-file watermark recorded inside a snapshot or active worker for `hlx-vfs` files.
#[derive(Debug, Clone, Copy)]
struct SeenFileState {
    seen_pos: u64,
    content_hash: ContentHash,
}

/// Per-path watermark recorded for Tier 2/3 bundle or system assets read without a `FileId`.
#[derive(Debug, Clone, Copy)]
struct SeenExternalState {
    seen_pos: u64,
    content_hash: ContentHash,
}

/// Persisted converged auxiliary output buffer (`.aux`, `.toc`, `.bbl`).
#[derive(Debug, Clone)]
struct AuxBuffer {
    bytes: Arc<[u8]>,
    hash: ContentHash,
}

/// Logical handle to an open virtual read or captured write stream inside the active worker.
#[derive(Debug, Clone)]
enum OpenHandle {
    ReadVfs {
        file_id: FileId,
        bytes: Arc<[u8]>,
        content_hash: ContentHash,
        cursor: usize,
        is_tex: bool,
    },
    ReadExternal {
        key: String,
        track_external: bool,
        bytes: Arc<[u8]>,
        content_hash: ContentHash,
        cursor: usize,
        is_tex: bool,
    },
    WriteBuffer {
        kind: OutputKind,
        aux_key: Option<String>,
        buffer: Vec<u8>,
        cursor: usize,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OutputKind {
    Xdv,
    SyncTex,
    Log,
    Aux,
    Other,
}

/// Snapshot process kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SnapshotKind {
    /// Captured immediately after `\begin{document}`. Never evicted by budget pressure.
    Preamble,
    /// Captured after completing a body page.
    Body,
}

/// Live sleeping child snapshot waiting to be resumed or reaped.
struct Snapshot {
    pid: u32,
    is_direct_child: bool,
    channel: WorkerChannel,
    kind: SnapshotKind,
    pages_completed: u32,
    seen_files: BTreeMap<FileId, SeenFileState>,
    seen_external: BTreeMap<String, SeenExternalState>,
    seen_aux: BTreeMap<String, Option<ContentHash>>,
    open_handles: BTreeMap<u32, OpenHandle>,
    written_aux: BTreeMap<String, Vec<u8>>,
    log_bytes: Vec<u8>,
    xdv_translator: XdvTranslator,
    synctex_stream: SyncTexStream,
    cached_pages: Vec<Arc<PageScene>>,
}

impl std::fmt::Debug for Snapshot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Snapshot")
            .field("pid", &self.pid)
            .field("kind", &self.kind)
            .field("pages_completed", &self.pages_completed)
            .field("seen_file_count", &self.seen_files.len())
            .finish()
    }
}

impl Snapshot {
    fn is_valid_for_edits(
        &self,
        edit_offsets: &BTreeMap<FileId, usize>,
        current_hashes: &BTreeMap<FileId, ContentHash>,
    ) -> bool {
        for (&fid, seen) in &self.seen_files {
            if let Some(&edit_offset) = edit_offsets.get(&fid) {
                if seen.seen_pos > (edit_offset as u64) {
                    return false;
                }
            } else if let Some(&current_hash) = current_hashes.get(&fid) {
                if seen.content_hash != current_hash {
                    return false;
                }
            } else {
                // File was removed or could not be read; conservatively invalidate.
                return false;
            }
        }
        true
    }

    fn is_valid_for_aux(&self, aux_buffers: &BTreeMap<String, AuxBuffer>) -> bool {
        for (key, seen_hash) in &self.seen_aux {
            let current_hash = aux_buffers.get(key).map(|entry| entry.hash);
            if *seen_hash != current_hash {
                return false;
            }
        }
        true
    }

    fn is_valid_for_external(
        &self,
        resolver: &mut TexAssetResolver,
        root_file: FileId,
        vfs: &Vfs,
    ) -> bool {
        for (key, seen) in &self.seen_external {
            let Some(resolved) = resolver.resolve_read(key, Some(root_file), vfs) else {
                return false;
            };
            if resolved.hash != seen.content_hash {
                return false;
            }
        }
        true
    }
}

/// State of the currently executing worker process.
struct ActiveWorker {
    pid: u32,
    is_direct_child: bool,
    channel: WorkerChannel,
    seen_files: BTreeMap<FileId, SeenFileState>,
    seen_external: BTreeMap<String, SeenExternalState>,
    seen_aux: BTreeMap<String, Option<ContentHash>>,
    open_handles: BTreeMap<u32, OpenHandle>,
    written_aux: BTreeMap<String, Vec<u8>>,
    log_bytes: Vec<u8>,
    xdv_translator: XdvTranslator,
    synctex_stream: SyncTexStream,
    pages_completed: u32,
    pending_xdv_pages: VecDeque<PageScene>,
    pending_synctex_sheets: VecDeque<SyncTexSheet>,
    pages_in_run: Vec<Arc<PageScene>>,
    pages_executed_this_run: Vec<u32>,
    preamble_checkpoint_taken: bool,
    last_checkpointed_page: Option<u32>,
    fork_pending: Option<PendingFork>,
    preserve_on_next_read: bool,
    /// Whether the worker closed its log, which is the last thing TeX does.
    log_closed: bool,
}

#[derive(Debug, Clone, Copy)]
struct PendingFork {
    kind: SnapshotKind,
    pages_completed: u32,
}

struct SinglePassOutcome {
    final_pages: Vec<Arc<PageScene>>,
    pages_executed: Vec<u32>,
    resumed_from_snapshot: Option<u32>,
    diagnostics: Vec<Diagnostic>,
    stopped_early: bool,
    written_aux: BTreeMap<String, Vec<u8>>,
    /// `.bbl` files that the document tried to read.
    requested_bibliographies: Vec<String>,
    /// Named destinations, bookmarks and the like of the executed run; `None` when no worker
    /// finished.
    document: Option<(DestinationTable, DocumentRecord)>,
}

/// Coordinator managing checkpointed TeX workers, snapshots, 3-tier asset resolution, image
/// bounds cache, auxiliary convergence, and streaming page assembly.
pub(crate) struct SnapshotCoordinator {
    config: TexBridgeConfig,
    root_file: Option<FileId>,
    snapshots: Vec<Snapshot>,
    active_worker: Option<ActiveWorker>,
    asset_resolver: TexAssetResolver,
    pic_cache: PicBoundsCache,
    aux_buffers: BTreeMap<String, AuxBuffer>,
    bibliographies: BibliographyRunner,
    last_served_bytes: BTreeMap<FileId, Arc<[u8]>>,
    pending_edit_offsets: BTreeMap<FileId, usize>,
    pending_changed_files: BTreeSet<FileId>,
    spans: SourceSpanStore,
    resources: ResourceRegistry,
    last_pages: Vec<Arc<PageScene>>,
    destinations: DestinationTable,
    document: DocumentRecord,
    properties: Arc<DocumentProperties>,
    last_stats: TexCompileStats,
    needs_recompile: bool,
    root_restarts: u64,
}

impl std::fmt::Debug for SnapshotCoordinator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SnapshotCoordinator")
            .field("root_file", &self.root_file)
            .field("snapshot_count", &self.snapshots.len())
            .field("has_active_worker", &self.active_worker.is_some())
            .field("pic_cache_len", &self.pic_cache.len())
            .field("aux_buffer_count", &self.aux_buffers.len())
            .field("last_page_count", &self.last_pages.len())
            .finish()
    }
}

impl Drop for SnapshotCoordinator {
    fn drop(&mut self) {
        self.shutdown_all_processes();
    }
}

impl SnapshotCoordinator {
    pub(crate) fn new(config: TexBridgeConfig) -> Self {
        let asset_resolver = TexAssetResolver::from_config(&config);
        Self {
            config,
            root_file: None,
            snapshots: Vec::new(),
            active_worker: None,
            asset_resolver,
            pic_cache: PicBoundsCache::new(),
            aux_buffers: BTreeMap::new(),
            bibliographies: BibliographyRunner::default(),
            last_served_bytes: BTreeMap::new(),
            pending_edit_offsets: BTreeMap::new(),
            pending_changed_files: BTreeSet::new(),
            spans: SourceSpanStore::new(),
            resources: ResourceRegistry::new(),
            last_pages: Vec::new(),
            destinations: DestinationTable::new(),
            document: DocumentRecord::default(),
            properties: Arc::default(),
            last_stats: TexCompileStats::default(),
            needs_recompile: true,
            root_restarts: 0,
        }
    }

    pub(crate) fn open_root(&mut self, root_file: FileId, vfs: &Vfs) -> Result<(), TexBridgeError> {
        self.shutdown_all_processes();
        self.root_file = Some(root_file);
        self.pic_cache = PicBoundsCache::new();
        self.aux_buffers.clear();
        self.bibliographies = BibliographyRunner::default();
        self.last_served_bytes.clear();
        self.pending_edit_offsets.clear();
        self.pending_changed_files.clear();
        self.spans.clear();
        self.resources = ResourceRegistry::new();
        self.last_pages.clear();
        self.destinations.clear();
        self.document = DocumentRecord::default();
        self.properties = Arc::default();
        self.last_stats = TexCompileStats::default();
        self.needs_recompile = true;
        self.spans.ensure_indexed(root_file, vfs)?;
        Ok(())
    }

    /// Bytes of the fonts that the current resources refer to.
    fn embeddable_fonts(&self) -> BTreeMap<ContentHash, Arc<[u8]>> {
        let data = self.asset_resolver.font_data();
        self.resources
            .fonts()
            .filter_map(|font| {
                let bytes = data.get(&font.content_hash)?;
                Some((font.content_hash, Arc::clone(bytes)))
            })
            .collect()
    }

    pub(crate) fn notify_vfs_change(&mut self, changed_files: &[FileId], vfs: &Vfs) {
        let is_font = |&fid: &FileId| vfs.path(fid).is_ok_and(is_font_path);
        if changed_files.iter().any(is_font) {
            self.asset_resolver.forget_fonts();
        }
        for &fid in changed_files {
            self.pending_changed_files.insert(fid);
            if let Ok(resolved) = vfs.read(fid) {
                if let Some(prev) = self.last_served_bytes.get(&fid) {
                    if let Some(diff_pos) = first_diff_offset(prev, &resolved.bytes) {
                        self.record_edit_offset(fid, diff_pos);
                    }
                } else {
                    self.record_edit_offset(fid, 0);
                }
            } else {
                self.record_edit_offset(fid, 0);
            }
        }
        self.needs_recompile = true;
    }

    pub(crate) fn notify_edit(&mut self, summary: &EditSummary, _vfs: &Vfs) {
        if summary.is_noop() {
            return;
        }
        self.pending_changed_files.insert(summary.file_id);
        self.record_edit_offset(summary.file_id, summary.affected_range.start);
        self.needs_recompile = true;
    }

    fn record_edit_offset(&mut self, file_id: FileId, offset: usize) {
        self.pending_edit_offsets
            .entry(file_id)
            .and_modify(|cur| *cur = (*cur).min(offset))
            .or_insert(offset);
    }

    pub(crate) fn snapshot_count(&self) -> usize {
        self.snapshots.len()
    }

    pub(crate) fn has_preamble_snapshot(&self) -> bool {
        self.snapshots
            .iter()
            .any(|s| s.kind == SnapshotKind::Preamble)
    }

    pub(crate) fn snapshot_pids(&self) -> Vec<u32> {
        self.snapshots.iter().map(|s| s.pid).collect()
    }

    pub(crate) fn snapshot_pages(&self) -> Vec<u32> {
        self.snapshots.iter().map(|s| s.pages_completed).collect()
    }

    pub(crate) fn last_run_stats(&self) -> &TexCompileStats {
        &self.last_stats
    }

    pub(crate) fn resources(&self) -> &ResourceRegistry {
        &self.resources
    }

    pub(crate) fn span_table(&self, file_id: FileId) -> Option<SpanTable> {
        self.spans.span_table(file_id)
    }

    pub(crate) fn line_index(&self, file_id: FileId) -> Option<LineIndex> {
        self.spans.line_index(file_id)
    }

    pub(crate) fn compile(
        &mut self,
        vfs: &Vfs,
        stop_after_page: Option<u32>,
        cancel: &CancelToken,
    ) -> Result<CompileOutput, TexBridgeError> {
        cancel.check().map_err(|_| TexBridgeError::Cancelled)?;
        let root_file = self.root_file.ok_or(TexBridgeError::RootNotOpened)?;
        let start = Instant::now();

        // Update source span index for modified files.
        let changed: Vec<FileId> = self.pending_changed_files.iter().copied().collect();
        self.pending_changed_files.clear();
        for fid in changed {
            let _ = self.spans.ensure_indexed(fid, vfs);
        }
        self.spans.ensure_indexed(root_file, vfs)?;

        // Invalidate snapshots whose SEEN watermark violates any pending edit or auxiliary hash.
        let mut killed_pids = self.invalidate_affected_snapshots(vfs, root_file);
        self.pending_edit_offsets.clear();

        let prev_pages = self.last_pages.clone();
        let max_passes = if stop_after_page.is_some() {
            1
        } else {
            MAX_CONVERGENCE_PASSES
        };

        let mut passes_run = 0u32;
        let mut aux_converged = true;
        let mut last_outcome: Option<SinglePassOutcome> = None;

        for pass_idx in 1..=max_passes {
            cancel.check().map_err(|_| TexBridgeError::Cancelled)?;
            passes_run = pass_idx;

            let outcome = self.compile_single_pass(vfs, root_file, stop_after_page, cancel)?;
            let pass_fatal = outcome
                .diagnostics
                .iter()
                .any(|d| d.severity == Severity::Error);
            let pass_stopped_early = outcome.stopped_early;

            let mut aux_changed = false;
            if !pass_fatal && !pass_stopped_early {
                for (aux_key, bytes) in &outcome.written_aux {
                    let new_hash = ContentHash::hash_bytes(bytes);
                    let prev_hash = self.aux_buffers.get(aux_key).map(|entry| entry.hash);
                    if prev_hash != Some(new_hash) {
                        aux_changed = true;
                        self.aux_buffers.insert(
                            aux_key.clone(),
                            AuxBuffer {
                                bytes: Arc::from(bytes.as_slice()),
                                hash: new_hash,
                            },
                        );
                    }
                }
                // The viewport doesn't wait for this; the background run that follows does it.
                if stop_after_page.is_none() {
                    let requested = &outcome.requested_bibliographies;
                    aux_changed |= self.update_bibliographies(requested, vfs, root_file, cancel)?;
                }
            }

            last_outcome = Some(outcome);

            if pass_fatal || pass_stopped_early {
                break;
            }

            if aux_changed {
                let aux_killed = self.invalidate_aux_affected_snapshots();
                killed_pids.extend(aux_killed);
                if pass_idx < max_passes {
                    continue;
                }
                aux_converged = false;
            } else {
                aux_converged = true;
                break;
            }
        }

        let outcome = last_outcome.unwrap_or_else(|| SinglePassOutcome {
            final_pages: prev_pages.clone(),
            pages_executed: Vec::new(),
            resumed_from_snapshot: None,
            diagnostics: Vec::new(),
            stopped_early: false,
            written_aux: BTreeMap::new(),
            requested_bibliographies: Vec::new(),
            document: None,
        });

        let mut final_pages = outcome.final_pages;
        let pages_executed = outcome.pages_executed;
        let resumed_from_snapshot = outcome.resumed_from_snapshot;
        let mut diagnostics = outcome.diagnostics;
        diagnostics.extend(self.bibliography_diagnostics(root_file, vfs));
        let stopped_early = outcome.stopped_early;

        let has_fatal_error = diagnostics.iter().any(|d| d.severity == Severity::Error);
        let gave_up = has_fatal_error && final_pages.len() < prev_pages.len() && !stopped_early;

        // Resolve internal links now that destinations on later pages are known.
        if let Some((destinations, mut document)) = outcome.document {
            if stopped_early || gave_up {
                // The run only refreshes the pages that it reached.
                self.destinations.extend(destinations);
                document.fill_from(&self.document, final_pages.len());
            } else {
                self.destinations = destinations;
            }
            self.document = document;
            self.properties = self
                .document
                .properties(&self.destinations, &self.properties);
        }
        let page_count = u32::try_from(final_pages.len()).unwrap_or(u32::MAX);
        for page in &mut final_pages {
            let resolved =
                resolve_named_links(page, &self.destinations, page_count, &self.resources)?;
            if let Some(resolved) = resolved {
                *page = Arc::new(resolved);
            }
        }

        // Compute changed pages against previous compile.
        let mut updated_pages = Vec::new();
        for (idx, page) in final_pages.iter().enumerate() {
            let changed = prev_pages
                .get(idx)
                .is_none_or(|prev| prev.pdf_hash != page.pdf_hash);
            if changed {
                updated_pages.push(idx as u32);
            }
        }

        // Only replace last_pages if we didn't hit a hard error with zero pages.
        let output_pages = if gave_up {
            let mut merged = final_pages;
            for p in prev_pages.iter().skip(merged.len()) {
                merged.push(Arc::clone(p));
            }
            merged
        } else {
            final_pages
        };
        if !has_fatal_error || !output_pages.is_empty() {
            self.last_pages = output_pages.clone();
        }
        self.needs_recompile = false;

        let layout_us = start.elapsed().as_micros() as u64;
        let pages_built = output_pages.len() as u32;
        let resources_arc = Arc::new(self.resources.clone());

        let metrics = CompileMetrics {
            parse_us: 0,
            layout_us,
            cache_hits: u64::from(resumed_from_snapshot.unwrap_or(0)),
            cache_misses: pages_executed.len() as u64,
            cache_hit_rate: if pages_built == 0 {
                1.0
            } else {
                f64::from(resumed_from_snapshot.unwrap_or(0)) / f64::from(pages_built)
            },
            passes: passes_run.max(1),
            pages_built,
        };

        self.last_stats = TexCompileStats {
            resumed_from_snapshot,
            pages_executed_this_run: pages_executed,
            snapshots_killed_last_invalidation: killed_pids,
            root_restarts: self.root_restarts,
            pic_cache_hits: self.pic_cache.hits(),
            pic_cache_misses: self.pic_cache.misses(),
        };

        Ok(CompileOutput {
            pages: output_pages,
            updated_pages,
            font_data: self.embeddable_fonts(),
            image_data: self.asset_resolver.image_data().clone(),
            resources: resources_arc,
            properties: Arc::clone(&self.properties),
            diagnostics,
            converged: !stopped_early && !has_fatal_error && aux_converged,
            metrics,
        })
    }

    fn compile_single_pass(
        &mut self,
        vfs: &Vfs,
        root_file: FileId,
        stop_after_page: Option<u32>,
        cancel: &CancelToken,
    ) -> Result<SinglePassOutcome, TexBridgeError> {
        // Terminate any lingering active worker before launching or resuming.
        self.terminate_active_worker();

        // Resume latest surviving snapshot or spawn a fresh root worker.
        let mut resumed_from_snapshot = None;
        if let Some(surviving_idx) = self.find_best_surviving_snapshot(stop_after_page) {
            if self.config.handshake_mode == HandshakeMode::TeXpresso {
                // Later snapshots descend from this one, which sleeps until its child exits.
                let descendants = self.snapshots.split_off(surviving_idx + 1);
                self.reap_doomed_snapshots(descendants);
            }
            let mut snap = self.snapshots.remove(surviving_idx);
            // Send FLSH immediately so worker flushes read-ahead buffers, and rewind every
            // server-side ReadVfs cursor to the snapshot's exact observed `seen_pos`.
            let _ = snap.channel.send(ServerMessage::Flush);
            for handle in snap.open_handles.values_mut() {
                match handle {
                    OpenHandle::ReadVfs {
                        file_id, cursor, ..
                    } => {
                        if let Some(seen) = snap.seen_files.get(file_id) {
                            *cursor = seen.seen_pos as usize;
                        }
                    }
                    OpenHandle::ReadExternal {
                        key,
                        track_external: true,
                        cursor,
                        ..
                    } => {
                        if let Some(seen) = snap.seen_external.get(key) {
                            *cursor = seen.seen_pos as usize;
                        }
                    }
                    OpenHandle::ReadExternal { .. } | OpenHandle::WriteBuffer { .. } => {}
                }
            }
            let mut pages_in_run = snap.cached_pages.clone();
            if let Some(limit) = stop_after_page {
                pages_in_run.truncate((limit as usize).saturating_add(1));
            }
            resumed_from_snapshot = Some(snap.pages_completed);
            let worker = ActiveWorker {
                pid: snap.pid,
                is_direct_child: snap.is_direct_child,
                channel: snap.channel,
                seen_files: snap.seen_files,
                seen_external: snap.seen_external,
                seen_aux: snap.seen_aux,
                open_handles: snap.open_handles,
                written_aux: snap.written_aux,
                log_bytes: snap.log_bytes,
                xdv_translator: snap.xdv_translator,
                synctex_stream: snap.synctex_stream,
                pages_completed: snap.pages_completed,
                pending_xdv_pages: VecDeque::new(),
                pending_synctex_sheets: VecDeque::new(),
                pages_in_run,
                pages_executed_this_run: Vec::new(),
                preamble_checkpoint_taken: true,
                last_checkpointed_page: Some(snap.pages_completed),
                fork_pending: None,
                preserve_on_next_read: true,
                log_closed: false,
            };
            self.active_worker = Some(worker);
        } else {
            let worker = self.spawn_fresh_root_worker(root_file, vfs)?;
            self.root_restarts = self.root_restarts.saturating_add(1);
            self.active_worker = Some(worker);
        }

        let mut diagnostics = Vec::new();
        let mut run_error: Option<TexBridgeError> = None;
        let mut stopped_early = false;

        // Drive the IPC loop until DONE, early viewport stop, cancellation, or worker crash.
        loop {
            if cancel.is_cancelled() {
                self.terminate_active_worker();
                return Err(TexBridgeError::Cancelled);
            }

            let Some(mut worker) = self.active_worker.take() else {
                break;
            };

            let frame = worker.channel.receive();
            let (request, child_stream) = match frame {
                Ok(Some(pair)) => pair,
                Ok(None) => {
                    // Clean EOF without explicit DONE.
                    let cut_short = worker.channel.is_texpresso() && !worker.log_closed;
                    let _ = self.pair_ready_pages(&mut worker, vfs, root_file);
                    Self::flush_unpaired_xdv_pages(&mut worker);
                    Self::flush_open_aux_buffers(&mut worker);
                    let log_text = String::from_utf8_lossy(&worker.log_bytes).into_owned();
                    diagnostics.extend(parse_tex_log(
                        &log_text,
                        Some(root_file),
                        vfs,
                        &mut self.spans,
                    ));
                    if cut_short && diagnostics.iter().all(|d| d.severity != Severity::Error) {
                        diagnostics.push(Diagnostic::new(
                            Severity::Error,
                            DiagnosticCode::SyntaxError,
                            SpanId::DETACHED,
                            None,
                            "TeX worker exited before finishing the document",
                            None,
                        ));
                    }
                    let _ = terminate_and_reap(
                        worker.pid,
                        worker.is_direct_child,
                        self.config.termination_grace_period,
                    );
                    self.active_worker = Some(worker);
                    break;
                }
                Err(err) => {
                    let log_text = String::from_utf8_lossy(&worker.log_bytes).into_owned();
                    diagnostics.extend(parse_tex_log(
                        &log_text,
                        Some(root_file),
                        vfs,
                        &mut self.spans,
                    ));
                    let _ = terminate_and_reap(
                        worker.pid,
                        worker.is_direct_child,
                        self.config.termination_grace_period,
                    );
                    run_error = Some(err);
                    break;
                }
            };

            match self.handle_request(&mut worker, request, child_stream, vfs, root_file) {
                Ok(LoopControl::Continue) => {
                    if let Some(limit) = stop_after_page
                        && worker.pages_completed > limit
                    {
                        stopped_early = true;
                        let _ = terminate_and_reap(
                            worker.pid,
                            worker.is_direct_child,
                            self.config.termination_grace_period,
                        );
                        self.active_worker = Some(worker);
                        break;
                    }
                    self.active_worker = Some(worker);
                }
                Ok(LoopControl::Done(exit_code)) => {
                    let _ = self.pair_ready_pages(&mut worker, vfs, root_file);
                    Self::flush_unpaired_xdv_pages(&mut worker);
                    Self::flush_open_aux_buffers(&mut worker);
                    let log_text = String::from_utf8_lossy(&worker.log_bytes).into_owned();
                    let parsed_diags =
                        parse_tex_log(&log_text, Some(root_file), vfs, &mut self.spans);
                    if exit_code != 0 && parsed_diags.is_empty() {
                        diagnostics.push(Diagnostic::new(
                            Severity::Error,
                            DiagnosticCode::SyntaxError,
                            SpanId::DETACHED,
                            None,
                            format!("TeX worker exited with status {exit_code}"),
                            None,
                        ));
                    }
                    diagnostics.extend(parsed_diags);
                    let _ = terminate_and_reap(
                        worker.pid,
                        worker.is_direct_child,
                        self.config.termination_grace_period,
                    );
                    self.active_worker = Some(worker);
                    break;
                }
                Err(err) => {
                    let log_text = String::from_utf8_lossy(&worker.log_bytes).into_owned();
                    diagnostics.extend(parse_tex_log(
                        &log_text,
                        Some(root_file),
                        vfs,
                        &mut self.spans,
                    ));
                    let _ = terminate_and_reap(
                        worker.pid,
                        worker.is_direct_child,
                        self.config.termination_grace_period,
                    );
                    run_error = Some(err);
                    break;
                }
            }
        }

        if let Some(worker) = self.active_worker.take() {
            diagnostics.extend(
                worker
                    .xdv_translator
                    .warnings()
                    .iter()
                    .map(XdvWarning::to_diagnostic),
            );
            Ok(SinglePassOutcome {
                final_pages: worker.pages_in_run,
                pages_executed: worker.pages_executed_this_run,
                resumed_from_snapshot,
                diagnostics,
                stopped_early,
                requested_bibliographies: worker
                    .seen_aux
                    .into_keys()
                    .filter(|key| key.ends_with(".bbl"))
                    .collect(),
                written_aux: worker.written_aux,
                document: Some((
                    worker.xdv_translator.destinations().clone(),
                    worker.xdv_translator.document().clone(),
                )),
            })
        } else if let Some(err) = run_error {
            if self.last_pages.is_empty() {
                return Err(err);
            }
            diagnostics.push(Diagnostic::new(
                Severity::Error,
                DiagnosticCode::SyntaxError,
                SpanId::DETACHED,
                None,
                err.to_string(),
                None,
            ));
            Ok(SinglePassOutcome {
                final_pages: self.last_pages.clone(),
                pages_executed: Vec::new(),
                resumed_from_snapshot,
                diagnostics,
                stopped_early,
                written_aux: BTreeMap::new(),
                requested_bibliographies: Vec::new(),
                document: None,
            })
        } else {
            Ok(SinglePassOutcome {
                final_pages: self.last_pages.clone(),
                pages_executed: Vec::new(),
                resumed_from_snapshot,
                diagnostics,
                stopped_early,
                written_aux: BTreeMap::new(),
                requested_bibliographies: Vec::new(),
                document: None,
            })
        }
    }

    /// Generates the `requested` `.bbl` files that the project doesn't have, and returns whether any
    /// of them changed.
    fn update_bibliographies(
        &mut self,
        requested: &[String],
        vfs: &Vfs,
        root_file: FileId,
        cancel: &CancelToken,
    ) -> Result<bool, TexBridgeError> {
        if !self.config.allow_system_tex_search {
            return Ok(false);
        }
        let env = tex_search_env(&self.config);
        let mut changed = false;
        for key in requested {
            let resolver = &mut self.asset_resolver;
            let bibliography = if resolver.resolve_read(key, Some(root_file), vfs).is_some() {
                self.bibliographies.forget(key);
                Bibliography::Empty
            } else {
                let aux_buffers = &self.aux_buffers;
                let mut read = |name: &str| match aux_buffers.get(&normalize_aux_key(name)) {
                    Some(written) => Some(Arc::clone(&written.bytes)),
                    None => resolver
                        .resolve_read(name, Some(root_file), vfs)
                        .map(|asset| asset.bytes),
                };
                self.bibliographies.run(key, &mut read, &env, cancel)?
            };
            changed |= match bibliography {
                Bibliography::Generated(bytes) => {
                    let hash = ContentHash::hash_bytes(&bytes);
                    let previous = self
                        .aux_buffers
                        .insert(key.clone(), AuxBuffer { bytes, hash });
                    previous.is_none_or(|previous| previous.hash != hash)
                }
                Bibliography::Empty => self.aux_buffers.remove(key).is_some(),
                Bibliography::Failed => false,
            };
        }
        Ok(changed)
    }

    fn bibliography_diagnostics(&mut self, root_file: FileId, vfs: &Vfs) -> Vec<Diagnostic> {
        let mut diagnostics = Vec::new();
        for error in self.bibliographies.errors() {
            let (file, line) = error.location.clone().unzip();
            let file = file.and_then(|file| resolve_path(&file, Some(root_file), vfs));
            let (span, location) = resolve_diag_location(file, line, vfs, &mut self.spans);
            // The pages are still valid, so this must not look like a failed compile.
            diagnostics.push(Diagnostic::new(
                Severity::Warning,
                DiagnosticCode::LayoutWarning,
                span,
                location,
                error.message.clone(),
                None,
            ));
        }
        diagnostics
    }

    fn spawn_fresh_root_worker(
        &self,
        root_file: FileId,
        vfs: &Vfs,
    ) -> Result<ActiveWorker, TexBridgeError> {
        let launched = WorkerLauncher::launch(&self.config, vfs.path(root_file)?)?;
        Ok(ActiveWorker {
            pid: launched.pid,
            is_direct_child: true,
            channel: WorkerChannel::new(launched.stream, self.config.handshake_mode),
            seen_files: BTreeMap::new(),
            seen_external: BTreeMap::new(),
            seen_aux: BTreeMap::new(),
            open_handles: BTreeMap::new(),
            written_aux: BTreeMap::new(),
            log_bytes: Vec::new(),
            xdv_translator: XdvTranslator::new(
                self.config.default_page_size,
                self.config.page_origin_pt,
            ),
            synctex_stream: SyncTexStream::new(),
            pages_completed: 0,
            pending_xdv_pages: VecDeque::new(),
            pending_synctex_sheets: VecDeque::new(),
            pages_in_run: Vec::new(),
            pages_executed_this_run: Vec::new(),
            preamble_checkpoint_taken: false,
            last_checkpointed_page: None,
            fork_pending: None,
            preserve_on_next_read: false,
            log_closed: false,
        })
    }

    fn find_best_surviving_snapshot(&self, stop_after_page: Option<u32>) -> Option<usize> {
        let mut best: Option<usize> = None;
        for (idx, snap) in self.snapshots.iter().enumerate() {
            if let Some(limit) = stop_after_page
                && snap.pages_completed > limit.saturating_add(1)
            {
                continue;
            }
            let replace = match best {
                None => true,
                Some(b_idx) => {
                    let b = &self.snapshots[b_idx];
                    snap.pages_completed > b.pages_completed
                        || (snap.pages_completed == b.pages_completed
                            && snap.kind == SnapshotKind::Body
                            && b.kind == SnapshotKind::Preamble)
                }
            };
            if replace {
                best = Some(idx);
            }
        }
        best
    }

    fn invalidate_affected_snapshots(&mut self, vfs: &Vfs, root_file: FileId) -> Vec<u32> {
        let has_edits = !self.pending_edit_offsets.is_empty();
        let has_external = self.snapshots.iter().any(|s| !s.seen_external.is_empty());
        let has_aux = self.snapshots.iter().any(|s| !s.seen_aux.is_empty());

        if !has_edits && !has_external && !has_aux {
            return Vec::new();
        }

        let mut current_hashes = BTreeMap::new();
        if has_edits {
            let all_seen_files: BTreeSet<FileId> = self
                .snapshots
                .iter()
                .flat_map(|s| s.seen_files.keys().copied())
                .collect();
            for fid in all_seen_files {
                if let Ok(resolved) = vfs.read(fid) {
                    current_hashes.insert(fid, resolved.hash);
                }
            }
        }

        let mut survivors = Vec::with_capacity(self.snapshots.len());
        let mut doomed = Vec::new();
        for mut snap in self.snapshots.drain(..) {
            let vfs_ok =
                !has_edits || snap.is_valid_for_edits(&self.pending_edit_offsets, &current_hashes);
            let aux_ok = snap.is_valid_for_aux(&self.aux_buffers);
            let ext_ok = if vfs_ok && aux_ok && !snap.seen_external.is_empty() {
                snap.is_valid_for_external(&mut self.asset_resolver, root_file, vfs)
            } else {
                true
            };

            if vfs_ok && aux_ok && ext_ok {
                if has_edits {
                    for (&fid, seen) in &mut snap.seen_files {
                        if self.pending_edit_offsets.contains_key(&fid)
                            && let Some(&new_hash) = current_hashes.get(&fid)
                        {
                            seen.content_hash = new_hash;
                        }
                    }
                }
                survivors.push(snap);
            } else {
                doomed.push(snap);
            }
        }
        self.snapshots = survivors;

        self.reap_doomed_snapshots(doomed)
    }

    fn invalidate_aux_affected_snapshots(&mut self) -> Vec<u32> {
        let mut survivors = Vec::with_capacity(self.snapshots.len());
        let mut doomed = Vec::new();
        for snap in self.snapshots.drain(..) {
            if snap.is_valid_for_aux(&self.aux_buffers) {
                survivors.push(snap);
            } else {
                doomed.push(snap);
            }
        }
        self.snapshots = survivors;
        self.reap_doomed_snapshots(doomed)
    }

    fn reap_doomed_snapshots(&self, doomed: Vec<Snapshot>) -> Vec<u32> {
        let mut killed = Vec::with_capacity(doomed.len());
        for snap in doomed.into_iter().rev() {
            let pid = snap.pid;
            let is_direct = snap.is_direct_child;
            drop(snap.channel);
            let _ = terminate_and_reap(pid, is_direct, self.config.termination_grace_period);
            killed.push(pid);
        }
        killed
    }

    /// Replaces the bytes behind an open input whose file changed since the snapshot was taken.
    fn refresh_read_handle(&mut self, worker: &mut ActiveWorker, worker_fd: u32, vfs: &Vfs) {
        if let Some(OpenHandle::ReadVfs {
            file_id,
            bytes,
            content_hash,
            cursor,
            ..
        }) = worker.open_handles.get_mut(&worker_fd)
            && let Ok(resolved) = vfs.read(*file_id)
            && *content_hash != resolved.hash
        {
            *bytes = Arc::clone(&resolved.bytes);
            *content_hash = resolved.hash;
            *cursor = (*cursor).min(resolved.bytes.len());
            if let Some(seen) = worker.seen_files.get_mut(file_id) {
                seen.content_hash = resolved.hash;
            }
            self.last_served_bytes
                .insert(*file_id, Arc::clone(&resolved.bytes));
        }
    }

    fn has_input(
        &mut self,
        worker: &ActiveWorker,
        path: &str,
        root_file: FileId,
        vfs: &Vfs,
    ) -> bool {
        let key = normalize_aux_key(path);
        worker.written_aux.contains_key(&key)
            || self.lookup_aux_buffer(&key).is_some()
            || self
                .asset_resolver
                .resolve_read(path, Some(root_file), vfs)
                .is_some()
    }

    fn handle_request(
        &mut self,
        worker: &mut ActiveWorker,
        request: WorkerRequest,
        child_stream: Option<UnixStream>,
        vfs: &Vfs,
        root_file: FileId,
    ) -> Result<LoopControl, TexBridgeError> {
        let msg = match request {
            WorkerRequest::Message(msg) => msg,
            WorkerRequest::OpenInput {
                file_id,
                path,
                extensions,
            } => {
                // The worker only adds extensions when it searches the host tree.
                let full_name = std::iter::once("")
                    .chain(extensions.iter().copied())
                    .map(|extension| format!("{path}{extension}"))
                    .find(|name| self.has_input(worker, name, root_file, vfs));
                ClientMessage::Open {
                    file_id,
                    mode: OpenMode::Read,
                    path: full_name.unwrap_or(path),
                }
            }
            WorkerRequest::ReadAt {
                file_id,
                pos,
                max_len,
            } => {
                if let Some(
                    OpenHandle::ReadVfs { cursor, .. } | OpenHandle::ReadExternal { cursor, .. },
                ) = worker.open_handles.get_mut(&file_id)
                {
                    *cursor = pos as usize;
                }
                ClientMessage::Read { file_id, max_len }
            }
            WorkerRequest::Size { file_id } => {
                self.refresh_read_handle(worker, file_id, vfs);
                let size = match worker.open_handles.get(&file_id) {
                    Some(
                        OpenHandle::ReadVfs { bytes, .. } | OpenHandle::ReadExternal { bytes, .. },
                    ) => bytes.len(),
                    _ => 0,
                };
                let size = u32::try_from(size).map_err(|_| {
                    TexBridgeError::Protocol(format!("file of {size} bytes is too large"))
                })?;
                worker.channel.send_size(size)?;
                return Ok(LoopControl::Continue);
            }
            WorkerRequest::ModTime => {
                // Files in the VFS have no modification time.
                worker.channel.send_mod_time(0)?;
                return Ok(LoopControl::Continue);
            }
        };
        self.handle_client_message(worker, msg, child_stream, vfs, root_file)
    }

    fn handle_client_message(
        &mut self,
        worker: &mut ActiveWorker,
        msg: ClientMessage,
        child_stream: Option<UnixStream>,
        vfs: &Vfs,
        root_file: FileId,
    ) -> Result<LoopControl, TexBridgeError> {
        match msg {
            ClientMessage::Open {
                file_id: worker_fd,
                mode,
                path,
            } => {
                match mode {
                    OpenMode::Read | OpenMode::ReadWrite => {
                        let aux_key = normalize_aux_key(&path);
                        if let Some(written) = worker.written_aux.get(&aux_key) {
                            // LaTeX reads some files back in the run that wrote them.
                            let bytes: Arc<[u8]> = Arc::from(written.as_slice());
                            worker.open_handles.insert(
                                worker_fd,
                                OpenHandle::ReadExternal {
                                    key: aux_key,
                                    track_external: false,
                                    content_hash: ContentHash::hash_bytes(&bytes),
                                    bytes,
                                    cursor: 0,
                                    is_tex: false,
                                },
                            );
                            worker.channel.send_opened(&path)?;
                            return Ok(LoopControl::Continue);
                        }

                        if is_aux_path(&path) || self.lookup_aux_buffer(&aux_key).is_some() {
                            if let Some(aux_entry) = self.lookup_aux_buffer(&aux_key) {
                                worker
                                    .seen_aux
                                    .insert(aux_key.clone(), Some(aux_entry.hash));
                                worker.open_handles.insert(
                                    worker_fd,
                                    OpenHandle::ReadExternal {
                                        key: aux_key,
                                        track_external: false,
                                        bytes: Arc::clone(&aux_entry.bytes),
                                        content_hash: aux_entry.hash,
                                        cursor: 0,
                                        is_tex: false,
                                    },
                                );
                                worker.channel.send_opened(&path)?;
                                return Ok(LoopControl::Continue);
                            }

                            if let Some(resolved) =
                                self.asset_resolver
                                    .resolve_read(&path, Some(root_file), vfs)
                            {
                                // `seen_files` tracks its content; here only a later buffer matters.
                                worker.seen_aux.entry(aux_key).or_insert(None);
                                self.insert_read_handle(worker, worker_fd, &path, resolved);
                                worker.channel.send_opened(&path)?;
                                return Ok(LoopControl::Continue);
                            }

                            worker.seen_aux.entry(aux_key).or_insert(None);
                            worker.channel.send(ServerMessage::Pass)?;
                            return Ok(LoopControl::Continue);
                        }

                        if let Some(resolved) =
                            self.asset_resolver
                                .resolve_read(&path, Some(root_file), vfs)
                        {
                            self.insert_read_handle(worker, worker_fd, &path, resolved);
                            worker.channel.send_opened(&path)?;
                        } else {
                            worker.seen_aux.entry(aux_key).or_insert(None);
                            worker.channel.send(ServerMessage::Pass)?;
                        }
                    }
                    OpenMode::Write => {
                        let kind = classify_output_path(&path);
                        let aux_key = (kind == OutputKind::Aux).then(|| normalize_aux_key(&path));
                        worker.open_handles.insert(
                            worker_fd,
                            OpenHandle::WriteBuffer {
                                kind,
                                aux_key,
                                buffer: Vec::new(),
                                cursor: 0,
                            },
                        );
                        worker.channel.send_opened(&path)?;
                    }
                }
                Ok(LoopControl::Continue)
            }
            ClientMessage::Read {
                file_id: worker_fd,
                max_len,
            } => {
                // If we just resumed a surviving snapshot, fork immediately so the snapshot itself
                // stays clean and preserved in `self.snapshots` while the child continues
                // execution.
                if worker.preserve_on_next_read {
                    worker.preserve_on_next_read = false;
                    let kind = if worker.pages_completed == 0 {
                        SnapshotKind::Preamble
                    } else {
                        SnapshotKind::Body
                    };
                    worker.fork_pending = Some(PendingFork {
                        kind,
                        pages_completed: worker.pages_completed,
                    });
                    worker.channel.send(ServerMessage::Fork)?;
                    return Ok(LoopControl::Continue);
                }

                self.refresh_read_handle(worker, worker_fd, vfs);

                // Emit a Preamble Snapshot right before reading past `\begin{document}`.
                if !worker.preamble_checkpoint_taken
                    && let Some(OpenHandle::ReadVfs {
                        file_id,
                        bytes,
                        cursor,
                        is_tex: true,
                        ..
                    }) = worker.open_handles.get(&worker_fd)
                    && let Some(seen) = worker.seen_files.get(file_id)
                    && let Some(preamble_end) = find_preamble_end(bytes)
                    && *cursor >= preamble_end
                    && seen.seen_pos >= preamble_end as u64
                {
                    worker.preamble_checkpoint_taken = true;
                    worker.fork_pending = Some(PendingFork {
                        kind: SnapshotKind::Preamble,
                        pages_completed: 0,
                    });
                    worker.channel.send(ServerMessage::Fork)?;
                    return Ok(LoopControl::Continue);
                }

                // Emit a Body Snapshot right after each newly completed page (before reading input
                // for the following page).
                if worker.pages_completed > 0
                    && worker.last_checkpointed_page != Some(worker.pages_completed)
                    && worker.pending_xdv_pages.is_empty()
                    && worker.pending_synctex_sheets.is_empty()
                {
                    worker.last_checkpointed_page = Some(worker.pages_completed);
                    worker.fork_pending = Some(PendingFork {
                        kind: SnapshotKind::Body,
                        pages_completed: worker.pages_completed,
                    });
                    worker.channel.send(ServerMessage::Fork)?;
                    return Ok(LoopControl::Continue);
                }

                let data = match worker.open_handles.get_mut(&worker_fd) {
                    Some(OpenHandle::ReadVfs {
                        bytes,
                        cursor,
                        is_tex,
                        ..
                    })
                    | Some(OpenHandle::ReadExternal {
                        bytes,
                        cursor,
                        is_tex,
                        ..
                    }) => {
                        let start = (*cursor).min(bytes.len());
                        let mut end = start.saturating_add(max_len as usize).min(bytes.len());
                        if *is_tex
                            && !worker.preamble_checkpoint_taken
                            && let Some(preamble_end) = find_preamble_end(bytes)
                            && start < preamble_end
                            && end > preamble_end
                        {
                            end = preamble_end;
                        }
                        let chunk = bytes[start..end].to_vec();
                        *cursor = end;
                        chunk
                    }
                    _ => Vec::new(),
                };
                if data.is_empty()
                    && max_len > 0
                    && let Some(OpenHandle::ReadVfs { file_id, bytes, .. }) =
                        worker.open_handles.get(&worker_fd)
                    && let Some(seen) = worker.seen_files.get_mut(file_id)
                {
                    // The worker now knows where the file ends, so appended text is new to it.
                    seen.seen_pos = seen.seen_pos.max(bytes.len() as u64 + 1);
                }
                worker.channel.send(ServerMessage::Read { data })?;
                Ok(LoopControl::Continue)
            }
            ClientMessage::Seen {
                file_id: worker_fd,
                byte_pos,
            } => {
                match worker.open_handles.get(&worker_fd) {
                    Some(OpenHandle::ReadVfs { file_id, .. }) => {
                        let hash = vfs
                            .read(*file_id)
                            .map(|r| r.hash)
                            .unwrap_or_else(|_| ContentHash::hash_bytes(&[]));
                        let entry = worker.seen_files.entry(*file_id).or_insert(SeenFileState {
                            seen_pos: byte_pos,
                            content_hash: hash,
                        });
                        entry.seen_pos = entry.seen_pos.max(byte_pos);
                        entry.content_hash = hash;
                    }
                    Some(OpenHandle::ReadExternal {
                        key,
                        track_external: true,
                        content_hash,
                        ..
                    }) => {
                        let entry =
                            worker
                                .seen_external
                                .entry(key.clone())
                                .or_insert(SeenExternalState {
                                    seen_pos: byte_pos,
                                    content_hash: *content_hash,
                                });
                        entry.seen_pos = entry.seen_pos.max(byte_pos);
                        entry.content_hash = *content_hash;
                    }
                    _ => {}
                }
                Ok(LoopControl::Continue)
            }
            ClientMessage::Child { pid } => {
                let Some(child_stream) = child_stream else {
                    return Err(TexBridgeError::Protocol(
                        "CHLD message arrived without SCM_RIGHTS socket FD".to_owned(),
                    ));
                };
                let pending = worker.fork_pending.take().unwrap_or(PendingFork {
                    kind: SnapshotKind::Body,
                    pages_completed: worker.pages_completed,
                });

                let parent_pid = worker.pid;
                let parent_direct = worker.is_direct_child;
                let child_channel = WorkerChannel::new(child_stream, self.config.handshake_mode);
                let mut parent_channel = std::mem::replace(&mut worker.channel, child_channel);
                if parent_channel.is_texpresso() {
                    // The parent sleeps until its child exits and only then reads this answer,
                    // while the child repeats the `READ` straight away.
                    parent_channel.send(ServerMessage::Done)?;
                } else {
                    worker.channel.send(ServerMessage::Done)?;
                }
                let snapshot = Snapshot {
                    pid: parent_pid,
                    is_direct_child: parent_direct,
                    channel: parent_channel,
                    kind: pending.kind,
                    pages_completed: pending.pages_completed,
                    seen_files: worker.seen_files.clone(),
                    seen_external: worker.seen_external.clone(),
                    seen_aux: worker.seen_aux.clone(),
                    open_handles: worker.open_handles.clone(),
                    written_aux: worker.written_aux.clone(),
                    log_bytes: worker.log_bytes.clone(),
                    xdv_translator: worker.xdv_translator.clone(),
                    synctex_stream: worker.synctex_stream.clone(),
                    cached_pages: worker.pages_in_run.clone(),
                };
                self.insert_snapshot_with_retention(snapshot);

                worker.pid = pid;
                worker.is_direct_child = false;
                Ok(LoopControl::Continue)
            }
            ClientMessage::Write {
                file_id: worker_fd,
                data,
            } => {
                let kind = if let Some(OpenHandle::WriteBuffer {
                    kind,
                    buffer,
                    cursor,
                    ..
                }) = worker.open_handles.get_mut(&worker_fd)
                {
                    let end = (*cursor).saturating_add(data.len());
                    if end > buffer.len() {
                        buffer.resize(end, 0);
                    }
                    buffer[*cursor..end].copy_from_slice(&data);
                    *cursor = end;
                    *kind
                } else {
                    OutputKind::Other
                };

                match kind {
                    OutputKind::Xdv => {
                        let pages = worker.xdv_translator.push_bytes_with_resolver(
                            &data,
                            &mut self.resources,
                            Some(vfs),
                            Some(&mut self.asset_resolver),
                        )?;
                        for page in pages {
                            worker.pending_xdv_pages.push_back(page);
                        }
                        let _ = self.pair_ready_pages(worker, vfs, root_file)?;
                    }
                    OutputKind::SyncTex => {
                        let sheets = worker.synctex_stream.push_bytes(&data)?;
                        for sheet in sheets {
                            worker.pending_synctex_sheets.push_back(sheet);
                        }
                        let _ = self.pair_ready_pages(worker, vfs, root_file)?;
                    }
                    OutputKind::Log => {
                        worker.log_bytes.extend_from_slice(&data);
                    }
                    OutputKind::Aux | OutputKind::Other => {}
                }
                worker.channel.send(ServerMessage::Done)?;
                Ok(LoopControl::Continue)
            }
            ClientMessage::Seek {
                file_id: worker_fd,
                pos,
            } => {
                if let Some(handle) = worker.open_handles.get_mut(&worker_fd) {
                    match handle {
                        OpenHandle::ReadVfs { bytes, cursor, .. }
                        | OpenHandle::ReadExternal { bytes, cursor, .. } => {
                            *cursor = (pos as usize).min(bytes.len());
                        }
                        OpenHandle::WriteBuffer { buffer, cursor, .. } => {
                            *cursor = (pos as usize).min(buffer.len());
                        }
                    }
                }
                worker.channel.send(ServerMessage::Done)?;
                Ok(LoopControl::Continue)
            }
            ClientMessage::Close { file_id: worker_fd } => {
                match worker.open_handles.remove(&worker_fd) {
                    Some(OpenHandle::WriteBuffer {
                        kind: OutputKind::Aux,
                        aux_key: Some(key),
                        buffer,
                        ..
                    }) => {
                        worker.written_aux.insert(key, buffer);
                    }
                    Some(OpenHandle::WriteBuffer {
                        kind: OutputKind::Log,
                        ..
                    }) => worker.log_closed = true,
                    _ => {}
                }
                worker.channel.send(ServerMessage::Done)?;
                Ok(LoopControl::Continue)
            }
            ClientMessage::StorePic {
                path,
                kind,
                page,
                bounds,
            } => {
                let hash = self
                    .asset_resolver
                    .content_hash_for_path(&path, Some(root_file), vfs);
                self.pic_cache.insert(path, hash, kind, page, bounds);
                worker.channel.send(ServerMessage::Done)?;
                Ok(LoopControl::Continue)
            }
            ClientMessage::GetPic { path, kind, page } => {
                let hash = self
                    .asset_resolver
                    .content_hash_for_path(&path, Some(root_file), vfs);
                if let Some(bounds) = self.pic_cache.get(&path, hash, kind, page) {
                    worker.channel.send(ServerMessage::PicBounds(bounds))?;
                } else {
                    worker.channel.send(ServerMessage::Pass)?;
                }
                Ok(LoopControl::Continue)
            }
            ClientMessage::Done { exit_code } => Ok(LoopControl::Done(exit_code)),
        }
    }

    fn insert_read_handle(
        &mut self,
        worker: &mut ActiveWorker,
        worker_fd: u32,
        raw_path: &str,
        resolved: crate::asset_resolver::ResolvedAsset,
    ) {
        match resolved.tier {
            AssetTier::Vfs {
                file_id: Some(vfs_fid),
                ..
            } => {
                self.last_served_bytes
                    .insert(vfs_fid, Arc::clone(&resolved.bytes));
                worker.seen_files.entry(vfs_fid).or_insert(SeenFileState {
                    seen_pos: 0,
                    content_hash: resolved.hash,
                });
                worker.open_handles.insert(
                    worker_fd,
                    OpenHandle::ReadVfs {
                        file_id: vfs_fid,
                        bytes: resolved.bytes,
                        content_hash: resolved.hash,
                        cursor: 0,
                        is_tex: resolved.is_tex,
                    },
                );
            }
            AssetTier::Vfs { file_id: None, .. }
            | AssetTier::Bundle { .. }
            | AssetTier::SystemTex { .. } => {
                let key = normalize_aux_key(raw_path);
                worker
                    .seen_external
                    .entry(key.clone())
                    .or_insert(SeenExternalState {
                        seen_pos: 0,
                        content_hash: resolved.hash,
                    });
                worker.open_handles.insert(
                    worker_fd,
                    OpenHandle::ReadExternal {
                        key,
                        track_external: true,
                        bytes: resolved.bytes,
                        content_hash: resolved.hash,
                        cursor: 0,
                        is_tex: resolved.is_tex,
                    },
                );
            }
        }
    }

    fn lookup_aux_buffer(&self, aux_key: &str) -> Option<&AuxBuffer> {
        if let Some(entry) = self.aux_buffers.get(aux_key) {
            return Some(entry);
        }
        let base = aux_key.rsplit('/').next().unwrap_or(aux_key);
        self.aux_buffers.get(base)
    }

    fn flush_open_aux_buffers(worker: &mut ActiveWorker) {
        let open_keys: Vec<u32> = worker
            .open_handles
            .iter()
            .filter_map(|(&fd, h)| match h {
                OpenHandle::WriteBuffer {
                    kind: OutputKind::Aux,
                    aux_key: Some(_),
                    ..
                } => Some(fd),
                _ => None,
            })
            .collect();
        for fd in open_keys {
            if let Some(OpenHandle::WriteBuffer {
                aux_key: Some(key),
                buffer,
                ..
            }) = worker.open_handles.remove(&fd)
            {
                worker.written_aux.insert(key, buffer);
            }
        }
    }

    fn pair_ready_pages(
        &mut self,
        worker: &mut ActiveWorker,
        vfs: &Vfs,
        root_file: FileId,
    ) -> Result<bool, TexBridgeError> {
        let mut paired_any = false;
        while let (Some(_), Some(_)) = (
            worker.pending_xdv_pages.front(),
            worker.pending_synctex_sheets.front(),
        ) {
            let (Some(mut page), Some(sheet)) = (
                worker.pending_xdv_pages.pop_front(),
                worker.pending_synctex_sheets.pop_front(),
            ) else {
                break;
            };
            correlate_page_with_synctex(
                &mut page,
                &sheet,
                worker.synctex_stream.inputs(),
                vfs,
                Some(root_file),
                &mut self.spans,
            )?;
            let page_idx = page.page_index;
            let arc_page = Arc::new(page);
            if (page_idx as usize) < worker.pages_in_run.len() {
                worker.pages_in_run[page_idx as usize] = arc_page;
            } else {
                worker.pages_in_run.push(arc_page);
            }
            worker.pages_executed_this_run.push(page_idx);
            worker.pages_completed = worker.pages_completed.max(page_idx.saturating_add(1));
            paired_any = true;
        }
        Ok(paired_any)
    }

    fn insert_snapshot_with_retention(&mut self, snapshot: Snapshot) {
        if let Some(pos) = self
            .snapshots
            .iter()
            .position(|s| s.kind == snapshot.kind && s.pages_completed == snapshot.pages_completed)
        {
            let old = self.snapshots.remove(pos);
            drop(old.channel);
            let _ = terminate_and_reap(
                old.pid,
                old.is_direct_child,
                self.config.termination_grace_period,
            );
        }

        self.snapshots.push(snapshot);
        self.snapshots.sort_by_key(|s| {
            let kind_rank = u8::from(s.kind == SnapshotKind::Body);
            (s.pages_completed, kind_rank)
        });

        loop {
            let has_preamble = self.has_preamble_snapshot();
            let body_indices: Vec<usize> = self
                .snapshots
                .iter()
                .enumerate()
                .filter_map(|(i, s)| (s.kind == SnapshotKind::Body).then_some(i))
                .collect();
            let body_pages: Vec<u32> = body_indices
                .iter()
                .map(|&i| self.snapshots[i].pages_completed)
                .collect();
            let Some(victim_rel) =
                select_eviction_victim(&body_pages, self.config.max_snapshots, has_preamble)
            else {
                break;
            };
            let victim_idx = body_indices[victim_rel];
            let victim = self.snapshots.remove(victim_idx);
            drop(victim.channel);
            let _ = terminate_and_reap(
                victim.pid,
                victim.is_direct_child,
                self.config.termination_grace_period,
            );
        }
    }

    fn terminate_active_worker(&mut self) {
        if let Some(worker) = self.active_worker.take() {
            drop(worker.channel);
            let _ = terminate_and_reap(
                worker.pid,
                worker.is_direct_child,
                self.config.termination_grace_period,
            );
        }
    }

    fn flush_unpaired_xdv_pages(worker: &mut ActiveWorker) {
        while let Some(page) = worker.pending_xdv_pages.pop_front() {
            let page_idx = page.page_index;
            let arc_page = Arc::new(page);
            if (page_idx as usize) < worker.pages_in_run.len() {
                worker.pages_in_run[page_idx as usize] = arc_page;
            } else {
                worker.pages_in_run.push(arc_page);
            }
            worker.pages_executed_this_run.push(page_idx);
            worker.pages_completed = worker.pages_completed.max(page_idx.saturating_add(1));
        }
    }

    fn shutdown_all_processes(&mut self) {
        self.terminate_active_worker();
        let all = std::mem::take(&mut self.snapshots);
        for snap in all.into_iter().rev() {
            drop(snap.channel);
            let _ = terminate_and_reap(
                snap.pid,
                snap.is_direct_child,
                self.config.termination_grace_period,
            );
        }
    }
}

enum LoopControl {
    Continue,
    Done(i32),
}

/// Whether `path` names a file that [`crate::fonts`] reads.
fn is_font_path(path: &str) -> bool {
    let extension = path.rsplit('.').next().unwrap_or_default();
    [
        "otf", "ttf", "ttc", "otc", "tfm", "vf", "pfb", "pfa", "enc", "map",
    ]
    .iter()
    .any(|known| extension.eq_ignore_ascii_case(known))
}

fn first_diff_offset(a: &[u8], b: &[u8]) -> Option<usize> {
    let min_len = a.len().min(b.len());
    for i in 0..min_len {
        if a[i] != b[i] {
            return Some(i);
        }
    }
    if a.len() != b.len() {
        Some(min_len)
    } else {
        None
    }
}

fn find_preamble_end(bytes: &[u8]) -> Option<usize> {
    const MARKER: &[u8] = b"\\begin{document}";
    let pos = bytes.windows(MARKER.len()).position(|w| w == MARKER)?;
    let after = pos + MARKER.len();
    if let Some(nl) = bytes[after..].iter().position(|&b| b == b'\n') {
        Some(after + nl + 1)
    } else {
        Some(after)
    }
}

fn is_aux_path(path: &str) -> bool {
    let lower = path.trim().to_ascii_lowercase();
    lower.ends_with(".aux") || lower.ends_with(".toc") || lower.ends_with(".bbl")
}

fn normalize_aux_key(path: &str) -> String {
    let replaced = path.trim().replace('\\', "/");
    replaced.strip_prefix("./").unwrap_or(&replaced).to_owned()
}

fn classify_output_path(path: &str) -> OutputKind {
    let lower = path.to_ascii_lowercase();
    if lower.ends_with(".xdv") || lower.ends_with(".dvi") {
        OutputKind::Xdv
    } else if lower.ends_with(".synctex") {
        OutputKind::SyncTex
    } else if lower.ends_with(".log") {
        OutputKind::Log
    } else {
        // Packages read files such as `.out`, `.lof` or `.nav` back in the next run.
        OutputKind::Aux
    }
}
