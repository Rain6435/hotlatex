use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use hlx_scene::{ContentHash, DocumentProperties, DocumentScene, PageScene, ResourceRegistry};
use hlx_span::{LineIndex, SpanTable};
use hlx_vfs::{EditSummary, FileId, Vfs};
use serde::{Deserialize, Serialize};

use crate::diagnostics::Diagnostic;
use crate::error::BackendError;

/// Cooperative cancellation flag checked at paragraph and page boundaries during compilation.
#[derive(Debug, Clone, Default)]
pub struct CancelToken {
    flag: Arc<AtomicBool>,
}

impl CancelToken {
    /// Creates an uncancelled [`CancelToken`].
    #[must_use]
    pub fn new() -> Self {
        Self {
            flag: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Signals cancellation to any in-flight compilation observing this token.
    pub fn cancel(&self) {
        self.flag.store(true, Ordering::Relaxed);
    }

    /// Clears the cancellation flag so the token may be reused.
    pub fn reset(&self) {
        self.flag.store(false, Ordering::Relaxed);
    }

    /// Returns `true` if cancellation has been requested.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.flag.load(Ordering::Relaxed)
    }

    /// Returns `Err(BackendError::Cancelled)` if cancellation has been requested.
    pub fn check(&self) -> Result<(), BackendError> {
        if self.is_cancelled() {
            Err(BackendError::Cancelled)
        } else {
            Ok(())
        }
    }
}

/// Timing and incremental memoization telemetry reported for each compilation call.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct CompileMetrics {
    /// Time spent incrementally parsing and syncing spans, in microseconds.
    pub parse_us: u64,
    /// Time spent evaluating, laying out, and paginating, in microseconds.
    pub layout_us: u64,
    /// Number of memoized block layout calls served from cache.
    pub cache_hits: u64,
    /// Number of memoized block layout calls freshly computed.
    pub cache_misses: u64,
    /// Fraction of layout calls satisfied from cache in `[0.0, 1.0]`.
    pub cache_hit_rate: f64,
    /// Number of layout/pagination passes executed during this call.
    pub passes: u32,
    /// Number of pages emitted in the output document scene.
    pub pages_built: u32,
}

impl CompileMetrics {
    /// Recomputes `cache_hit_rate` from `cache_hits` and `cache_misses`.
    pub fn finalize_hit_rate(&mut self) {
        let total = self.cache_hits.saturating_add(self.cache_misses);
        self.cache_hit_rate = if total == 0 {
            1.0
        } else {
            (self.cache_hits as f64) / (total as f64)
        };
    }
}

/// Result produced by [`CompilerBackend::compile_viewport`] or
/// [`CompilerBackend::converge_background`].
#[derive(Debug, Clone)]
pub struct CompileOutput {
    /// Zero-copy shared handles to every page built (`0..pages_built`).
    pub pages: Vec<Arc<PageScene>>,
    /// Sorted 0-based indices of pages whose content changed since the previous compile.
    pub updated_pages: Vec<u32>,
    /// Shared resource registry referenced by items inside `pages`.
    pub resources: Arc<ResourceRegistry>,
    /// OpenType bytes to embed for fonts in `resources`, keyed by content hash. Fonts that are
    /// built in or mounted in the project may be missing here.
    pub font_data: BTreeMap<ContentHash, Arc<[u8]>>,
    /// Files of images in `resources`, keyed by content hash. Images that are mounted in the
    /// project may be missing here.
    pub image_data: BTreeMap<ContentHash, Arc<[u8]>>,
    /// Bookmarks, title, page labels and named destinations of the whole document, as far as they
    /// are known.
    pub properties: Arc<DocumentProperties>,
    /// Diagnostics collected across parsing, macro expansion, and layout.
    pub diagnostics: Vec<Diagnostic>,
    /// `true` when cross-references, TOC entries, and pagination reached a fixed point.
    pub converged: bool,
    /// Compilation latency and memoization cache metrics.
    pub metrics: CompileMetrics,
}

impl CompileOutput {
    /// Materializes an owned [`DocumentScene`] across all [`Self::pages`].
    #[must_use]
    pub fn to_document_scene(&self) -> DocumentScene {
        DocumentScene {
            resources: (*self.resources).clone(),
            pages: self.pages.iter().map(|p| (**p).clone()).collect(),
            properties: (*self.properties).clone(),
        }
    }
}

/// Pluggable compiler backend trait isolating LaTeX frontends from `hlx-engine`.
///
/// Track 1 ([`crate::RustIncrementalBackend`]) executes a pure-Rust `tree-sitter-latex` +
/// `comemo` frontend everywhere (including WASM). Track 2 (`hlx-backend-tex`) implements this
/// same contract on top of a checkpointed XeTeX worker process on Unix.
pub trait CompilerBackend: Send {
    /// Configures the root source file and parses initial state from `vfs`.
    fn open_root(&mut self, root_file: FileId, vfs: &Vfs) -> Result<(), BackendError>;

    /// Notifies the backend that the given files have changed in `vfs`.
    fn notify_vfs_change(&mut self, changed_files: &[FileId], vfs: &Vfs);

    /// Notifies the backend of a precise incremental edit summary.
    ///
    /// Backends that do not track byte-level edit deltas default to
    /// [`Self::notify_vfs_change`].
    fn notify_edit(&mut self, summary: &EditSummary, vfs: &Vfs) {
        self.notify_vfs_change(&[summary.file_id], vfs);
    }

    /// Fast-path compile prioritizing pages up through 0-based `viewport_page`.
    ///
    /// Backends should reuse memoized layout state, stop early once `viewport_page` is ready,
    /// and check `cancel` at paragraph/page boundaries.
    fn compile_viewport(
        &mut self,
        vfs: &Vfs,
        viewport_page: u32,
        cancel: &CancelToken,
    ) -> Result<CompileOutput, BackendError>;

    /// Full document compilation with fixed-point convergence for cross-references, page
    /// numbers, and tables of contents (capped at the backend's max pass count).
    fn converge_background(
        &mut self,
        vfs: &Vfs,
        cancel: &CancelToken,
    ) -> Result<CompileOutput, BackendError>;

    /// Whether [`Self::converge_background`] has something to do although no file has changed.
    fn has_pending_work(&self) -> bool {
        false
    }

    /// Returns the backend's current [`SpanTable`] for `file_id`, if tracked.
    fn span_table(&self, _file_id: FileId) -> Option<SpanTable> {
        None
    }

    /// Returns the backend's current [`LineIndex`] for `file_id`, if tracked.
    fn line_index(&self, _file_id: FileId) -> Option<LineIndex> {
        None
    }
}
