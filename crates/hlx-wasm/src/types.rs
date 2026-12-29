//! Serializable data transfer objects shared between [`crate::WasmCore`] and JS bindings.

use hlx_engine::{Diagnostic, DiagnosticCode, PdfLocation, Rect, Severity, SourceTarget};
use hlx_render::TileKey;
use hlx_scene::Size;
use hlx_spatial::MatchConfidence;
use serde::{Deserialize, Serialize};

/// Optional engine and renderer configuration passed to `new WasmHotLatexEngine(config)`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WasmEngineConfig {
    /// PDF header version: `"1.7"` or `"2.0"` (defaults to `"2.0"`).
    pub pdf_version: Option<String>,
    /// Maximum incremental revisions before automatic idle compaction triggers (`0` disables).
    pub max_revisions: Option<u64>,
    /// Maximum `dead_bytes / live_bytes` ratio before automatic idle compaction triggers (`0.0` disables).
    pub max_dead_byte_ratio: Option<f32>,
    /// Square tile edge length in pixels (defaults to `256`).
    pub tile_size_px: Option<u32>,
    /// LRU tile cache memory budget in MiB (defaults to `128`).
    #[serde(rename = "tileCacheBudgetMiB", alias = "tileCacheBudgetMib")]
    pub tile_cache_budget_mib: Option<u32>,
}

/// Page dimensions in PDF points (`pt`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WasmPageSize {
    /// Page width in points.
    pub width_pt: f64,
    /// Page height in points.
    pub height_pt: f64,
}

impl From<Size> for WasmPageSize {
    fn from(size: Size) -> Self {
        Self {
            width_pt: size.width,
            height_pt: size.height,
        }
    }
}

/// Axis-aligned rectangle in page-space points (`pt`, top-left origin, Y-down).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WasmRect {
    /// Left X coordinate in points.
    pub x: f64,
    /// Top Y coordinate in points.
    pub y: f64,
    /// Rectangle width in points.
    pub width: f64,
    /// Rectangle height in points.
    pub height: f64,
}

impl From<Rect> for WasmRect {
    fn from(rect: Rect) -> Self {
        Self {
            x: rect.x,
            y: rect.y,
            width: rect.width,
            height: rect.height,
        }
    }
}

/// Sub-page invalidated rectangle tied to a 0-based page index.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WasmDirtyRect {
    /// 0-based page index.
    pub page_index: u32,
    /// Left X coordinate in points.
    pub x: f64,
    /// Top Y coordinate in points.
    pub y: f64,
    /// Rectangle width in points.
    pub width: f64,
    /// Rectangle height in points.
    pub height: f64,
}

impl WasmDirtyRect {
    /// Constructs a [`WasmDirtyRect`] from a page index and scene [`Rect`].
    #[must_use]
    pub const fn from_page_rect(page_index: u32, rect: Rect) -> Self {
        Self {
            page_index,
            x: rect.x,
            y: rect.y,
            width: rect.width,
            height: rect.height,
        }
    }
}

/// Key identifying an invalidated tile inside the renderer's LRU cache.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WasmTileKey {
    /// 0-based page index.
    pub page_index: u32,
    /// Quantized zoom bucket (`0.1 DPI` per unit).
    pub zoom_bucket: u16,
    /// 0-based tile column index.
    pub tile_x: u16,
    /// 0-based tile row index.
    pub tile_y: u16,
}

impl From<TileKey> for WasmTileKey {
    fn from(key: TileKey) -> Self {
        Self {
            page_index: key.page_index,
            zoom_bucket: key.zoom_bucket,
            tile_x: key.tile_x,
            tile_y: key.tile_y,
        }
    }
}

/// Diagnostic severity level serialized to JS.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum WasmSeverity {
    /// Fatal or recovering error.
    Error,
    /// Non-fatal warning.
    Warning,
    /// Informational message.
    Info,
}

impl From<Severity> for WasmSeverity {
    fn from(severity: Severity) -> Self {
        match severity {
            Severity::Error => Self::Error,
            Severity::Warning => Self::Warning,
            Severity::Info => Self::Info,
        }
    }
}

/// Resolved source coordinate associated with a diagnostic.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WasmSourceLocation {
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
}

/// Compiler diagnostic serialized to JS.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WasmDiagnostic {
    /// Diagnostic severity.
    pub severity: WasmSeverity,
    /// Stable diagnostic code name.
    pub code: String,
    /// Human-readable message.
    pub message: String,
    /// Optional suggestion text.
    pub suggestion: Option<String>,
    /// Optional resolved source location.
    pub location: Option<WasmSourceLocation>,
}

impl From<Diagnostic> for WasmDiagnostic {
    fn from(diag: Diagnostic) -> Self {
        let code = diagnostic_code_name(diag.code).to_owned();
        let location = diag.location.map(|loc| WasmSourceLocation {
            file_id: loc.file_id.as_u32(),
            line: loc.line,
            col_utf8: loc.col_utf8,
            col_utf16: loc.col_utf16,
            byte_offset: loc.byte_offset,
        });
        Self {
            severity: diag.severity.into(),
            code,
            message: diag.message,
            suggestion: diag.suggestion,
            location,
        }
    }
}

const fn diagnostic_code_name(code: DiagnosticCode) -> &'static str {
    match code {
        DiagnosticCode::SyntaxError => "syntaxError",
        DiagnosticCode::UnclosedGroup => "unclosedGroup",
        DiagnosticCode::UnclosedEnvironment => "unclosedEnvironment",
        DiagnosticCode::UnknownCommand => "unknownCommand",
        DiagnosticCode::UnknownPackage => "unknownPackage",
        DiagnosticCode::MacroRecursionLimit => "macroRecursionLimit",
        DiagnosticCode::MissingFile => "missingFile",
        DiagnosticCode::MissingImage => "missingImage",
        DiagnosticCode::UndefinedReference => "undefinedReference",
        DiagnosticCode::InvalidUtf8 => "invalidUtf8",
        DiagnosticCode::LayoutWarning => "layoutWarning",
        DiagnosticCode::OverfullVBox => "overfullVBox",
        DiagnosticCode::Unsupported => "unsupported",
    }
}

/// Spatial lookup match confidence serialized to JS.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum WasmMatchConfidence {
    /// Exact span or item geometry match.
    Exact,
    /// Walked up to an enclosing ancestor span.
    Enclosing,
    /// Fell back to nearest sibling in the same source file.
    NearestSibling,
    /// Whitespace click matched nearest item within radius.
    Nearest,
}

impl From<MatchConfidence> for WasmMatchConfidence {
    fn from(confidence: MatchConfidence) -> Self {
        match confidence {
            MatchConfidence::Exact => Self::Exact,
            MatchConfidence::Enclosing => Self::Enclosing,
            MatchConfidence::NearestSibling => Self::NearestSibling,
            MatchConfidence::Nearest => Self::Nearest,
        }
    }
}

/// Forward sync PDF bounding box returned to JS.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WasmPdfLocation {
    /// 0-based page index.
    pub page_index: u32,
    /// Left X coordinate in points.
    pub x: f64,
    /// Top Y coordinate in points.
    pub y: f64,
    /// Width in points.
    pub width: f64,
    /// Height in points.
    pub height: f64,
    /// Match confidence level.
    pub confidence: WasmMatchConfidence,
}

impl From<PdfLocation> for WasmPdfLocation {
    fn from(loc: PdfLocation) -> Self {
        Self {
            page_index: loc.page_index,
            x: loc.rect.x,
            y: loc.rect.y,
            width: loc.rect.width,
            height: loc.rect.height,
            confidence: loc.confidence.into(),
        }
    }
}

/// Backward sync source location hit returned to JS.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WasmSourceHit {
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
    /// 0-based line index where the clicked word or symbol ends.
    ///
    /// All four end coordinates equal the start ones when only the source line is known.
    pub end_line: u32,
    /// 0-based UTF-8 byte column of the end within `end_line`.
    pub end_col_utf8: u32,
    /// 0-based UTF-16 code unit column of the end within `end_line`.
    pub end_col_utf16: u32,
    /// 0-based byte offset of the end from the start of the file.
    pub end_byte_offset: usize,
    /// Bounding box of the matched word, symbol, or visual item in page-space points.
    pub pdf_rect: WasmRect,
    /// Match confidence level.
    pub confidence: WasmMatchConfidence,
}

impl From<SourceTarget> for WasmSourceHit {
    fn from(target: SourceTarget) -> Self {
        let SourceTarget { hit, end } = target;
        Self {
            file_id: hit.location.file_id.as_u32(),
            line: hit.location.line,
            col_utf8: hit.location.col_utf8,
            col_utf16: hit.location.col_utf16,
            byte_offset: hit.location.byte_offset,
            end_line: end.line,
            end_col_utf8: end.col_utf8,
            end_col_utf16: end.col_utf16,
            end_byte_offset: end.byte_offset,
            pdf_rect: hit.pdf_rect.into(),
            confidence: hit.confidence.into(),
        }
    }
}

/// Deterministic PDF timestamp passed inside [`WasmExportMetadata`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WasmPdfDate {
    /// Four-digit calendar year (`1..=9999`).
    pub year: u16,
    /// Calendar month (`1..=12`).
    pub month: u8,
    /// Day of month (`1..=31`).
    pub day: u8,
    /// Hour of day (`0..=23`).
    pub hour: u8,
    /// Minute of hour (`0..=59`).
    pub minute: u8,
    /// Second of minute (`0..=59`).
    pub second: u8,
    /// Signed offset from UTC in minutes (`-720..=840`).
    #[serde(default)]
    pub utc_offset_minutes: i16,
}

/// Document metadata passed to `export_pdf(profile, metadata)`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WasmExportMetadata {
    /// Document title (required for PDF/UA-2).
    pub title: Option<String>,
    /// Primary author name.
    pub author: Option<String>,
    /// Short subject or description.
    pub subject: Option<String>,
    /// Keywords list.
    pub keywords: Option<Vec<String>>,
    /// BCP 47 language tag (defaults to `"en-US"` when omitted; required non-empty for PDF/UA-2).
    pub language: Option<String>,
    /// Authoring tool string (defaults to `"hotlatex"` when omitted).
    pub creator: Option<String>,
    /// Optional deterministic creation date.
    pub creation_date: Option<WasmPdfDate>,
    /// Optional deterministic modification date.
    pub mod_date: Option<WasmPdfDate>,
}

/// Native return payload from [`crate::WasmCore::open_root`].
#[derive(Debug, Clone, PartialEq)]
pub struct OpenRootResult {
    /// Total number of pages in Revision 0.
    pub page_count: u32,
    /// Revision number (always `0` on `open_root`).
    pub revision: u64,
    /// Complete Revision 0 PDF byte buffer.
    pub pdf_bytes: Vec<u8>,
    /// Page dimensions in PDF points for every page.
    pub page_sizes: Vec<WasmPageSize>,
    /// Diagnostics emitted during initial compile.
    pub diagnostics: Vec<WasmDiagnostic>,
    /// `true` if cross-references and layout converged.
    pub converged: bool,
}

/// Native return payload from [`crate::WasmCore::apply_edit`] and
/// [`crate::WasmCore::drive_background`].
#[derive(Debug, Clone, PartialEq)]
pub struct PatchResult {
    /// `true` when PDF bytes changed (either an incremental patch or compaction).
    pub changed: bool,
    /// `true` when background convergence reached a fixed point.
    pub converged: bool,
    /// Current PDF revision number.
    pub revision: u64,
    /// Byte offset where `patch_bytes` begins in the live PDF (`0` when compacted).
    pub base_offset: u64,
    /// Raw appended patch bytes (or full compacted PDF bytes when `compacted == true`).
    pub patch_bytes: Vec<u8>,
    /// Sub-page dirty rectangles reported for repainting.
    pub dirty_rects: Vec<WasmDirtyRect>,
    /// Tile keys evicted from the renderer cache.
    pub invalidated_tiles: Vec<WasmTileKey>,
    /// Latest compiler diagnostics.
    pub diagnostics: Vec<WasmDiagnostic>,
    /// Total page count of the current committed document.
    pub page_count: u32,
    /// Dimensions of every page, if any of them changed since the last result.
    pub page_sizes: Option<Vec<WasmPageSize>>,
    /// Measured latency in milliseconds.
    pub latency_ms: f32,
    /// `true` when automatic compaction rewrote the session PDF in place.
    pub compacted: bool,
}

/// Native straight RGBA8 pixel buffer returned by render methods.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderedBitmap {
    /// Bitmap width in pixels.
    pub width: u32,
    /// Bitmap height in pixels.
    pub height: u32,
    /// Horizontal destination offset in page pixels.
    pub offset_x: i32,
    /// Vertical destination offset in page pixels.
    pub offset_y: i32,
    /// Tightly packed row-major straight RGBA8 bytes (`width * height * 4`).
    pub rgba: Vec<u8>,
}

/// PostScript figure as pdfTeX can include it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConvertedFigure {
    /// The figure as a PDF file, or `None` if it is not PostScript.
    pub pdf: Option<Vec<u8>>,
    /// What the PDF file lacks, or why there is none.
    pub warnings: Vec<String>,
}

/// One call of MakeIndex; see [`hlx_index::Job`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WasmIndexJob {
    /// Arguments of the program, without its name.
    pub arguments: Vec<String>,
    /// File with the unsorted entries.
    pub input: String,
    /// File that LaTeX reads in its next run.
    pub output: String,
    /// File for what MakeIndex says about the entries.
    pub transcript: String,
    /// Whether the input belongs to the package `glossaries`.
    pub is_glossary: bool,
}

impl From<hlx_index::Job> for WasmIndexJob {
    fn from(job: hlx_index::Job) -> Self {
        Self {
            arguments: job.arguments,
            input: job.input,
            output: job.output,
            transcript: job.transcript,
            is_glossary: job.is_glossary,
        }
    }
}

impl From<WasmIndexJob> for hlx_index::Job {
    fn from(job: WasmIndexJob) -> Self {
        Self {
            arguments: job.arguments,
            input: job.input,
            output: job.output,
            transcript: job.transcript,
            is_glossary: job.is_glossary,
        }
    }
}

/// What the page has to do about indexes after a run of LaTeX; see [`hlx_index::Plan`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WasmIndexPlan {
    pub jobs: Vec<WasmIndexJob>,
    /// Why some lists will be missing or look different.
    pub warnings: Vec<String>,
}

impl From<hlx_index::Plan> for WasmIndexPlan {
    fn from(plan: hlx_index::Plan) -> Self {
        Self {
            jobs: plan.jobs.into_iter().map(WasmIndexJob::from).collect(),
            warnings: plan.warnings,
        }
    }
}
