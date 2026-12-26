use std::cell::Cell;
use std::collections::BTreeMap;
use std::sync::Arc;

use hlx_scene::{ContentHash, FontId};
use hlx_span::SpanId;
use hlx_vfs::{FileId, VfsSnapshot};

use crate::font::{FontBytes, FontMetricsInfo, FontStore};

/// Shared file byte buffer keyed by `blake3` [`ContentHash`] for `O(1)` `comemo` validation.
#[derive(Debug, Clone)]
pub struct HashedBytes {
    /// Deterministic `blake3` digest of `bytes`.
    pub hash: ContentHash,
    /// Shared immutable bytes.
    pub bytes: Arc<[u8]>,
}

impl PartialEq for HashedBytes {
    fn eq(&self, other: &Self) -> bool {
        self.hash == other.hash
    }
}

impl Eq for HashedBytes {}

impl std::hash::Hash for HashedBytes {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.hash.hash(state);
    }
}

thread_local! {
    static MEMO_MISS_COUNT: Cell<u64> = const { Cell::new(0) };
}

/// Increments the thread-local memoization miss counter when a `#[comemo::memoize]` body runs.
pub(crate) fn record_memo_miss() {
    MEMO_MISS_COUNT.with(|c| c.set(c.get().saturating_add(1)));
}

/// Executes `f` and returns `(result, did_miss)` so callers can track exact cache hits/misses.
pub(crate) fn measure_memo_call<R>(f: impl FnOnce() -> R) -> (R, bool) {
    let before = MEMO_MISS_COUNT.with(Cell::get);
    let result = f();
    let after = MEMO_MISS_COUNT.with(Cell::get);
    (result, after > before)
}

/// Resolved destination of a `\label{...}` command used by `\ref`, `\eqref`, and `\pageref`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct LabelTarget {
    /// Formatted section, equation, or figure number (e.g., `"2.1"`, `"1"`).
    pub section_num: String,
    /// 1-based page number where the label landed.
    pub page_num: u32,
}

/// Entry captured for `\tableofcontents` rendering during pagination.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TocEntry {
    /// Heading depth (`1` for section, `2` for subsection, `3` for subsubsection).
    pub level: u8,
    /// Formatted section number (empty for starred sections).
    pub number: String,
    /// Plain heading title text.
    pub title: String,
    /// 1-based page number where the heading landed.
    pub page_num: u32,
    /// Stable source span of the heading.
    pub span_id: SpanId,
}

/// Auxiliary cross-reference and TOC state iterated to fixed-point convergence.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct AuxState {
    /// Map from `\label` key to resolved `(section_num, page_num)`.
    pub labels: BTreeMap<String, LabelTarget>,
    /// Ordered table-of-contents entries.
    pub toc_entries: Vec<TocEntry>,
}

/// Constrained-memoization world trait tracked by `comemo`.
///
/// Every read performed through `Tracked<dyn EvalWorld + '_>` inside a `#[comemo::memoize]`
/// function records an exact fine-grained dependency constraint.
#[comemo::track]
pub trait EvalWorld: Send + Sync {
    /// Reads the content-hashed file bytes for `file_id` from the VFS snapshot.
    fn file_content(&self, file_id: FileId) -> Option<HashedBytes>;

    /// Returns normalized OpenType font metrics for `font_id`.
    fn font_metrics(&self, font_id: FontId) -> Option<FontMetricsInfo>;

    /// Returns the content-hashed OpenType font bytes for `font_id`.
    fn font_bytes(&self, font_id: FontId) -> Option<FontBytes>;

    /// Returns the full auxiliary state (labels + TOC).
    fn aux_state(&self) -> Arc<AuxState>;

    /// Looks up a single `\label` target so `comemo` invalidates only paragraphs referencing
    /// a label whose resolved value actually changed.
    fn resolve_label(&self, name: &str) -> Option<LabelTarget>;
}

/// Concrete [`EvalWorld`] backed by an immutable [`VfsSnapshot`], [`FontStore`], and [`AuxState`].
#[derive(Debug, Clone)]
pub struct BackendWorld {
    vfs: VfsSnapshot,
    fonts: Arc<FontStore>,
    aux: Arc<AuxState>,
}

impl BackendWorld {
    /// Creates a new [`BackendWorld`].
    #[must_use]
    pub fn new(vfs: VfsSnapshot, fonts: Arc<FontStore>, aux: Arc<AuxState>) -> Self {
        Self { vfs, fonts, aux }
    }
}

impl EvalWorld for BackendWorld {
    fn file_content(&self, file_id: FileId) -> Option<HashedBytes> {
        let resolved = self.vfs.read(file_id).ok()?;
        Some(HashedBytes {
            hash: resolved.hash,
            bytes: resolved.bytes,
        })
    }

    fn font_metrics(&self, font_id: FontId) -> Option<FontMetricsInfo> {
        self.fonts.metrics(font_id)
    }

    fn font_bytes(&self, font_id: FontId) -> Option<FontBytes> {
        self.fonts.bytes(font_id)
    }

    fn aux_state(&self) -> Arc<AuxState> {
        Arc::clone(&self.aux)
    }

    fn resolve_label(&self, name: &str) -> Option<LabelTarget> {
        self.aux.labels.get(name).cloned()
    }
}
