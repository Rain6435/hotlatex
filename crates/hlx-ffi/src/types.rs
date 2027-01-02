use std::ffi::{CString, c_char};
use std::fmt;
use std::ptr;

use hlx_backend_wasmtex::ENGINE_DATE;
use hlx_engine::{
    DEFAULT_DIRTY_RECT_PADDING_PT, DEFAULT_MAX_DEAD_BYTE_RATIO, DEFAULT_MAX_REVISIONS, Diagnostic,
    HotLatexEngine, PdfVersion, Rect, RevisionPatch, Severity,
};
use hlx_pdf_inc::ExportProfile;
use hlx_render::{
    DEFAULT_CACHE_BUDGET_BYTES, DEFAULT_TILE_SIZE_PX, IncrementalPdfRenderer, RgbaPixmap,
};
use hlx_spatial::MatchConfidence;

/// PDF header version emitted for Revision 0 and compacted sessions.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(non_camel_case_types)]
pub enum HlxPdfVersion {
    /// ISO 32000-1 (`%PDF-1.7`).
    HLX_PDF_VERSION_1_7 = 0,
    /// ISO 32000-2 (`%PDF-2.0`).
    HLX_PDF_VERSION_2_0 = 1,
}

impl From<HlxPdfVersion> for PdfVersion {
    fn from(value: HlxPdfVersion) -> Self {
        match value {
            HlxPdfVersion::HLX_PDF_VERSION_1_7 => Self::Pdf17,
            HlxPdfVersion::HLX_PDF_VERSION_2_0 => Self::Pdf20,
        }
    }
}

/// Compiler backend implementation selector.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(non_camel_case_types)]
pub enum HlxBackendKind {
    /// Pure-Rust incremental LaTeX backend (`tree-sitter-latex` + `comemo`).
    HLX_BACKEND_RUST_INCREMENTAL = 0,
    /// Checkpointed XeTeX/Tectonic worker backend (Unix only).
    HLX_BACKEND_CHECKPOINTED_TEX = 1,
    /// Full LaTeX in WebAssembly (pdfTeX, XeTeX, and LuaHBTeX) run via Wasmtime.
    ///
    /// When passed to `hlx_engine_new`, downloads bundle files on demand using `HLX_TEX_URL`
    /// (or the default URL) and caches them in `HLX_TEX_CACHE` (or the user cache directory).
    /// For explicit folder, URL, cache, date, or module-cache settings, use
    /// `hlx_engine_new_wasmtex`.
    HLX_BACKEND_WASM_TEX = 2,
}

/// Target PDF compliance profile for compacted export.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(non_camel_case_types)]
pub enum HlxExportProfile {
    /// Clean ISO 32000-2 (PDF 2.0) with a single xref stream and subsetted fonts.
    HLX_EXPORT_STANDARD_PDF20 = 0,
    /// Archival PDF/A-4 (ISO 19005-4).
    HLX_EXPORT_PDF_A4 = 1,
    /// Accessible Tagged PDF/UA-2 (ISO 14289-2).
    HLX_EXPORT_PDF_UA2 = 2,
    /// Dual-conformance PDF/A-4 + PDF/UA-2.
    HLX_EXPORT_PDF_A4_UA2 = 3,
}

impl From<HlxExportProfile> for ExportProfile {
    fn from(value: HlxExportProfile) -> Self {
        match value {
            HlxExportProfile::HLX_EXPORT_STANDARD_PDF20 => Self::StandardPdf20,
            HlxExportProfile::HLX_EXPORT_PDF_A4 => Self::PdfA4,
            HlxExportProfile::HLX_EXPORT_PDF_UA2 => Self::PdfUA2,
            HlxExportProfile::HLX_EXPORT_PDF_A4_UA2 => Self::PdfA4AndUA2,
        }
    }
}

/// Confidence rating for a forward or backward spatial sync hit.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(non_camel_case_types)]
pub enum HlxMatchConfidence {
    /// Query hit the exact enclosing span or item geometry.
    HLX_MATCH_EXACT = 0,
    /// Forward query walked up to an enclosing ancestor.
    HLX_MATCH_ENCLOSING = 1,
    /// Forward query fell back to a nearby sibling in the same file.
    HLX_MATCH_NEAREST_SIBLING = 2,
    /// Backward query hit whitespace and returned the nearest item within radius.
    HLX_MATCH_NEAREST = 3,
}

impl From<MatchConfidence> for HlxMatchConfidence {
    fn from(value: MatchConfidence) -> Self {
        match value {
            MatchConfidence::Exact => Self::HLX_MATCH_EXACT,
            MatchConfidence::Enclosing => Self::HLX_MATCH_ENCLOSING,
            MatchConfidence::NearestSibling => Self::HLX_MATCH_NEAREST_SIBLING,
            MatchConfidence::Nearest => Self::HLX_MATCH_NEAREST,
        }
    }
}

/// Severity level for a compiler diagnostic.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(non_camel_case_types)]
pub enum HlxDiagnosticSeverity {
    /// Fatal or recovering error.
    HLX_DIAG_ERROR = 0,
    /// Non-fatal warning.
    HLX_DIAG_WARNING = 1,
    /// Informational message.
    HLX_DIAG_INFO = 2,
}

impl From<Severity> for HlxDiagnosticSeverity {
    fn from(value: Severity) -> Self {
        match value {
            Severity::Error => Self::HLX_DIAG_ERROR,
            Severity::Warning => Self::HLX_DIAG_WARNING,
            Severity::Info => Self::HLX_DIAG_INFO,
        }
    }
}

/// Axis-aligned rectangle in page-space points (`pt`, top-left origin, Y-down).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HlxRect {
    /// Left edge X coordinate in points.
    pub x: f64,
    /// Top edge Y coordinate in points.
    pub y: f64,
    /// Non-negative width in points.
    pub width: f64,
    /// Non-negative height in points.
    pub height: f64,
}

impl From<Rect> for HlxRect {
    fn from(value: Rect) -> Self {
        Self {
            x: value.x,
            y: value.y,
            width: value.width,
            height: value.height,
        }
    }
}

/// Invalidated sub-page rectangle associated with a 0-based page index.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HlxDirtyRect {
    /// 0-based PDF page index.
    pub page_index: u32,
    /// Dirty bounding rectangle in page-space points (`pt`, top-left Y-down).
    pub rect: HlxRect,
}

/// PDF location returned by `hlx_forward_sync`.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HlxPdfLocation {
    /// 0-based PDF page index containing `rect`.
    pub page_index: u32,
    /// Bounding rectangle in page-space points (`pt`, top-left Y-down).
    pub rect: HlxRect,
    /// Match confidence level.
    pub confidence: HlxMatchConfidence,
}

/// Source location returned by `hlx_backward_sync`.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HlxSourceHit {
    /// Raw packed 64-bit `SpanId` (`0` if detached).
    pub span_id: u64,
    /// Virtual file identifier.
    pub file_id: u32,
    /// 0-based source line index.
    pub line: u32,
    /// 0-based UTF-8 byte column within `line`.
    pub col_utf8: u32,
    /// 0-based UTF-16 code unit column within `line`.
    pub col_utf16: u32,
    /// 0-based byte offset from the start of the file.
    pub byte_offset: usize,
    /// Bounding box of the matched visual item in page-space points (`pt`, top-left Y-down).
    pub pdf_rect: HlxRect,
    /// Match confidence level.
    pub confidence: HlxMatchConfidence,
}

/// Deterministic, timezone-aware timestamp for XMP and PDF metadata.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HlxPdfDate {
    /// Calendar year (`1..=9999`).
    pub year: u16,
    /// Calendar month (`1..=12`).
    pub month: u8,
    /// Day of month (`1..=31`).
    pub day: u8,
    /// Hour (`0..=23`).
    pub hour: u8,
    /// Minute (`0..=59`).
    pub minute: u8,
    /// Second (`0..=59`).
    pub second: u8,
    /// Signed UTC offset in minutes (`-720..=840`).
    pub utc_offset_minutes: i16,
}

impl Default for HlxPdfDate {
    fn default() -> Self {
        Self {
            year: 2026,
            month: 1,
            day: 1,
            hour: 0,
            minute: 0,
            second: 0,
            utc_offset_minutes: 0,
        }
    }
}

/// Configuration passed to `hlx_engine_new`.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HlxEngineConfig {
    /// Compiler backend implementation.
    pub backend_kind: HlxBackendKind,
    /// PDF header version for Revision 0 and live updates.
    pub pdf_version: HlxPdfVersion,
    /// Automatic idle-time compaction revision threshold (`0` disables).
    pub max_revisions: u64,
    /// Automatic idle-time compaction `dead_bytes / live_bytes` ratio (`0.0` disables).
    pub max_dead_byte_ratio: f32,
    /// Padding in points added around each dirty rectangle.
    pub dirty_rect_padding_pt: f64,
    /// Square tile edge length in pixels for incremental rasterization.
    pub render_tile_size_px: u32,
    /// Maximum byte budget for the incremental renderer LRU tile cache.
    pub render_cache_budget_bytes: usize,
    /// When `true`, `doc_seed` is used for deterministic trailer `/ID` derivation.
    pub has_doc_seed: bool,
    /// Deterministic 16-byte document creation seed (ignored when `has_doc_seed` is `false`).
    pub doc_seed: [u8; 16],
}

impl Default for HlxEngineConfig {
    fn default() -> Self {
        Self {
            backend_kind: HlxBackendKind::HLX_BACKEND_RUST_INCREMENTAL,
            pdf_version: HlxPdfVersion::HLX_PDF_VERSION_2_0,
            max_revisions: DEFAULT_MAX_REVISIONS,
            max_dead_byte_ratio: DEFAULT_MAX_DEAD_BYTE_RATIO,
            dirty_rect_padding_pt: DEFAULT_DIRTY_RECT_PADDING_PT,
            render_tile_size_px: DEFAULT_TILE_SIZE_PX,
            render_cache_budget_bytes: DEFAULT_CACHE_BUDGET_BYTES,
            has_doc_seed: false,
            doc_seed: [0u8; 16],
        }
    }
}

/// Configuration passed to `hlx_engine_new_wasmtex` for full LaTeX in WebAssembly
/// (pdfTeX, XeTeX, and LuaHBTeX run via Wasmtime).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct HlxWasmTexConfig {
    /// Optional null-terminated UTF-8 path to a local folder containing the TeX engines,
    /// formats, and packages. When `NULL`, files are downloaded on demand using `url`
    /// (or `HLX_TEX_URL` / the built-in default URL) and cached in `cache_dir` (or
    /// `HLX_TEX_CACHE` / the user cache directory).
    pub tex_dir: *const c_char,
    /// Optional null-terminated UTF-8 base URL for downloading TeX bundle files when
    /// `tex_dir` is `NULL`.
    pub url: *const c_char,
    /// Optional null-terminated UTF-8 directory for caching downloaded TeX bundle files
    /// when `tex_dir` is `NULL`.
    pub cache_dir: *const c_char,
    /// When `true`, `date` is passed to TeX as seconds since 1970-01-01T00:00:00Z.
    /// When `false`, the deterministic default `ENGINE_DATE` (2024-01-01 12:00:00 UTC)
    /// is used.
    pub has_date: bool,
    /// TeX clock override in seconds since 1970-01-01T00:00:00Z (ignored when `has_date`
    /// is `false`).
    pub date: u64,
    /// When `true`, caches compiled Wasmtime engine modules in the user cache directory.
    pub use_module_cache: bool,
}

impl Default for HlxWasmTexConfig {
    fn default() -> Self {
        Self {
            tex_dir: ptr::null(),
            url: ptr::null(),
            cache_dir: ptr::null(),
            has_date: false,
            date: ENGINE_DATE,
            use_module_cache: true,
        }
    }
}

/// Configuration passed to `hlx_export_pdf`.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct HlxExportConfig {
    /// Target PDF compliance profile.
    pub profile: HlxExportProfile,
    /// Optional null-terminated UTF-8 document title (required for PDF/UA-2).
    pub title: *const c_char,
    /// Optional null-terminated UTF-8 author name.
    pub author: *const c_char,
    /// Optional null-terminated UTF-8 subject/description.
    pub subject: *const c_char,
    /// Optional null-terminated UTF-8 BCP 47 language tag (defaults to `"en-US"` when `NULL`).
    pub language: *const c_char,
    /// Optional null-terminated UTF-8 creator tool name (defaults to `"hotlatex"` when `NULL`).
    pub creator: *const c_char,
    /// When `true`, embeds `creation_date` in XMP metadata.
    pub has_creation_date: bool,
    /// Creation timestamp (ignored when `has_creation_date` is `false`).
    pub creation_date: HlxPdfDate,
    /// When `true`, embeds `mod_date` in XMP metadata.
    pub has_mod_date: bool,
    /// Modification timestamp (ignored when `has_mod_date` is `false`).
    pub mod_date: HlxPdfDate,
    /// Deterministic 16-byte seed used for trailer `/ID` and XMP document UUID derivation.
    pub doc_seed: [u8; 16],
}

impl Default for HlxExportConfig {
    fn default() -> Self {
        Self {
            profile: HlxExportProfile::HLX_EXPORT_STANDARD_PDF20,
            title: ptr::null(),
            author: ptr::null(),
            subject: ptr::null(),
            language: ptr::null(),
            creator: ptr::null(),
            has_creation_date: false,
            creation_date: HlxPdfDate::default(),
            has_mod_date: false,
            mod_date: HlxPdfDate::default(),
            doc_seed: [0u8; 16],
        }
    }
}

/// Borrowed view of a single compiler diagnostic inside an `HlxDiagnosticList`.
///
/// The `message` and `suggestion` pointers remain valid only while the owning
/// `HlxDiagnosticList` has not been freed.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct HlxDiagnosticView {
    /// Diagnostic severity level.
    pub severity: HlxDiagnosticSeverity,
    /// Raw packed 64-bit `SpanId` (`0` if detached).
    pub span_id: u64,
    /// `true` if `file_id`, `line`, and `col_utf8` contain valid source coordinates.
    pub has_location: bool,
    /// Virtual file identifier (valid when `has_location` is `true`).
    pub file_id: u32,
    /// 0-based source line index (valid when `has_location` is `true`).
    pub line: u32,
    /// 0-based UTF-8 byte column within `line` (valid when `has_location` is `true`).
    pub col_utf8: u32,
    /// Null-terminated UTF-8 diagnostic message (never `NULL`).
    pub message: *const c_char,
    /// Optional null-terminated UTF-8 suggestion string (may be `NULL`).
    pub suggestion: *const c_char,
}

/// Opaque handle owning a `HotLatexEngine` and synchronized `IncrementalPdfRenderer`.
pub struct HlxEngine {
    pub(crate) engine: HotLatexEngine,
    pub(crate) renderer: IncrementalPdfRenderer,
    pub(crate) renderer_needs_full_reload: bool,
    pub(crate) pending_render_dirty: Vec<(u32, Vec<Rect>)>,
    pub(crate) has_document: bool,
}

impl fmt::Debug for HlxEngine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HlxEngine")
            .field("engine", &self.engine)
            .field("renderer", &self.renderer)
            .field(
                "renderer_needs_full_reload",
                &self.renderer_needs_full_reload,
            )
            .field("pending_render_dirty_len", &self.pending_render_dirty.len())
            .field("has_document", &self.has_document)
            .finish()
    }
}

/// Opaque handle owning an append-only incremental PDF patch and its dirty rectangles.
#[derive(Debug)]
pub struct HlxPatch {
    pub(crate) patch: RevisionPatch,
    pub(crate) dirty_rects: Vec<HlxDirtyRect>,
}

/// Opaque handle owning a tightly packed straight RGBA8 pixel buffer.
#[derive(Debug)]
pub struct HlxPixmap {
    pub(crate) pixmap: RgbaPixmap,
}

/// Opaque handle owning a contiguous byte buffer returned from the engine.
#[derive(Debug)]
pub struct HlxByteBuf {
    pub(crate) bytes: Vec<u8>,
}

/// Opaque handle owning a list of PDF spatial sync locations.
#[derive(Debug)]
pub struct HlxLocationList {
    pub(crate) locations: Vec<HlxPdfLocation>,
}

#[derive(Debug)]
pub(crate) struct OwnedDiagnostic {
    pub(crate) severity: HlxDiagnosticSeverity,
    pub(crate) span_id: u64,
    pub(crate) has_location: bool,
    pub(crate) file_id: u32,
    pub(crate) line: u32,
    pub(crate) col_utf8: u32,
    pub(crate) message: CString,
    pub(crate) suggestion: Option<CString>,
}

impl OwnedDiagnostic {
    pub(crate) fn from_diagnostic(diag: &Diagnostic) -> Self {
        let message = sanitize_owned_cstring(&diag.message);
        let suggestion = diag.suggestion.as_deref().map(sanitize_owned_cstring);
        let (has_location, file_id, line, col_utf8) = match diag.location {
            Some(loc) => (true, loc.file_id.as_u32(), loc.line, loc.col_utf8),
            None => (false, 0, 0, 0),
        };
        Self {
            severity: diag.severity.into(),
            span_id: diag.span.into_raw(),
            has_location,
            file_id,
            line,
            col_utf8,
            message,
            suggestion,
        }
    }

    pub(crate) fn as_view(&self) -> HlxDiagnosticView {
        HlxDiagnosticView {
            severity: self.severity,
            span_id: self.span_id,
            has_location: self.has_location,
            file_id: self.file_id,
            line: self.line,
            col_utf8: self.col_utf8,
            message: self.message.as_ptr(),
            suggestion: self.suggestion.as_ref().map_or(ptr::null(), |s| s.as_ptr()),
        }
    }
}

/// Opaque handle owning a snapshot of compiler diagnostics.
#[derive(Debug)]
pub struct HlxDiagnosticList {
    pub(crate) entries: Vec<OwnedDiagnostic>,
}

fn sanitize_owned_cstring(text: &str) -> CString {
    if !text.as_bytes().contains(&0)
        && let Ok(c) = CString::new(text.as_bytes())
    {
        return c;
    }
    CString::new(text.replace('\0', " ")).unwrap_or_default()
}
