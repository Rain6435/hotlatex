//! Unix snapshot coordinator managing checkpointed TeX worker processes, `hlx-vfs` I/O
//! interception, logarithmic snapshot retention, and streaming XDV + SyncTeX assembly.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::time::Instant;

use hlx_backend::{
    CancelToken, CompileMetrics, CompileOutput, Diagnostic, DiagnosticCode, Severity,
};
use hlx_scene::{DocumentScene, PageScene, ResourceRegistry};
use hlx_span::{LineIndex, SpanId, SpanTable};
use hlx_vfs::{ContentHash, EditSummary, FileId, Vfs};

use crate::backend::{TexBridgeConfig, TexCompileStats};
use crate::error::TexBridgeError;
use crate::log_parser::parse_tex_log;
use crate::protocol::{
    ClientMessage, OpenMode, ServerMessage, server_handshake, write_server_message,
};
use crate::retention::select_eviction_victim;
use crate::synctex::{SourceSpanStore, SyncTexSheet, SyncTexStream, correlate_page_with_synctex};
use crate::unix_ipc::{read_client_frame_unix, spawn_worker_with_socket, terminate_and_reap};
use crate::xdv::XdvTranslator;

/// Per-file watermark recorded inside a snapshot or active worker.
#[derive(Debug, Clone, Copy)]
struct SeenFileState {
    seen_pos: u64,
    content_hash: ContentHash,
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
    WriteBuffer {
        kind: OutputKind,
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
    stream: UnixStream,
    kind: SnapshotKind,
    pages_completed: u32,
    seen_files: BTreeMap<FileId, SeenFileState>,
    open_handles: BTreeMap<u32, OpenHandle>,
    aux_bytes: Vec<u8>,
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
}

/// State of the currently executing worker process.
struct ActiveWorker {
    pid: u32,
    is_direct_child: bool,
    stream: UnixStream,
    seen_files: BTreeMap<FileId, SeenFileState>,
    open_handles: BTreeMap<u32, OpenHandle>,
    aux_bytes: Vec<u8>,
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
}

#[derive(Debug, Clone, Copy)]
struct PendingFork {
    kind: SnapshotKind,
    pages_completed: u32,
}

/// Coordinator managing checkpointed TeX workers, snapshots, image bounds cache, and streaming
/// page assembly.
pub(crate) struct SnapshotCoordinator {
    config: TexBridgeConfig,
    root_file: Option<FileId>,
    snapshots: Vec<Snapshot>,
    active_worker: Option<ActiveWorker>,
    pic_cache: BTreeMap<(String, ContentHash, u8, u32), [f64; 4]>,
    last_served_bytes: BTreeMap<FileId, Arc<[u8]>>,
    pending_edit_offsets: BTreeMap<FileId, usize>,
    pending_changed_files: BTreeSet<FileId>,
    spans: SourceSpanStore,
    resources: ResourceRegistry,
    last_pages: Vec<Arc<PageScene>>,
    last_stats: TexCompileStats,
    needs_recompile: bool,
    root_restarts: u64,
    pic_cache_hits: u64,
    pic_cache_misses: u64,
}

impl std::fmt::Debug for SnapshotCoordinator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SnapshotCoordinator")
            .field("root_file", &self.root_file)
            .field("snapshot_count", &self.snapshots.len())
            .field("has_active_worker", &self.active_worker.is_some())
            .field("pic_cache_len", &self.pic_cache.len())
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
        Self {
            config,
            root_file: None,
            snapshots: Vec::new(),
            active_worker: None,
            pic_cache: BTreeMap::new(),
            last_served_bytes: BTreeMap::new(),
            pending_edit_offsets: BTreeMap::new(),
            pending_changed_files: BTreeSet::new(),
            spans: SourceSpanStore::new(),
            resources: ResourceRegistry::new(),
            last_pages: Vec::new(),
            last_stats: TexCompileStats::default(),
            needs_recompile: true,
            root_restarts: 0,
            pic_cache_hits: 0,
            pic_cache_misses: 0,
        }
    }

    pub(crate) fn open_root(&mut self, root_file: FileId, vfs: &Vfs) -> Result<(), TexBridgeError> {
        self.shutdown_all_processes();
        self.root_file = Some(root_file);
        self.pic_cache.clear();
        self.last_served_bytes.clear();
        self.pending_edit_offsets.clear();
        self.pending_changed_files.clear();
        self.spans.clear();
        self.resources = ResourceRegistry::new();
        self.last_pages.clear();
        self.last_stats = TexCompileStats::default();
        self.needs_recompile = true;
        self.spans.ensure_indexed(root_file, vfs)?;
        Ok(())
    }

    pub(crate) fn notify_vfs_change(&mut self, changed_files: &[FileId], vfs: &Vfs) {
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

        // Invalidate snapshots whose SEEN watermark violates any pending edit.
        let killed_pids = self.invalidate_affected_snapshots(vfs);
        let edit_offsets = std::mem::take(&mut self.pending_edit_offsets);

        // Terminate any lingering active worker before launching or resuming.
        self.terminate_active_worker();

        // Resume latest surviving snapshot or spawn a fresh root worker.
        let mut resumed_from_snapshot = None;
        if let Some(surviving_idx) = self.find_best_surviving_snapshot(stop_after_page) {
            let mut snap = self.snapshots.remove(surviving_idx);
            // Put any newer snapshots back after checking; actually any newer snapshots are kept
            // in `self.snapshots`, we only resume from the chosen snapshot.
            let _ = edit_offsets;
            // Send FLSH immediately so worker flushes read-ahead buffers, and rewind every
            // server-side ReadVfs cursor to the snapshot's exact observed `seen_pos`.
            let _ = write_server_message(&mut snap.stream, &ServerMessage::Flush);
            for handle in snap.open_handles.values_mut() {
                if let OpenHandle::ReadVfs {
                    file_id, cursor, ..
                } = handle
                    && let Some(seen) = snap.seen_files.get(file_id)
                {
                    *cursor = seen.seen_pos as usize;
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
                stream: snap.stream,
                seen_files: snap.seen_files,
                open_handles: snap.open_handles,
                aux_bytes: snap.aux_bytes,
                log_bytes: Vec::new(),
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
            };
            self.active_worker = Some(worker);
        } else {
            let worker = self.spawn_fresh_root_worker()?;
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

            let frame = read_client_frame_unix(&mut worker.stream);
            let (msg, child_stream) = match frame {
                Ok(Some(pair)) => pair,
                Ok(None) => {
                    // Clean EOF without explicit DONE.
                    let _ = self.pair_ready_pages(&mut worker, vfs, root_file);
                    Self::flush_unpaired_xdv_pages(&mut worker);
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

            match self.handle_client_message(&mut worker, msg, child_stream, vfs, root_file) {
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
                    // Flush any remaining paired XDV/SyncTeX pages, plus any unpaired XDV pages.
                    let _ = self.pair_ready_pages(&mut worker, vfs, root_file);
                    Self::flush_unpaired_xdv_pages(&mut worker);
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

        // Extract emitted pages and run stats from finished worker (if any).
        let (final_pages, pages_executed) = if let Some(worker) = self.active_worker.take() {
            (worker.pages_in_run, worker.pages_executed_this_run)
        } else if let Some(err) = run_error {
            // Keep pre-error snapshots alive and return error if we have no cached pages.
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
            (self.last_pages.clone(), Vec::new())
        } else {
            (self.last_pages.clone(), Vec::new())
        };

        // Compute changed pages against previous compile.
        let mut updated_pages = Vec::new();
        for (idx, page) in final_pages.iter().enumerate() {
            let changed = self
                .last_pages
                .get(idx)
                .is_none_or(|prev| prev.pdf_hash != page.pdf_hash);
            if changed {
                updated_pages.push(idx as u32);
            }
        }

        // Only replace last_pages if we didn't hit a hard error with zero pages.
        let has_fatal_error = diagnostics.iter().any(|d| d.severity == Severity::Error);
        let output_pages =
            if has_fatal_error && final_pages.len() < self.last_pages.len() && !stopped_early {
                let mut merged = final_pages;
                for p in self.last_pages.iter().skip(merged.len()) {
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
        let doc_pages = if stop_after_page.is_none() {
            output_pages.iter().map(|p| (**p).clone()).collect()
        } else {
            updated_pages
                .iter()
                .filter_map(|&idx| output_pages.get(idx as usize).map(|p| (**p).clone()))
                .collect()
        };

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
            passes: 1,
            pages_built,
        };

        self.last_stats = TexCompileStats {
            resumed_from_snapshot,
            pages_executed_this_run: pages_executed,
            snapshots_killed_last_invalidation: killed_pids,
            root_restarts: self.root_restarts,
            pic_cache_hits: self.pic_cache_hits,
            pic_cache_misses: self.pic_cache_misses,
        };

        Ok(CompileOutput {
            document: DocumentScene {
                resources: (*resources_arc).clone(),
                pages: doc_pages,
            },
            pages: output_pages,
            updated_pages,
            resources: resources_arc,
            diagnostics,
            converged: !stopped_early && !has_fatal_error,
            metrics,
        })
    }

    fn spawn_fresh_root_worker(&self) -> Result<ActiveWorker, TexBridgeError> {
        let (pid, mut stream) = spawn_worker_with_socket(
            &self.config.worker_binary,
            &self.config.worker_args,
            &self.config.worker_env,
            &self.config.ipc_env_var,
        )?;
        server_handshake(&mut stream, self.config.handshake_mode)?;
        Ok(ActiveWorker {
            pid,
            is_direct_child: true,
            stream,
            seen_files: BTreeMap::new(),
            open_handles: BTreeMap::new(),
            aux_bytes: Vec::new(),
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

    fn invalidate_affected_snapshots(&mut self, vfs: &Vfs) -> Vec<u32> {
        if self.pending_edit_offsets.is_empty() {
            return Vec::new();
        }

        let mut current_hashes = BTreeMap::new();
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

        let mut survivors = Vec::with_capacity(self.snapshots.len());
        let mut doomed = Vec::new();
        for mut snap in self.snapshots.drain(..) {
            if snap.is_valid_for_edits(&self.pending_edit_offsets, &current_hashes) {
                for (&fid, seen) in &mut snap.seen_files {
                    if self.pending_edit_offsets.contains_key(&fid)
                        && let Some(&new_hash) = current_hashes.get(&fid)
                    {
                        seen.content_hash = new_hash;
                    }
                }
                survivors.push(snap);
            } else {
                doomed.push(snap);
            }
        }
        self.snapshots = survivors;

        // Terminate newest-first and reap every invalidated snapshot process (zero zombies).
        let mut killed = Vec::with_capacity(doomed.len());
        for snap in doomed.into_iter().rev() {
            let pid = snap.pid;
            let is_direct = snap.is_direct_child;
            drop(snap.stream);
            let _ = terminate_and_reap(pid, is_direct, self.config.termination_grace_period);
            killed.push(pid);
        }
        killed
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
                        if let Some(vfs_fid) = resolve_open_path(&path, root_file, vfs)
                            && let Ok(resolved) = vfs.read(vfs_fid)
                        {
                            self.last_served_bytes
                                .insert(vfs_fid, Arc::clone(&resolved.bytes));
                            worker.seen_files.entry(vfs_fid).or_insert(SeenFileState {
                                seen_pos: 0,
                                content_hash: resolved.hash,
                            });
                            let is_tex = path.ends_with(".tex") || path.ends_with(".ltx");
                            worker.open_handles.insert(
                                worker_fd,
                                OpenHandle::ReadVfs {
                                    file_id: vfs_fid,
                                    bytes: resolved.bytes,
                                    content_hash: resolved.hash,
                                    cursor: 0,
                                    is_tex,
                                },
                            );
                            write_server_message(&mut worker.stream, &ServerMessage::Done)?;
                        } else {
                            write_server_message(&mut worker.stream, &ServerMessage::Pass)?;
                        }
                    }
                    OpenMode::Write => {
                        let kind = classify_output_path(&path);
                        worker.open_handles.insert(
                            worker_fd,
                            OpenHandle::WriteBuffer {
                                kind,
                                buffer: Vec::new(),
                                cursor: 0,
                            },
                        );
                        write_server_message(&mut worker.stream, &ServerMessage::Done)?;
                    }
                }
                Ok(LoopControl::Continue)
            }
            ClientMessage::Read {
                file_id: worker_fd,
                max_len,
            } => {
                // If we just resumed a surviving snapshot, fork immediately so the snapshot itself
                // stays clean and preserved in `self.snapshots` while the child continues execution.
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
                    write_server_message(&mut worker.stream, &ServerMessage::Fork)?;
                    return Ok(LoopControl::Continue);
                }

                // Refresh handle buffer from VFS if this file changed since the snapshot was taken.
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
                    write_server_message(&mut worker.stream, &ServerMessage::Fork)?;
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
                    write_server_message(&mut worker.stream, &ServerMessage::Fork)?;
                    return Ok(LoopControl::Continue);
                }

                let data = match worker.open_handles.get_mut(&worker_fd) {
                    Some(OpenHandle::ReadVfs {
                        bytes,
                        cursor,
                        is_tex,
                        ..
                    }) => {
                        let start = (*cursor).min(bytes.len());
                        let mut end = start.saturating_add(max_len as usize).min(bytes.len());
                        // For `.tex` files, stop right after `\begin{document}\n` so the Preamble
                        // Snapshot captures the exact boundary before body execution.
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
                write_server_message(&mut worker.stream, &ServerMessage::Read { data })?;
                Ok(LoopControl::Continue)
            }
            ClientMessage::Seen {
                file_id: worker_fd,
                byte_pos,
            } => {
                if let Some(OpenHandle::ReadVfs { file_id, .. }) =
                    worker.open_handles.get(&worker_fd)
                {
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

                // Save the *parent* worker (frozen at the exact pre-edit/page boundary) into
                // `self.snapshots`, and continue active compilation on the newly forked *child*
                // process!
                let parent_pid = worker.pid;
                let parent_direct = worker.is_direct_child;
                let parent_stream = std::mem::replace(&mut worker.stream, child_stream);
                let snapshot = Snapshot {
                    pid: parent_pid,
                    is_direct_child: parent_direct,
                    stream: parent_stream,
                    kind: pending.kind,
                    pages_completed: pending.pages_completed,
                    seen_files: worker.seen_files.clone(),
                    open_handles: worker.open_handles.clone(),
                    aux_bytes: worker.aux_bytes.clone(),
                    xdv_translator: worker.xdv_translator.clone(),
                    synctex_stream: worker.synctex_stream.clone(),
                    cached_pages: worker.pages_in_run.clone(),
                };
                self.insert_snapshot_with_retention(snapshot);

                worker.pid = pid;
                worker.is_direct_child = false;
                write_server_message(&mut worker.stream, &ServerMessage::Done)?;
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
                        let pages = worker.xdv_translator.push_bytes(
                            &data,
                            &mut self.resources,
                            Some(vfs),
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
                    OutputKind::Aux => {
                        worker.aux_bytes.extend_from_slice(&data);
                    }
                    OutputKind::Other => {}
                }
                write_server_message(&mut worker.stream, &ServerMessage::Done)?;
                Ok(LoopControl::Continue)
            }
            ClientMessage::Seek {
                file_id: worker_fd,
                pos,
            } => {
                if let Some(handle) = worker.open_handles.get_mut(&worker_fd) {
                    match handle {
                        OpenHandle::ReadVfs { bytes, cursor, .. } => {
                            *cursor = (pos as usize).min(bytes.len());
                        }
                        OpenHandle::WriteBuffer { buffer, cursor, .. } => {
                            *cursor = (pos as usize).min(buffer.len());
                        }
                    }
                }
                write_server_message(&mut worker.stream, &ServerMessage::Done)?;
                Ok(LoopControl::Continue)
            }
            ClientMessage::Close { file_id: worker_fd } => {
                worker.open_handles.remove(&worker_fd);
                write_server_message(&mut worker.stream, &ServerMessage::Done)?;
                Ok(LoopControl::Continue)
            }
            ClientMessage::StorePic {
                path,
                kind,
                page,
                bounds,
            } => {
                let hash = pic_content_hash(&path, root_file, vfs);
                self.pic_cache.insert((path, hash, kind, page), bounds);
                write_server_message(&mut worker.stream, &ServerMessage::Done)?;
                Ok(LoopControl::Continue)
            }
            ClientMessage::GetPic { path, kind, page } => {
                let hash = pic_content_hash(&path, root_file, vfs);
                if let Some(&bounds) = self.pic_cache.get(&(path, hash, kind, page)) {
                    self.pic_cache_hits = self.pic_cache_hits.saturating_add(1);
                    write_server_message(&mut worker.stream, &ServerMessage::PicBounds(bounds))?;
                } else {
                    self.pic_cache_misses = self.pic_cache_misses.saturating_add(1);
                    write_server_message(&mut worker.stream, &ServerMessage::Pass)?;
                }
                Ok(LoopControl::Continue)
            }
            ClientMessage::Done { exit_code } => Ok(LoopControl::Done(exit_code)),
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
                &self.resources,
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
        // Avoid duplicate snapshot entries for the same `(kind, pages_completed)`.
        if let Some(pos) = self
            .snapshots
            .iter()
            .position(|s| s.kind == snapshot.kind && s.pages_completed == snapshot.pages_completed)
        {
            let old = self.snapshots.remove(pos);
            drop(old.stream);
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

        // Apply logarithmic eviction strictly to Body snapshots; Preamble is preserved.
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
            drop(victim.stream);
            let _ = terminate_and_reap(
                victim.pid,
                victim.is_direct_child,
                self.config.termination_grace_period,
            );
        }
    }

    fn terminate_active_worker(&mut self) {
        if let Some(worker) = self.active_worker.take() {
            drop(worker.stream);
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
            drop(snap.stream);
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

fn classify_output_path(path: &str) -> OutputKind {
    let lower = path.to_ascii_lowercase();
    if lower.ends_with(".xdv") || lower.ends_with(".dvi") {
        OutputKind::Xdv
    } else if lower.ends_with(".synctex") {
        OutputKind::SyncTex
    } else if lower.ends_with(".log") {
        OutputKind::Log
    } else if lower.ends_with(".aux") {
        OutputKind::Aux
    } else {
        OutputKind::Other
    }
}

fn resolve_open_path(path: &str, root_file: FileId, vfs: &Vfs) -> Option<FileId> {
    if let Ok(Some(fid)) = vfs.file_id(path)
        && vfs.read(fid).is_ok()
    {
        return Some(fid);
    }
    let trimmed = path.strip_prefix("./").unwrap_or(path);
    if let Ok(Some(fid)) = vfs.file_id(trimmed)
        && vfs.read(fid).is_ok()
    {
        return Some(fid);
    }
    if let Ok(root_path) = vfs.path(root_file)
        && (root_path == trimmed || root_path.ends_with(&format!("/{trimmed}")))
    {
        return Some(root_file);
    }
    None
}

fn pic_content_hash(path: &str, root_file: FileId, vfs: &Vfs) -> ContentHash {
    if let Some(fid) = resolve_open_path(path, root_file, vfs)
        && let Ok(resolved) = vfs.read(fid)
    {
        return resolved.hash;
    }
    ContentHash::hash_bytes(path.as_bytes())
}
