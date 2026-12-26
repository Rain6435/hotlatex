use std::collections::{BTreeMap, BTreeSet};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use hlx_backend::{BackendError, CancelToken, CompileOutput, CompilerBackend};
use hlx_span::{LineIndex, SpanTable};
use hlx_vfs::{EditSummary, FileId, Vfs};

/// Result envelope sent from the background compiler worker thread back to [`crate::HotLatexEngine`].
#[derive(Debug)]
pub(crate) enum WorkerMessage {
    ViewportFinished {
        edit_revision: u64,
        viewport_end: u32,
        coalesced_count: u64,
        latency_ms: f32,
        sources: BTreeMap<FileId, (SpanTable, LineIndex)>,
        result: Result<CompileOutput, BackendError>,
    },
    BackgroundFinished {
        edit_revision: u64,
        coalesced_count: u64,
        sources: BTreeMap<FileId, (SpanTable, LineIndex)>,
        result: Result<CompileOutput, BackendError>,
    },
}

#[derive(Debug)]
struct WorkerShared {
    vfs: Vfs,
    tracked_files: BTreeSet<FileId>,
    pending_edits: Vec<EditSummary>,
    pending_vfs_changes: Vec<FileId>,
    pending_edit_rev: u64,
    compiled_viewport_rev: u64,
    converged_rev: u64,
    viewport_end: u32,
    last_edit_at: Option<Instant>,
    active_cancel: CancelToken,
    shutdown: bool,
}

/// Handle owning the native background compilation thread.
pub(crate) struct WorkerHandle {
    shared: Arc<(Mutex<WorkerShared>, Condvar)>,
    rx: Receiver<WorkerMessage>,
    join_handle: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for WorkerHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let state = lock_unpoison(&self.shared.0);
        f.debug_struct("WorkerHandle")
            .field("pending_edit_rev", &state.pending_edit_rev)
            .field("compiled_viewport_rev", &state.compiled_viewport_rev)
            .field("converged_rev", &state.converged_rev)
            .field("viewport_end", &state.viewport_end)
            .field("shutdown", &state.shutdown)
            .finish()
    }
}

/// Parameters required to initialize a [`WorkerHandle`].
pub(crate) struct WorkerSpawnParams {
    pub(crate) vfs: Vfs,
    pub(crate) tracked_files: BTreeSet<FileId>,
    pub(crate) viewport_end: u32,
    pub(crate) debounce_ms: u64,
    pub(crate) active_cancel: CancelToken,
    pub(crate) pending_edit_rev: u64,
    pub(crate) initial_converged: bool,
}

impl WorkerHandle {
    /// Spawns the background worker thread taking ownership of `backend`.
    pub(crate) fn spawn(
        backend: Box<dyn CompilerBackend>,
        params: WorkerSpawnParams,
    ) -> Result<Self, std::io::Error> {
        let (tx, rx) = mpsc::channel();
        let converged_rev = if params.initial_converged {
            params.pending_edit_rev
        } else {
            params.pending_edit_rev.saturating_sub(1)
        };
        let shared = Arc::new((
            Mutex::new(WorkerShared {
                vfs: params.vfs,
                tracked_files: params.tracked_files,
                pending_edits: Vec::new(),
                pending_vfs_changes: Vec::new(),
                pending_edit_rev: params.pending_edit_rev,
                compiled_viewport_rev: params.pending_edit_rev,
                converged_rev,
                viewport_end: params.viewport_end,
                last_edit_at: if params.initial_converged {
                    None
                } else {
                    Some(Instant::now())
                },
                active_cancel: params.active_cancel,
                shutdown: false,
            }),
            Condvar::new(),
        ));
        let worker_shared = Arc::clone(&shared);
        let debounce = Duration::from_millis(params.debounce_ms);

        let join_handle = thread::Builder::new()
            .name("hlx-engine-worker".to_owned())
            .spawn(move || {
                worker_loop(backend, worker_shared, tx, debounce);
            })?;

        Ok(Self {
            shared,
            rx,
            join_handle: Some(join_handle),
        })
    }

    /// Updates the highest-priority viewport end page and wakes the worker if needed.
    pub(crate) fn set_viewport_end(&self, viewport_end: u32) {
        let (lock, cvar) = &*self.shared;
        let mut state = lock_unpoison(lock);
        if state.viewport_end != viewport_end {
            state.viewport_end = viewport_end;
            cvar.notify_one();
        }
    }

    /// Registers a newly mounted or updated file with the worker.
    pub(crate) fn notify_vfs_change(&self, vfs: Vfs, file_id: FileId, cancel: CancelToken) {
        let (lock, cvar) = &*self.shared;
        let mut state = lock_unpoison(lock);
        state.active_cancel.cancel();
        state.active_cancel = cancel;
        state.vfs = vfs;
        state.tracked_files.insert(file_id);
        state.pending_vfs_changes.push(file_id);
        state.pending_edit_rev = state.pending_edit_rev.saturating_add(1);
        state.last_edit_at = Some(Instant::now());
        cvar.notify_one();
    }

    /// Enqueues a coalesced edit burst update, cancelling any in-flight compile immediately.
    pub(crate) fn push_edit(
        &self,
        vfs: Vfs,
        summary: EditSummary,
        edit_rev: u64,
        cancel: CancelToken,
    ) {
        let (lock, cvar) = &*self.shared;
        let mut state = lock_unpoison(lock);
        state.active_cancel.cancel();
        state.active_cancel = cancel;
        state.vfs = vfs;
        state.tracked_files.insert(summary.file_id);
        state.pending_edits.push(summary);
        state.pending_edit_rev = edit_rev;
        state.last_edit_at = Some(Instant::now());
        cvar.notify_one();
    }

    /// Non-blockingly drains all completed messages currently queued from the worker.
    pub(crate) fn drain_messages(&self) -> Vec<WorkerMessage> {
        let mut out = Vec::new();
        while let Ok(msg) = self.rx.try_recv() {
            out.push(msg);
        }
        out
    }

    /// Waits up to `timeout` for at least one message from the worker, then drains remaining ones.
    pub(crate) fn wait_messages(&self, timeout: Duration) -> Vec<WorkerMessage> {
        let mut out = Vec::new();
        match self.rx.recv_timeout(timeout) {
            Ok(msg) => {
                out.push(msg);
                while let Ok(more) = self.rx.try_recv() {
                    out.push(more);
                }
            }
            Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => {}
        }
        out
    }
}

impl Drop for WorkerHandle {
    fn drop(&mut self) {
        {
            let (lock, cvar) = &*self.shared;
            let mut state = lock_unpoison(lock);
            state.shutdown = true;
            state.active_cancel.cancel();
            cvar.notify_all();
        }
        if let Some(handle) = self.join_handle.take() {
            let _ = handle.join();
        }
    }
}

enum WorkerJob {
    Viewport {
        edit_rev: u64,
        viewport_end: u32,
        vfs: Vfs,
        tracked_files: BTreeSet<FileId>,
        edits: Vec<EditSummary>,
        vfs_changes: Vec<FileId>,
        cancel: CancelToken,
    },
    Background {
        edit_rev: u64,
        vfs: Vfs,
        tracked_files: BTreeSet<FileId>,
        edits: Vec<EditSummary>,
        vfs_changes: Vec<FileId>,
        cancel: CancelToken,
    },
}

fn worker_loop(
    mut backend: Box<dyn CompilerBackend>,
    shared: Arc<(Mutex<WorkerShared>, Condvar)>,
    tx: Sender<WorkerMessage>,
    debounce: Duration,
) {
    loop {
        let job = {
            let (lock, cvar) = &*shared;
            let mut state = lock_unpoison(lock);
            loop {
                if state.shutdown {
                    return;
                }

                // Fast path always takes priority over background convergence.
                if state.pending_edit_rev > state.compiled_viewport_rev {
                    let edit_rev = state.pending_edit_rev;
                    let viewport_end = state.viewport_end;
                    let vfs = state.vfs.clone();
                    let tracked_files = state.tracked_files.clone();
                    let edits = std::mem::take(&mut state.pending_edits);
                    let vfs_changes = std::mem::take(&mut state.pending_vfs_changes);
                    let cancel = state.active_cancel.clone();
                    break WorkerJob::Viewport {
                        edit_rev,
                        viewport_end,
                        vfs,
                        tracked_files,
                        edits,
                        vfs_changes,
                        cancel,
                    };
                }

                // Debounced background convergence path.
                if state.converged_rev < state.pending_edit_rev {
                    let wait_dur = state.last_edit_at.and_then(|last| {
                        let elapsed = last.elapsed();
                        debounce.checked_sub(elapsed)
                    });
                    if let Some(remaining) = wait_dur
                        && !remaining.is_zero()
                    {
                        let (next_state, _) = match cvar.wait_timeout(state, remaining) {
                            Ok(pair) => pair,
                            Err(poisoned) => poisoned.into_inner(),
                        };
                        state = next_state;
                        continue;
                    }

                    let edit_rev = state.pending_edit_rev;
                    let vfs = state.vfs.clone();
                    let tracked_files = state.tracked_files.clone();
                    let edits = std::mem::take(&mut state.pending_edits);
                    let vfs_changes = std::mem::take(&mut state.pending_vfs_changes);
                    let cancel = state.active_cancel.clone();
                    break WorkerJob::Background {
                        edit_rev,
                        vfs,
                        tracked_files,
                        edits,
                        vfs_changes,
                        cancel,
                    };
                }

                state = match cvar.wait(state) {
                    Ok(s) => s,
                    Err(poisoned) => poisoned.into_inner(),
                };
            }
        };

        match job {
            WorkerJob::Viewport {
                edit_rev,
                viewport_end,
                vfs,
                tracked_files,
                edits,
                vfs_changes,
                cancel,
            } => {
                let coalesced_count = edits.len().saturating_sub(1) as u64;
                for summary in &edits {
                    backend.notify_edit(summary, &vfs);
                }
                if !vfs_changes.is_empty() {
                    backend.notify_vfs_change(&vfs_changes, &vfs);
                }

                let t0 = Instant::now();
                let result = backend.compile_viewport(&vfs, viewport_end, &cancel);
                let latency_ms = t0.elapsed().as_secs_f32() * 1000.0;
                let sources = if result.is_ok() {
                    snapshot_sources(backend.as_ref(), &tracked_files)
                } else {
                    BTreeMap::new()
                };

                let was_cancelled = matches!(result, Err(BackendError::Cancelled));
                {
                    let (lock, _) = &*shared;
                    let mut state = lock_unpoison(lock);
                    if !was_cancelled && state.compiled_viewport_rev < edit_rev {
                        state.compiled_viewport_rev = edit_rev;
                    }
                }

                if tx
                    .send(WorkerMessage::ViewportFinished {
                        edit_revision: edit_rev,
                        viewport_end,
                        coalesced_count,
                        latency_ms,
                        sources,
                        result,
                    })
                    .is_err()
                {
                    return;
                }
            }
            WorkerJob::Background {
                edit_rev,
                vfs,
                tracked_files,
                edits,
                vfs_changes,
                cancel,
            } => {
                let coalesced_count = edits.len().saturating_sub(1) as u64;
                for summary in &edits {
                    backend.notify_edit(summary, &vfs);
                }
                if !vfs_changes.is_empty() {
                    backend.notify_vfs_change(&vfs_changes, &vfs);
                }

                let result = backend.converge_background(&vfs, &cancel);
                let sources = if result.is_ok() {
                    snapshot_sources(backend.as_ref(), &tracked_files)
                } else {
                    BTreeMap::new()
                };

                let was_cancelled = matches!(result, Err(BackendError::Cancelled));
                {
                    let (lock, _) = &*shared;
                    let mut state = lock_unpoison(lock);
                    if !was_cancelled && state.converged_rev < edit_rev {
                        state.converged_rev = edit_rev;
                    }
                }

                if tx
                    .send(WorkerMessage::BackgroundFinished {
                        edit_revision: edit_rev,
                        coalesced_count,
                        sources,
                        result,
                    })
                    .is_err()
                {
                    return;
                }
            }
        }
    }
}

fn snapshot_sources(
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

fn lock_unpoison<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}
