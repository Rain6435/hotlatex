use hlx_backend::Diagnostic;
use hlx_pdf_inc::RevisionPatch;
use hlx_scene::Rect;
use hlx_vfs::{EditSummary, FileId, FileRevision};

/// Output returned by [`crate::HotLatexEngine::open_root`] for Revision 0.
#[derive(Debug, Clone)]
pub struct InitialBuild {
    /// Canonical [`FileId`] of the opened root document.
    pub root_file: FileId,
    /// Complete Revision 0 PDF byte buffer.
    pub pdf_bytes: Vec<u8>,
    /// Total number of pages in Revision 0.
    pub page_count: u32,
    /// Diagnostics emitted during initial compilation.
    pub diagnostics: Vec<Diagnostic>,
    /// `true` if cross-references and pagination reached a fixed point.
    pub converged: bool,
}

/// Receipt returned by [`crate::HotLatexEngine::apply_edit`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditTicket {
    /// Monotonic engine-wide edit sequence number.
    pub edit_revision: u64,
    /// Edited file identifier.
    pub file_id: FileId,
    /// Resulting per-file revision after applying the edit.
    pub file_revision: FileRevision,
    /// Precise VFS edit summary for incremental parser syncing.
    pub summary: EditSummary,
    /// `true` when the edit left file contents byte-identical.
    pub was_noop: bool,
}

/// Aggregate operational counters exposed via [`crate::HotLatexEngine::metrics`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct EngineMetrics {
    /// Total non-noop edits accepted via `apply_edit`.
    pub total_edits_applied: u64,
    /// Number of edits coalesced into a single backend compile batch.
    pub coalesced_edits: u64,
    /// Number of completed fast-path viewport compiles.
    pub viewport_compiles: u64,
    /// Number of completed background convergence compiles.
    pub background_compiles: u64,
    /// Number of compiles aborted early via [`hlx_backend::CancelToken`].
    pub cancelled_compiles: u64,
    /// Number of automatic idle-time PDF compactions executed.
    pub compactions: u64,
}

/// Structured event emitted by [`crate::HotLatexEngine::poll_events`] or subscribed callbacks.
#[derive(Debug, Clone)]
pub enum EngineEvent {
    /// Fast-path compile updated the visible viewport page(s).
    ViewportUpdated {
        /// Incremental PDF revision number produced by this update.
        revision: u64,
        /// Exact append-only ISO 32000-2 §7.5.6 byte patch.
        patch: RevisionPatch,
        /// Sub-page dirty rectangles per 0-based page index.
        dirty_rects: Vec<(u32, Vec<Rect>)>,
        /// Diagnostics produced by this fast-path compile.
        diagnostics: Vec<Diagnostic>,
        /// Measured end-to-end fast-path latency in milliseconds.
        latency_ms: f32,
    },
    /// Background convergence pass finished remaining pages and cross-references.
    BackgroundConverged {
        /// Current PDF revision number after convergence.
        revision: u64,
        /// Incremental byte patch if any PDF-visible page changed during convergence.
        patch: Option<RevisionPatch>,
        /// Sub-page dirty rectangles per 0-based page index.
        dirty_rects: Vec<(u32, Vec<Rect>)>,
        /// Total page count of the converged document.
        page_count: u32,
        /// `true` if cross-references, TOC, and pagination reached a fixed point.
        converged: bool,
    },
    /// Live incremental PDF session was compacted in place during idle time.
    SessionCompacted {
        /// Byte length of the freshly compacted live PDF buffer.
        new_full_pdf_len: usize,
        /// Estimated bytes reclaimed from superseded revisions.
        reclaimed_bytes: usize,
    },
    /// Compiler diagnostics changed or a fatal compile error preserved the prior revision.
    DiagnosticsUpdated {
        /// Current list of compiler diagnostics.
        diagnostics: Vec<Diagnostic>,
    },
}
