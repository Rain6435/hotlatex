use std::collections::BTreeMap;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use hlx_scene::{Color, ImageFormat, ImageId, ResourceRegistry, Size};
use hlx_span::{SourceLocation, SpanId};
use hlx_vfs::{FileId, VfsRead};

use crate::bibtex::{BibStyle, decode_latex_accents};
use crate::diagnostics::{Diagnostic, DiagnosticCode, Severity, suggest_command};
use crate::flow::FlowState;
use crate::font::FontSlot;
use crate::image::{register_resolved_image, resolve_image_in_vfs};
use crate::macros::{
    ArgReader, MAX_MACRO_DEPTH, MacroEnv, control_word, expand_macro, group_len, parse_definition,
};
use crate::parser::{ParsedFile, RawBlock, RawBlockKind};
use crate::text::{
    decode_escape, ignored_command_args, is_ignored_command, ligature, space_after_command,
    unsupported_layout_setting, verb_argument,
};

/// Macro expansions allowed per compile in running text, against macros that double at every level.
const MAX_MACRO_EXPANSIONS: usize = 200_000;

/// Maximum permitted `\input` / `\include` nesting depth.
pub(crate) const MAX_INCLUDE_DEPTH: usize = 16;

/// Document classes whose layout this backend approximates.
const KNOWN_CLASSES: &[&str] = &["article", "report", "book"];

/// Known LaTeX packages recognized without emitting a warning.
const KNOWN_PACKAGES: &[&str] = &[
    "amsmath",
    "amssymb",
    "amsfonts",
    "amsthm",
    "mathtools",
    "graphicx",
    "hyperref",
    "geometry",
    "xcolor",
    "color",
    "fontspec",
    "inputenc",
    "fontenc",
    "babel",
    "microtype",
    "booktabs",
    "array",
    "tabularx",
    "longtable",
    "listings",
    "verbatim",
    "url",
    "float",
    "caption",
    "subcaption",
    "enumitem",
    "fancyhdr",
    "setspace",
    "cite",
    "natbib",
    "biblatex",
    "lipsum",
    "blindtext",
    "balance",
    "stfloats",
    "dblfloatfix",
    "siunitx",
    "bm",
    "lmodern",
    "textcomp",
    "enumerate",
    "xspace",
];

/// Paper, margin, typography, and metadata configuration collected from the preamble.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct DocumentConfig {
    pub(crate) page_size: Size,
    pub(crate) margin_left: f64,
    pub(crate) margin_right: f64,
    pub(crate) margin_top: f64,
    pub(crate) margin_bottom: f64,
    pub(crate) base_font_size_pt: f32,
    pub(crate) is_report: bool,
    pub(crate) two_column: bool,
    pub(crate) column_sep: f64,
    pub(crate) balance_columns: bool,
    pub(crate) title: String,
    pub(crate) author: String,
    pub(crate) date: String,
}

impl Default for DocumentConfig {
    fn default() -> Self {
        Self {
            page_size: Size::US_LETTER,
            margin_left: 72.0,
            margin_right: 72.0,
            margin_top: 72.0,
            margin_bottom: 72.0,
            base_font_size_pt: 10.0,
            is_report: false,
            two_column: false,
            column_sep: 18.0,
            balance_columns: false,
            title: String::new(),
            author: String::new(),
            date: String::new(),
        }
    }
}

impl DocumentConfig {
    pub(crate) fn content_width(&self) -> f64 {
        (self.page_size.width - self.margin_left - self.margin_right).max(72.0)
    }

    pub(crate) fn content_height(&self) -> f64 {
        (self.page_size.height - self.margin_top - self.margin_bottom).max(72.0)
    }
}

/// Active text formatting state attached to inline atoms.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct TextStyle {
    pub(crate) bold: bool,
    pub(crate) italic: bool,
    pub(crate) mono: bool,
    pub(crate) underline: bool,
    /// Lowercase letters drawn as smaller capitals.
    pub(crate) small_caps: bool,
    /// Font size scaled to tenths of a point (`100` = `10.0 pt`).
    pub(crate) size_dp: u32,
    /// RGBA color packed as `[r, g, b, a]`.
    pub(crate) color: [u8; 4],
}

impl TextStyle {
    pub(crate) fn body(base_size_pt: f32) -> Self {
        Self {
            bold: false,
            italic: false,
            mono: false,
            underline: false,
            small_caps: false,
            size_dp: (base_size_pt * 10.0).round().max(40.0) as u32,
            color: [0, 0, 0, 255],
        }
    }

    pub(crate) fn size_pt(self) -> f32 {
        (self.size_dp as f32) / 10.0
    }

    pub(crate) fn font_slot(self) -> FontSlot {
        if self.mono {
            FontSlot::MonoRegular
        } else if self.bold && self.italic {
            FontSlot::SerifBoldItalic
        } else if self.bold {
            FontSlot::SerifBold
        } else if self.italic {
            FontSlot::SerifItalic
        } else {
            FontSlot::SerifRegular
        }
    }

    pub(crate) fn scene_color(self) -> Color {
        Color::rgba8(self.color[0], self.color[1], self.color[2], self.color[3])
    }
}

/// Citation formatting variant (`\cite`, `\citep`, `\citet`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum CiteKind {
    Cite,
    Citep,
    Citet,
}

/// Inline atom inside a paragraph, list item, heading, or caption.
///
/// Cross-references (`Ref`, `PageRef`, `Cite`) stay unresolved here so `#[comemo::memoize]`
/// layout queries `world.resolve_label(key)` / `world.resolve_citation(key)` directly for
/// exact dependency tracking.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum InlineAtom {
    /// Text run carrying its exact style and line-level `SpanId`.
    Text {
        text: String,
        style: TextStyle,
        span: SpanId,
    },
    /// Inline math formula (`$...$`, `\(...\)`).
    InlineMath {
        latex: String,
        size_dp: u32,
        color: [u8; 4],
        span: SpanId,
    },
    /// Unresolved `\ref{key}` or `\eqref{key}`.
    Ref {
        key: String,
        eqref: bool,
        style: TextStyle,
        span: SpanId,
    },
    /// Unresolved `\pageref{key}`.
    PageRef {
        key: String,
        style: TextStyle,
        span: SpanId,
    },
    /// Unresolved `\cite`, `\citep`, or `\citet` citation(s).
    Cite {
        keys: Vec<String>,
        pre_note: Option<String>,
        post_note: Option<String>,
        kind: CiteKind,
        style: TextStyle,
        span: SpanId,
    },
    /// Hyperlink `\href{uri}{label}` or `\url{uri}`.
    Link {
        uri: String,
        label: String,
        style: TextStyle,
        span: SpanId,
    },
    /// `\footnote{...}` extracted into page footer notes during layout/pagination.
    Footnote {
        number: u32,
        atoms: Vec<InlineAtom>,
        span: SpanId,
    },
    /// Rectangular rule `\rule{width}{height}`.
    Rule {
        width: TableDim,
        height: TableDim,
        color: [u8; 4],
        span: SpanId,
    },
    /// Explicit line break (`\\` inside text).
    LineBreak,
    /// Horizontal space that takes up what is left of the line (`\hfill`).
    Fill,
    /// End of a list label. The item text starts at the paragraph's hanging indent.
    LabelEnd {
        /// The label ends next to the text, instead of starting at the left edge.
        right_aligned: bool,
    },
    /// Framed note in place of content that this backend cannot draw.
    Placeholder {
        text: String,
        style: TextStyle,
        span: SpanId,
    },
}

/// Hashes `value` with BLAKE3 through its `Hash` implementation.
pub(crate) fn hash_of<T: Hash + ?Sized>(value: &T) -> [u8; 32] {
    struct Adapter(blake3::Hasher);
    impl Hasher for Adapter {
        fn finish(&self) -> u64 {
            0
        }
        fn write(&mut self, bytes: &[u8]) {
            self.0.update(bytes);
        }
    }
    let mut hasher = Adapter(blake3::Hasher::new());
    value.hash(&mut hasher);
    *hasher.0.finalize().as_bytes()
}

/// Paragraph content paired with its stable `SpanId` and deterministic content hash for `O(1)`
/// memoization key comparisons.
#[derive(Debug, Clone)]
pub(crate) struct HashedParagraph {
    pub(crate) span_id: SpanId,
    pub(crate) content_hash: [u8; 32],
    pub(crate) atoms: Arc<Vec<InlineAtom>>,
    pub(crate) labels: Arc<Vec<LabelDef>>,
}

impl HashedParagraph {
    /// Hashes the atoms themselves, so a changed macro, counter, or style is a changed paragraph.
    pub(crate) fn new(span_id: SpanId, atoms: Vec<InlineAtom>, labels: Vec<LabelDef>) -> Self {
        Self {
            span_id,
            content_hash: hash_of(&atoms),
            atoms: Arc::new(atoms),
            labels: Arc::new(labels),
        }
    }
}

impl PartialEq for HashedParagraph {
    fn eq(&self, other: &Self) -> bool {
        self.span_id == other.span_id && self.content_hash == other.content_hash
    }
}

impl Eq for HashedParagraph {}

impl Hash for HashedParagraph {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.span_id.hash(state);
        self.content_hash.hash(state);
    }
}

/// `\label{key}` definition bound to an enclosing section/equation/figure number.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct LabelDef {
    pub(crate) key: String,
    pub(crate) section_num: String,
}

/// Dimension in `tabular` `p{<dim>}` or `\rule` specifications.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum TableDim {
    /// Fixed dimension in tenths of a point (`1440` = `144.0 pt` = `2 in`).
    PtDp(u32),
    /// Fraction of available width (`\linewidth`, `\columnwidth`, `\textwidth`) in basis points (`10_000` = `1.0`).
    FracBp(u32),
}

impl TableDim {
    pub(crate) fn resolve(self, avail_w: f64) -> f64 {
        match self {
            Self::PtDp(dp) => (f64::from(dp) / 10.0).max(1.0),
            Self::FracBp(bp) => (avail_w * (f64::from(bp) / 10_000.0)).max(1.0),
        }
    }
}

/// Column specification for `tabular` columns.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum TableColAlign {
    Left,
    Center,
    Right,
    Paragraph { width: TableDim },
}

/// Horizontal rule kind inside a `tabular` environment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum TableRuleKind {
    HLine,
    TopRule,
    MidRule,
    BottomRule,
    CLine {
        /// 1-based inclusive start column index.
        start_col: usize,
        /// 1-based inclusive end column index.
        end_col: usize,
    },
}

/// Single cell inside a `tabular` row, supporting `\multicolumn`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct TableCell {
    pub(crate) span_cols: usize,
    pub(crate) override_align: Option<TableColAlign>,
    pub(crate) left_vrule: Option<u8>,
    pub(crate) right_vrule: Option<u8>,
    pub(crate) atoms: Vec<InlineAtom>,
}

/// Row inside a `tabular` environment.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum TableRow {
    Rule(TableRuleKind),
    Cells(Vec<TableCell>),
}

/// Lowered `tabular` table payload shared by standalone `tabular` and `table`/`table*` floats.
#[derive(Debug, Clone)]
pub(crate) struct TabularData {
    pub(crate) col_specs: Vec<TableColAlign>,
    pub(crate) vrules: Vec<u8>,
    pub(crate) rows: Arc<Vec<TableRow>>,
    pub(crate) span_id: SpanId,
    pub(crate) content_hash: [u8; 32],
}

/// Placement specifier flags for `figure`, `table`, `figure*`, and `table*` floats.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct FloatPlacement {
    pub(crate) here: bool,
    pub(crate) exact_here: bool,
    pub(crate) top: bool,
    pub(crate) bottom: bool,
    pub(crate) page: bool,
}

impl Default for FloatPlacement {
    fn default() -> Self {
        // LaTeX default `[tbp]`.
        Self {
            here: false,
            exact_here: false,
            top: true,
            bottom: true,
            page: true,
        }
    }
}

impl FloatPlacement {
    pub(crate) fn parse(opt: Option<&str>) -> Self {
        let Some(raw) = opt else {
            return Self::default();
        };
        let cleaned: String = raw
            .chars()
            .filter(|c| !c.is_whitespace() && *c != '!')
            .collect();
        if cleaned.is_empty() {
            return Self::default();
        }
        let mut p = Self {
            here: false,
            exact_here: false,
            top: false,
            bottom: false,
            page: false,
        };
        for ch in cleaned.chars() {
            match ch {
                'H' => {
                    p.here = true;
                    p.exact_here = true;
                }
                'h' => p.here = true,
                't' => p.top = true,
                'b' => p.bottom = true,
                'p' => p.page = true,
                _ => {}
            }
        }
        if !p.here && !p.top && !p.bottom && !p.page {
            return Self::default();
        }
        p
    }
}

/// Float environment kind (`figure`/`figure*` vs `table`/`table*`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum FloatKind {
    Figure,
    Table,
}

/// Image reference resolved from `\includegraphics`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct ResolvedFigureImage {
    pub(crate) image_id: ImageId,
    pub(crate) format: ImageFormat,
    pub(crate) intrinsic_w_px: u32,
    pub(crate) intrinsic_h_px: u32,
    pub(crate) width_frac_bp: Option<u32>,
    pub(crate) width_is_textwidth: bool,
    pub(crate) explicit_width_dp: Option<u32>,
    pub(crate) alt_text: String,
}

/// Variant of a display math block determining alignment and row numbering behavior.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum DisplayMathKind {
    /// Single display equation (`$$...$$`, `\[...\]`, `equation`, `equation*`).
    Equation,
    /// Multi-row `&`-aligned right/left pairs (`align`, `align*`, `eqnarray`, `flalign`, `alignat`).
    Align,
    /// Multi-row independently centered equations (`gather`, `gather*`, `multline`).
    Gather,
}

/// Single row inside a display math block with its optional equation number and line spans.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct DisplayMathRow {
    pub(crate) latex: String,
    pub(crate) eq_num: Option<String>,
    pub(crate) span_id: SpanId,
    /// Sorted `(relative_byte_offset, SpanId)` entries for multi-line matrices inside the row.
    pub(crate) line_spans: Vec<(usize, SpanId)>,
}

/// Lowered document-level block ready for memoized layout and pagination.
#[derive(Debug, Clone)]
pub(crate) enum DocBlock {
    TitleBlock {
        title: String,
        author: String,
        date: String,
        span_id: SpanId,
        content_hash: [u8; 32],
    },
    Abstract {
        title_para: HashedParagraph,
        body_para: HashedParagraph,
    },
    Toc {
        span_id: SpanId,
    },
    Heading {
        level: u8,
        number: String,
        plain_title: String,
        para: HashedParagraph,
    },
    Paragraph {
        para: HashedParagraph,
        centered: bool,
    },
    /// First paragraph of a list item, starting with its label and a [`InlineAtom::LabelEnd`].
    ListItem {
        para: HashedParagraph,
        /// Distance from the left edge to the item text.
        hang: f64,
    },
    /// Block set in a narrower column, as inside a list item or a quotation.
    Inset {
        left: f64,
        right: f64,
        /// Width of a `minipage`, applied before `left` and `right`.
        width: Option<TableDim>,
        block: Box<DocBlock>,
    },
    DisplayMath {
        kind: DisplayMathKind,
        alt_latex: String,
        rows: Arc<Vec<DisplayMathRow>>,
        span_id: SpanId,
        content_hash: [u8; 32],
        labels: Vec<LabelDef>,
    },
    Verbatim {
        lines: Arc<Vec<String>>,
        span_id: SpanId,
        content_hash: [u8; 32],
    },
    Tabular(TabularData),
    Float(Box<FloatBlock>),
    Bibliography {
        title: String,
        span_id: SpanId,
        entries: Arc<Vec<BibEntryBlock>>,
    },
    SetColumns {
        two_column: bool,
        header: Option<HashedParagraph>,
    },
    SetColumnSep(f64),
    Balance,
    PageBreak {
        clear_floats: bool,
    },
}

/// Boxed payload for [`DocBlock::Float`].
#[derive(Debug, Clone)]
pub(crate) struct FloatBlock {
    pub(crate) kind: FloatKind,
    pub(crate) starred: bool,
    pub(crate) placement: FloatPlacement,
    pub(crate) image: Option<ResolvedFigureImage>,
    pub(crate) tabular: Option<TabularData>,
    pub(crate) body_para: Option<HashedParagraph>,
    pub(crate) caption: Option<HashedParagraph>,
    pub(crate) caption_above: bool,
    pub(crate) span_id: SpanId,
    pub(crate) location: Option<SourceLocation>,
    pub(crate) content_hash: [u8; 32],
    pub(crate) labels: Vec<LabelDef>,
}

/// Single formatted bibliography entry ready for memoized layout and page tracking.
#[derive(Debug, Clone)]
pub(crate) struct BibEntryBlock {
    pub(crate) key_lower: String,
    pub(crate) label: String,
    pub(crate) para: HashedParagraph,
}

impl DocBlock {
    pub(crate) fn labels(&self) -> &[LabelDef] {
        match self {
            Self::Heading { para, .. }
            | Self::Paragraph { para, .. }
            | Self::ListItem { para, .. } => &para.labels,
            Self::Inset { block, .. } => block.labels(),
            Self::DisplayMath { labels, .. } => labels,
            Self::Float(f) => &f.labels,
            _ => &[],
        }
    }
}

/// Requested `.bib` resource resolved (or missing) from `\bibliography` / `\addbibresource`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BibResourceRequest {
    pub(crate) raw_path: String,
    pub(crate) resolved_file: Option<FileId>,
    pub(crate) span: SpanId,
    pub(crate) location: Option<SourceLocation>,
}

/// Citation key usage recorded in first-appearance document order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CitedKeyUse {
    pub(crate) key_lower: String,
    pub(crate) raw_key: String,
    pub(crate) span: SpanId,
    pub(crate) location: Option<SourceLocation>,
}

type EvalCacheKey = (SpanId, [u8; 32], u64, TextStyle);
#[derive(Debug, Clone)]
pub(crate) struct EvalCacheValue {
    pub(crate) para: HashedParagraph,
    /// Text style in effect after the paragraph.
    pub(crate) end_style: TextStyle,
    pub(crate) cited_uses: Arc<Vec<CitedKeyUse>>,
    pub(crate) cite_all: bool,
    /// Run that last used the entry, see [`EvalCache::start_run`].
    pub(crate) last_run: u64,
}

/// Persistent cache of lowered inline paragraphs keyed by `(SpanId, content_hash, macro_fp,
/// style)`.
#[derive(Debug, Default)]
pub(crate) struct EvalCache {
    pub(crate) entries: BTreeMap<EvalCacheKey, EvalCacheValue>,
    pub(crate) run: u64,
}

impl EvalCache {
    /// Starts an evaluation and drops the paragraphs that the last `max_age` ones didn't use, so
    /// that a long editing session doesn't keep every version of every paragraph.
    pub(crate) fn start_run(&mut self, max_age: usize) {
        self.run += 1;
        let oldest = self
            .run
            .saturating_sub(u64::try_from(max_age).unwrap_or(u64::MAX));
        self.entries.retain(|_, entry| entry.last_run >= oldest);
    }

    pub(crate) fn clear(&mut self) {
        self.entries.clear();
    }
}

/// Result of lowering a full root document (including `\input`/`\include` files).
pub(crate) struct EvalResult {
    pub(crate) config: DocumentConfig,
    pub(crate) blocks: Vec<DocBlock>,
    pub(crate) diagnostics: Vec<Diagnostic>,
    pub(crate) bib_style: BibStyle,
    pub(crate) bib_resources: Vec<BibResourceRequest>,
    pub(crate) cited_uses: Vec<CitedKeyUse>,
    pub(crate) cite_all: bool,
    pub(crate) has_bibliography: bool,
    /// Lowercased keys and labels of the document's own `\bibitem`s.
    pub(crate) bib_items: Vec<(String, String)>,
}

pub(crate) struct Counters {
    pub(crate) section: u32,
    pub(crate) subsection: u32,
    pub(crate) subsubsection: u32,
    pub(crate) equation: u32,
    pub(crate) figure: u32,
    pub(crate) table: u32,
    pub(crate) footnote: u32,
    pub(crate) last_label_num: String,
}

impl Default for Counters {
    fn default() -> Self {
        Self {
            section: 0,
            subsection: 0,
            subsubsection: 0,
            equation: 0,
            figure: 0,
            table: 0,
            footnote: 0,
            last_label_num: "1".to_owned(),
        }
    }
}

/// Evaluates the parsed root file and any included files into [`DocBlock`]s.
pub(crate) fn evaluate_document(
    root_file: FileId,
    parsed_files: &BTreeMap<FileId, ParsedFile>,
    vfs: &impl VfsRead,
    resources: &mut ResourceRegistry,
    cache: &mut EvalCache,
) -> EvalResult {
    let mut ctx = EvalCtx {
        parsed_files,
        vfs,
        resources,
        cache,
        config: DocumentConfig::default(),
        macros: MacroEnv::new(),
        counters: Counters::default(),
        blocks: Vec::new(),
        diagnostics: Vec::new(),
        bib_style: BibStyle::default(),
        bib_resources: Vec::new(),
        cited_uses: Vec::new(),
        cite_all: false,
        has_bibliography: false,
        flow: FlowState::default(),
    };

    ctx.eval_file(root_file, 0);

    EvalResult {
        config: ctx.config,
        blocks: ctx.blocks,
        diagnostics: ctx.diagnostics,
        bib_style: ctx.bib_style,
        bib_resources: ctx.bib_resources,
        cited_uses: ctx.cited_uses,
        cite_all: ctx.cite_all,
        has_bibliography: ctx.has_bibliography,
        bib_items: ctx.flow.bib_items,
    }
}

pub(crate) struct EvalCtx<'a, V: VfsRead> {
    pub(crate) parsed_files: &'a BTreeMap<FileId, ParsedFile>,
    pub(crate) vfs: &'a V,
    pub(crate) resources: &'a mut ResourceRegistry,
    pub(crate) cache: &'a mut EvalCache,
    pub(crate) config: DocumentConfig,
    pub(crate) macros: MacroEnv,
    pub(crate) counters: Counters,
    pub(crate) blocks: Vec<DocBlock>,
    pub(crate) diagnostics: Vec<Diagnostic>,
    pub(crate) bib_style: BibStyle,
    pub(crate) bib_resources: Vec<BibResourceRequest>,
    pub(crate) cited_uses: Vec<CitedKeyUse>,
    pub(crate) cite_all: bool,
    pub(crate) has_bibliography: bool,
    pub(crate) flow: FlowState,
}

impl<V: VfsRead> EvalCtx<'_, V> {
    pub(crate) fn eval_file(&mut self, file_id: FileId, depth: usize) {
        if depth > MAX_INCLUDE_DEPTH {
            self.diagnostics.push(Diagnostic::new(
                Severity::Error,
                DiagnosticCode::MacroRecursionLimit,
                SpanId::DETACHED,
                None,
                format!("\\input/\\include nesting exceeded limit ({MAX_INCLUDE_DEPTH})"),
                None,
            ));
            return;
        }
        let Some(parsed) = self.parsed_files.get(&file_id) else {
            self.diagnostics.push(Diagnostic::new(
                Severity::Warning,
                DiagnosticCode::MissingFile,
                SpanId::DETACHED,
                None,
                format!("included file {file_id} was not loaded and is missing from the output"),
                None,
            ));
            return;
        };

        // Include parser-reported syntax diagnostics for this file.
        self.diagnostics
            .extend(parsed.syntax_diagnostics.iter().cloned());

        for block in &parsed.blocks {
            self.eval_raw_block(parsed, block, depth);
        }
    }

    fn eval_raw_block(&mut self, parsed: &ParsedFile, block: &RawBlock, depth: usize) {
        let slice = parsed
            .text
            .get(block.range.start..block.range.end)
            .unwrap_or("");
        self.eval_block_slice(parsed, block, slice, depth);
    }

    /// Evaluates `block`, whose source is `slice`. The two differ inside expanded environments.
    pub(crate) fn eval_block_slice(
        &mut self,
        parsed: &ParsedFile,
        block: &RawBlock,
        slice: &str,
        depth: usize,
    ) {
        if !matches!(
            block.kind,
            RawBlockKind::Paragraph | RawBlockKind::Preamble | RawBlockKind::Environment
        ) {
            self.flush_pending(block.span_id);
        }
        match block.kind {
            RawBlockKind::Preamble => self.eval_preamble_block(parsed, block, slice),
            RawBlockKind::Command => self.eval_command_block(parsed, block, slice, depth),
            RawBlockKind::Heading => self.eval_heading_block(parsed, block, slice),
            RawBlockKind::DisplayMath => self.eval_display_math_block(parsed, block, slice),
            RawBlockKind::Environment => {
                self.eval_environment_block(parsed, block, slice, depth);
            }
            RawBlockKind::Paragraph => {
                if !block.in_document_body {
                    self.eval_preamble_text(parsed, block, slice);
                    return;
                }
                self.eval_paragraph_block(parsed, block, slice, depth);
            }
        }
    }

    fn register_bib_files(&mut self, parsed: &ParsedFile, block: &RawBlock, raw_arg: &str) {
        let loc = parsed
            .line_index
            .source_location(parsed.file_id, block.range.start)
            .ok();
        for part in raw_arg.split(',') {
            let trimmed = part.trim();
            if trimmed.is_empty() {
                continue;
            }
            let resolved = resolve_bib_file_in_vfs(self.vfs, parsed.file_id, trimmed);
            if !self
                .bib_resources
                .iter()
                .any(|r| r.raw_path == trimmed && r.resolved_file == resolved)
            {
                self.bib_resources.push(BibResourceRequest {
                    raw_path: trimmed.to_owned(),
                    resolved_file: resolved,
                    span: block.span_id,
                    location: loc,
                });
            }
        }
    }

    fn apply_bib_style(&mut self, parsed: &ParsedFile, block: &RawBlock, raw_style: &str) {
        if let Some(st) = BibStyle::from_name(raw_style) {
            self.bib_style = st;
        } else {
            let loc = parsed
                .line_index
                .source_location(parsed.file_id, block.range.start)
                .ok();
            self.diagnostics.push(Diagnostic::new(
                Severity::Warning,
                DiagnosticCode::LayoutWarning,
                block.span_id,
                loc,
                format!(
                    "unknown bibliography style `{}` (using `plain`)",
                    raw_style.trim()
                ),
                None,
            ));
        }
    }

    fn record_nocite_keys(&mut self, parsed: &ParsedFile, block: &RawBlock, raw_keys: &str) {
        let loc = parsed
            .line_index
            .source_location(parsed.file_id, block.range.start)
            .ok();
        for k in raw_keys.split(',') {
            let key = k.trim();
            if key.is_empty() {
                continue;
            }
            if key == "*" {
                self.cite_all = true;
            } else {
                self.cited_uses.push(CitedKeyUse {
                    key_lower: key.to_ascii_lowercase(),
                    raw_key: key.to_owned(),
                    span: block.span_id,
                    location: loc,
                });
            }
        }
    }

    fn eval_setlength(&mut self, in_body: bool, rest: &str) {
        let rem = rest.trim_start();
        let (target, after_target) = if rem.starts_with('{') {
            if let Some((t, r)) = extract_braced(rem) {
                (t, r)
            } else {
                return;
            }
        } else if let Some(after_bs) = rem.strip_prefix('\\') {
            let len = after_bs
                .char_indices()
                .take_while(|&(_, c)| c.is_ascii_alphabetic())
                .last()
                .map_or(0, |(i, c)| i + c.len_utf8());
            (
                format!("\\{}", &after_bs[..len]),
                after_bs.get(len..).unwrap_or(""),
            )
        } else {
            return;
        };
        let (_, val_opt) = parse_opt_and_braced(after_target);
        let Some(val) = val_opt else {
            return;
        };
        if target.trim() == "\\columnsep"
            && let Some(pt) = parse_dimension_pt_with_em(&val, self.config.base_font_size_pt)
        {
            let clamped = pt.max(0.0);
            if in_body {
                self.blocks.push(DocBlock::SetColumnSep(clamped));
            } else {
                self.config.column_sep = clamped;
            }
        }
    }

    pub(crate) fn eval_preamble_block(
        &mut self,
        parsed: &ParsedFile,
        block: &RawBlock,
        slice: &str,
    ) {
        let trimmed = slice.trim();
        if let Some(rest) = trimmed.strip_prefix("\\documentclass") {
            let (opts, arg) = parse_opt_and_braced(rest);
            if let Some(cls) = arg {
                let class = cls.trim();
                self.config.is_report = class == "report" || class == "book";
                if !KNOWN_CLASSES.contains(&class) {
                    self.warn(
                        parsed,
                        block,
                        block.range.start,
                        DiagnosticCode::Unsupported,
                        format!(
                            "document class `{class}` is not supported; using the `article` layout"
                        ),
                    );
                }
            }
            if let Some(o) = opts {
                for opt in o.split(',') {
                    let opt = opt.trim();
                    match opt {
                        "10pt" => self.config.base_font_size_pt = 10.0,
                        "11pt" => self.config.base_font_size_pt = 11.0,
                        "12pt" => self.config.base_font_size_pt = 12.0,
                        "a4paper" => self.config.page_size = Size::A4,
                        "letterpaper" => self.config.page_size = Size::US_LETTER,
                        "twocolumn" => self.config.two_column = true,
                        "onecolumn" => self.config.two_column = false,
                        _ => {}
                    }
                }
            }
        } else if let Some(rest) = trimmed
            .strip_prefix("\\usepackage")
            .or_else(|| trimmed.strip_prefix("\\RequirePackage"))
        {
            let (opts, arg) = parse_opt_and_braced(rest);
            if let Some(pkgs) = arg {
                for pkg in pkgs.split(',') {
                    let pkg = pkg.trim();
                    if pkg.is_empty() {
                        continue;
                    }
                    if pkg == "geometry"
                        && let Some(o) = opts.as_deref()
                    {
                        apply_geometry_options(&mut self.config, o);
                    }
                    if matches!(pkg, "amsthm" | "ntheorem" | "thmtools") {
                        self.flow.theorem_heads_end_with_period = true;
                    }
                    if pkg == "balance" {
                        self.config.balance_columns = true;
                    }
                    if !KNOWN_PACKAGES.contains(&pkg) {
                        let loc = parsed
                            .line_index
                            .source_location(parsed.file_id, block.range.start)
                            .ok();
                        self.diagnostics.push(Diagnostic::new(
                            Severity::Warning,
                            DiagnosticCode::UnknownPackage,
                            block.span_id,
                            loc,
                            format!("unknown package `{pkg}` ignored by pure-Rust backend"),
                            None,
                        ));
                    }
                }
            }
        } else if let Some(rest) = trimmed.strip_prefix("\\geometry") {
            let (_, arg) = parse_opt_and_braced(rest);
            if let Some(o) = arg {
                apply_geometry_options(&mut self.config, &o);
            }
        } else if let Some(rest) = trimmed.strip_prefix("\\setlength") {
            self.eval_setlength(block.in_document_body, rest);
        } else if let Some(rest) = trimmed.strip_prefix("\\columnsep") {
            let val = rest.trim_start().strip_prefix('=').unwrap_or(rest).trim();
            if let Some(pt) = parse_dimension_pt_with_em(val, self.config.base_font_size_pt) {
                let clamped = pt.max(0.0);
                if block.in_document_body {
                    self.blocks.push(DocBlock::SetColumnSep(clamped));
                } else {
                    self.config.column_sep = clamped;
                }
            }
        } else if trimmed.starts_with("\\twocolumn") {
            if !block.in_document_body {
                self.config.two_column = true;
            }
        } else if trimmed.starts_with("\\onecolumn") {
            if !block.in_document_body {
                self.config.two_column = false;
            }
        } else if let Some(rest) = trimmed.strip_prefix("\\bibliographystyle") {
            let (_, arg) = parse_opt_and_braced(rest);
            if let Some(s) = arg {
                self.apply_bib_style(parsed, block, &s);
            }
        } else if let Some(rest) = trimmed.strip_prefix("\\addbibresource") {
            let (_, arg) = parse_opt_and_braced(rest);
            if let Some(path) = arg {
                self.register_bib_files(parsed, block, &path);
            }
        } else if let Some(rest) = trimmed.strip_prefix("\\bibliography") {
            let (_, arg) = parse_opt_and_braced(rest);
            if let Some(paths) = arg {
                self.register_bib_files(parsed, block, &paths);
            }
        } else if let Some(rest) = trimmed.strip_prefix("\\nocite") {
            let (_, arg) = parse_opt_and_braced(rest);
            if let Some(keys) = arg {
                self.record_nocite_keys(parsed, block, &keys);
            }
        } else if let Some(rest) = trimmed.strip_prefix("\\title") {
            let (_, arg) = parse_opt_and_braced(rest);
            if let Some(t) = arg {
                self.config.title = t;
            }
        } else if let Some(rest) = trimmed.strip_prefix("\\author") {
            let (_, arg) = parse_opt_and_braced(rest);
            if let Some(a) = arg {
                self.config.author = a
                    .split("\\and")
                    .map(str::trim)
                    .collect::<Vec<_>>()
                    .join(", ");
            }
        } else if let Some(rest) = trimmed.strip_prefix("\\date") {
            let (_, arg) = parse_opt_and_braced(rest);
            if let Some(d) = arg {
                self.config.date = if d.trim() == "\\today" {
                    // Deterministic placeholder (never read wall-clock time in core crates!).
                    "2026".to_owned()
                } else {
                    d
                };
            }
        } else if let Some((definition, _)) = parse_definition(trimmed, &self.macros) {
            self.apply_definition(parsed, block, block.range.start, definition);
        } else if !trimmed.starts_with("\\definecolor") {
            self.warn_ignored_definition(parsed, block, block.range.start, trimmed);
        }
    }

    fn eval_command_block(
        &mut self,
        parsed: &ParsedFile,
        block: &RawBlock,
        slice: &str,
        depth: usize,
    ) {
        let trimmed = slice.trim();
        if trimmed.starts_with("\\maketitle") {
            let [title, author, date] = [
                self.config.title.clone(),
                self.config.author.clone(),
                self.config.date.clone(),
            ]
            .map(|source| self.plain_text(parsed, block, &source));
            let content_hash = hash_of(&(&title, &author, &date));
            self.blocks.push(DocBlock::TitleBlock {
                title,
                author,
                date,
                span_id: block.span_id,
                content_hash,
            });
        } else if trimmed.starts_with("\\tableofcontents") {
            self.blocks.push(DocBlock::Toc {
                span_id: block.span_id,
            });
        } else if let Some(rest) = trimmed.strip_prefix("\\twocolumn") {
            let (opt, _) = parse_opt_and_braced(rest);
            if !block.in_document_body {
                self.config.two_column = true;
            } else {
                let header = opt.and_then(|hdr| {
                    let t = hdr.trim();
                    if t.is_empty() {
                        return None;
                    }
                    let style = TextStyle::body(self.config.base_font_size_pt);
                    let mut atoms = Vec::new();
                    let mut labels = Vec::new();
                    self.lower_inline_text(
                        parsed,
                        block,
                        t,
                        block.range.start,
                        style,
                        &mut atoms,
                        &mut labels,
                        0,
                    );
                    Some(HashedParagraph::new(block.span_id, atoms, labels))
                });
                self.blocks.push(DocBlock::SetColumns {
                    two_column: true,
                    header,
                });
            }
        } else if trimmed.starts_with("\\onecolumn") {
            if !block.in_document_body {
                self.config.two_column = false;
            } else {
                self.blocks.push(DocBlock::SetColumns {
                    two_column: false,
                    header: None,
                });
            }
        } else if trimmed.starts_with("\\balance") {
            self.config.balance_columns = true;
            if block.in_document_body {
                self.blocks.push(DocBlock::Balance);
            }
        } else if let Some(rest) = trimmed.strip_prefix("\\setlength") {
            self.eval_setlength(block.in_document_body, rest);
        } else if let Some(rest) = trimmed.strip_prefix("\\bibliographystyle") {
            let (_, arg) = parse_opt_and_braced(rest);
            if let Some(s) = arg {
                self.apply_bib_style(parsed, block, &s);
            }
        } else if let Some(rest) = trimmed.strip_prefix("\\addbibresource") {
            let (_, arg) = parse_opt_and_braced(rest);
            if let Some(path) = arg {
                self.register_bib_files(parsed, block, &path);
            }
        } else if let Some(rest) = trimmed.strip_prefix("\\bibliography") {
            let (_, arg) = parse_opt_and_braced(rest);
            if let Some(paths) = arg {
                self.register_bib_files(parsed, block, &paths);
            }
            self.has_bibliography = true;
            self.blocks.push(DocBlock::Bibliography {
                title: "References".to_owned(),
                span_id: block.span_id,
                entries: Arc::new(Vec::new()),
            });
        } else if let Some(rest) = trimmed.strip_prefix("\\printbibliography") {
            let (opts, _) = parse_opt_and_braced(rest);
            let title = opts
                .as_deref()
                .and_then(extract_bib_title_option)
                .unwrap_or_else(|| "References".to_owned());
            self.has_bibliography = true;
            self.blocks.push(DocBlock::Bibliography {
                title,
                span_id: block.span_id,
                entries: Arc::new(Vec::new()),
            });
        } else if trimmed.starts_with("\\clearpage") {
            self.blocks.push(DocBlock::PageBreak { clear_floats: true });
        } else if trimmed.starts_with("\\newpage") || trimmed.starts_with("\\pagebreak") {
            self.blocks.push(DocBlock::PageBreak {
                clear_floats: false,
            });
        } else if let Some(rest) = trimmed
            .strip_prefix("\\input")
            .or_else(|| trimmed.strip_prefix("\\include"))
        {
            let (_, arg) = parse_opt_and_braced(rest);
            if let Some(target_path) = arg {
                if let Some(fid) = resolve_tex_file_in_vfs(self.vfs, parsed.file_id, &target_path) {
                    self.eval_file(fid, depth + 1);
                } else {
                    let loc = parsed
                        .line_index
                        .source_location(parsed.file_id, block.range.start)
                        .ok();
                    self.diagnostics.push(Diagnostic::new(
                        Severity::Error,
                        DiagnosticCode::MissingFile,
                        block.span_id,
                        loc,
                        format!("included file `{target_path}` not found in VFS"),
                        None,
                    ));
                }
            }
        }
    }

    fn eval_heading_block(&mut self, parsed: &ParsedFile, block: &RawBlock, slice: &str) {
        let trimmed = slice.trim();
        let (level, starred, rest) = if let Some(r) = trimmed.strip_prefix("\\subsubsection*") {
            (3u8, true, r)
        } else if let Some(r) = trimmed.strip_prefix("\\subsubsection") {
            (3u8, false, r)
        } else if let Some(r) = trimmed.strip_prefix("\\subsection*") {
            (2u8, true, r)
        } else if let Some(r) = trimmed.strip_prefix("\\subsection") {
            (2u8, false, r)
        } else if let Some(r) = trimmed.strip_prefix("\\section*") {
            (1u8, true, r)
        } else if let Some(r) = trimmed.strip_prefix("\\section") {
            (1u8, false, r)
        } else if let Some(r) = trimmed.strip_prefix("\\chapter*") {
            self.warn(
                parsed,
                block,
                block.range.start,
                DiagnosticCode::Unsupported,
                "`\\chapter*` does not start a new page in the built-in backend".to_owned(),
            );
            (1u8, true, r)
        } else if let Some(r) = trimmed.strip_prefix("\\chapter") {
            self.warn(
                parsed,
                block,
                block.range.start,
                DiagnosticCode::Unsupported,
                "`\\chapter` is numbered with `\\section` and does not start a new page in the built-in backend".to_owned(),
            );
            (1u8, false, r)
        } else {
            (1u8, false, trimmed)
        };

        let (_, title_arg) = parse_opt_and_braced(rest);
        let raw_title = title_arg.unwrap_or_else(|| rest.to_owned());

        let number = if starred {
            String::new()
        } else {
            match level {
                1 => {
                    self.counters.section += 1;
                    self.counters.subsection = 0;
                    self.counters.subsubsection = 0;
                    format!("{}", self.counters.section)
                }
                2 => {
                    self.counters.subsection += 1;
                    self.counters.subsubsection = 0;
                    format!("{}.{}", self.counters.section, self.counters.subsection)
                }
                _ => {
                    self.counters.subsubsection += 1;
                    format!(
                        "{}.{}.{}",
                        self.counters.section,
                        self.counters.subsection,
                        self.counters.subsubsection
                    )
                }
            }
        };
        if !number.is_empty() {
            self.counters.last_label_num = number.clone();
        }

        let heading_pt = match level {
            1 => self.config.base_font_size_pt * 1.45,
            2 => self.config.base_font_size_pt * 1.22,
            _ => self.config.base_font_size_pt * 1.08,
        };
        let mut style = TextStyle::body(heading_pt);
        style.bold = true;

        let mut atoms = Vec::new();
        let mut labels = Vec::new();
        if !number.is_empty() {
            atoms.push(InlineAtom::Text {
                text: format!("{number}  "),
                style,
                span: block.span_id,
            });
        }
        let title_offset = slice
            .find('{')
            .map_or(block.range.start, |p| block.range.start + p + 1);
        self.lower_inline_text(
            parsed,
            block,
            &raw_title,
            title_offset,
            style,
            &mut atoms,
            &mut labels,
            0,
        );

        let plain_title = extract_plain_text(&atoms)
            .strip_prefix(&format!("{number}  "))
            .map(str::to_owned)
            .unwrap_or_else(|| extract_plain_text(&atoms));

        self.blocks.push(DocBlock::Heading {
            level,
            number,
            plain_title,
            para: HashedParagraph::new(block.span_id, atoms, labels),
        });
    }

    pub(crate) fn eval_display_math_block(
        &mut self,
        parsed: &ParsedFile,
        block: &RawBlock,
        slice: &str,
    ) {
        let lead_ws = slice.len() - slice.trim_start().len();
        let trimmed = slice.trim();
        let trimmed_abs = block.range.start + lead_ws;

        let (kind, numbered_env, body_start, body_end) = classify_display_math_slice(trimmed);
        let raw_body = trimmed.get(body_start..body_end).unwrap_or("");
        let body_abs_start = trimmed_abs + body_start;

        let math = self.macros.expand_math(raw_body);
        self.report_runaway_macro(parsed, block, body_abs_start, &math);

        let mut rows_out: Vec<DisplayMathRow> = Vec::new();
        let mut labels = Vec::new();

        let raw_rows: Vec<(usize, &str)> = match kind {
            DisplayMathKind::Align | DisplayMathKind::Gather => {
                let split = crate::math::split_top_level_rows(&math.text);
                if split.len() > 1 {
                    split.into_iter().filter(|(_, s)| !s.is_empty()).collect()
                } else {
                    split
                }
            }
            DisplayMathKind::Equation => {
                let lead = math.text.len() - math.text.trim_start().len();
                vec![(lead, math.text.trim())]
            }
        };

        if numbered_env && raw_rows.len() > 1 && trimmed.starts_with("\\begin{multline}") {
            self.warn(
                parsed,
                block,
                trimmed_abs,
                DiagnosticCode::Unsupported,
                "environment `multline` is numbered on every row instead of only the last"
                    .to_owned(),
            );
        }

        for (rel_off, row_str) in raw_rows {
            let row_abs_start = body_abs_start + math.to_source(rel_off);
            let row_abs_end = body_abs_start + math.to_source(rel_off + row_str.len());
            let row_span = block.span_for_offset(row_abs_start);
            let has_nonumber = has_top_level_nonumber(row_str);

            let eq_num = if numbered_env && !has_nonumber {
                let s = self.next_equation_number();
                self.counters.last_label_num = s.clone();
                Some(s)
            } else {
                None
            };

            for key in extract_labels_in_str(row_str) {
                labels.push(LabelDef {
                    key,
                    section_num: self.counters.last_label_num.clone(),
                });
            }

            self.collect_math_diags(parsed, block, row_str, |offset| {
                body_abs_start + math.to_source(rel_off + offset)
            });

            let row_line_spans: Vec<(usize, SpanId)> = block
                .line_spans
                .iter()
                .filter_map(|&(range, sid)| {
                    if range.end >= row_abs_start && range.start <= row_abs_end {
                        let start = math.to_expanded(range.start.saturating_sub(body_abs_start));
                        Some((start.saturating_sub(rel_off), sid))
                    } else {
                        None
                    }
                })
                .collect();

            rows_out.push(DisplayMathRow {
                latex: row_str.to_owned(),
                eq_num,
                span_id: row_span,
                line_spans: row_line_spans,
            });
        }

        if rows_out.is_empty() {
            rows_out.push(DisplayMathRow {
                latex: String::new(),
                eq_num: None,
                span_id: block.span_id,
                line_spans: Vec::new(),
            });
        }

        let mut h = blake3::Hasher::new();
        h.update(&block.content_hash);
        h.update(&[match kind {
            DisplayMathKind::Equation => 0,
            DisplayMathKind::Align => 1,
            DisplayMathKind::Gather => 2,
        }]);
        for row in &rows_out {
            h.update(row.latex.as_bytes());
            h.update(&[0]);
            if let Some(eq) = &row.eq_num {
                h.update(&[1]);
                h.update(eq.as_bytes());
            } else {
                h.update(&[0]);
            }
            h.update(&row.span_id.into_raw().to_le_bytes());
            for &(off, sid) in &row.line_spans {
                h.update(&off.to_le_bytes());
                h.update(&sid.into_raw().to_le_bytes());
            }
        }
        let content_hash = *h.finalize().as_bytes();

        self.blocks.push(DocBlock::DisplayMath {
            kind,
            alt_latex: raw_body.trim().to_owned(),
            rows: Arc::new(rows_out),
            span_id: block.span_id,
            content_hash,
            labels,
        });
    }

    pub(crate) fn collect_math_diags(
        &mut self,
        parsed: &ParsedFile,
        block: &RawBlock,
        latex: &str,
        absolute_offset: impl Fn(usize) -> usize,
    ) {
        let (_, math_diags) = crate::math::parse_math_with_diags(latex);
        for d in math_diags {
            let abs_off = absolute_offset(d.offset);
            let span = block.span_for_offset(abs_off);
            let loc = parsed
                .line_index
                .source_location(parsed.file_id, abs_off)
                .ok();
            let dup = self.diagnostics.iter().any(|existing| {
                existing.code == d.code
                    && existing.span == span
                    && existing.location == loc
                    && existing.message == d.message
            });
            if !dup {
                let (severity, suggestion) = if d.code == DiagnosticCode::UnknownCommand {
                    let name = d.message.split('`').nth(1).unwrap_or("");
                    (Severity::Warning, suggest_command(name))
                } else if d.code == DiagnosticCode::Unsupported {
                    (Severity::Warning, None)
                } else {
                    (Severity::Error, None)
                };
                self.diagnostics.push(Diagnostic::new(
                    severity, d.code, span, loc, d.message, suggestion,
                ));
            }
        }
    }

    pub(crate) fn eval_abstract(
        &mut self,
        parsed: &ParsedFile,
        block: &RawBlock,
        body: &str,
        body_offset: usize,
    ) {
        let title_pt = self.config.base_font_size_pt * 1.05;
        let mut title_style = TextStyle::body(title_pt);
        title_style.bold = true;
        let title_atoms = vec![InlineAtom::Text {
            text: "Abstract".to_owned(),
            style: title_style,
            span: block.span_id,
        }];
        let title_para = HashedParagraph::new(block.span_id, title_atoms, Vec::new());

        let body_style = TextStyle::body(self.config.base_font_size_pt * 0.96);
        let mut body_atoms = Vec::new();
        let mut body_labels = Vec::new();
        self.lower_inline_text(
            parsed,
            block,
            body.trim(),
            body_offset,
            body_style,
            &mut body_atoms,
            &mut body_labels,
            0,
        );
        let body_para = HashedParagraph::new(block.span_id, body_atoms, body_labels);
        self.blocks.push(DocBlock::Abstract {
            title_para,
            body_para,
        });
    }

    pub(crate) fn parse_tabular_data(
        &mut self,
        parsed: &ParsedFile,
        block: &RawBlock,
        body: &str,
        body_offset: usize,
    ) -> TabularData {
        let trimmed = body.trim_start();
        let (col_spec_str, content) = if trimmed.starts_with('{') {
            if let Some((spec, rest)) = extract_braced(trimmed) {
                (spec, rest)
            } else {
                ("lll".to_owned(), trimmed)
            }
        } else {
            ("lll".to_owned(), trimmed)
        };

        let mut unknown_specs = Vec::new();
        let (col_specs, vrules) = parse_tabular_col_specs_reporting(
            &col_spec_str,
            self.config.base_font_size_pt,
            &mut unknown_specs,
        );
        for ch in unknown_specs {
            self.warn(
                parsed,
                block,
                body_offset,
                DiagnosticCode::Unsupported,
                format!(
                    "column specifier `{ch}` in tabular is not supported by the built-in backend"
                ),
            );
        }
        let style = TextStyle::body(self.config.base_font_size_pt * 0.94);
        let mut rows = Vec::new();

        for raw_row in split_top_level_table_rows(content) {
            let mut r = skip_ws_and_comments_slice(raw_row).trim_end();
            loop {
                r = skip_ws_and_comments_slice(r);
                if let Some((rule, rest)) = strip_leading_table_rule(r) {
                    rows.push(TableRow::Rule(rule));
                    r = rest;
                } else {
                    break;
                }
            }

            let mut trailing_rules = Vec::new();
            loop {
                r = r.trim_end();
                if let Some((rule, rest)) = strip_trailing_table_rule(r) {
                    trailing_rules.push(rule);
                    r = rest;
                } else {
                    break;
                }
            }

            let r_trimmed = r.trim();
            if !r_trimmed.is_empty() {
                let mut cells = Vec::new();
                for cell_src in split_top_level_table_cells(r_trimmed) {
                    let cell_t = cell_src.trim();
                    let cell_offset = body_offset + offset_in(body, cell_t);
                    self.warn_table_row_break_macros(parsed, block, cell_t, cell_offset);
                    let cell =
                        if let Some((span_cols, spec_str, inner_src)) = parse_multicolumn(cell_t) {
                            let (mc_cols, mc_vrules) =
                                parse_tabular_col_specs(&spec_str, self.config.base_font_size_pt);
                            let override_align = mc_cols.first().copied();
                            let left_vrule = mc_vrules.first().copied();
                            let right_vrule = mc_vrules.get(1).copied();
                            let mut atoms = Vec::new();
                            let mut labels = Vec::new();
                            self.lower_inline_text(
                                parsed,
                                block,
                                inner_src.trim(),
                                cell_offset + cell_t.find(inner_src.trim()).unwrap_or(0),
                                style,
                                &mut atoms,
                                &mut labels,
                                0,
                            );
                            TableCell {
                                span_cols: span_cols.max(1),
                                override_align,
                                left_vrule,
                                right_vrule,
                                atoms,
                            }
                        } else {
                            let mut atoms = Vec::new();
                            let mut labels = Vec::new();
                            self.lower_inline_text(
                                parsed,
                                block,
                                cell_t,
                                cell_offset,
                                style,
                                &mut atoms,
                                &mut labels,
                                0,
                            );
                            TableCell {
                                span_cols: 1,
                                override_align: None,
                                left_vrule: None,
                                right_vrule: None,
                                atoms,
                            }
                        };
                    cells.push(cell);
                }
                rows.push(TableRow::Cells(cells));
            }
            for rule in trailing_rules.into_iter().rev() {
                rows.push(TableRow::Rule(rule));
            }
        }

        let content_hash = hash_of(&(&col_specs, &vrules, &rows));

        TabularData {
            col_specs,
            vrules,
            rows: Arc::new(rows),
            span_id: block.span_id,
            content_hash,
        }
    }

    /// Warns when a table cell invokes a user macro whose body contains `\\` (since table rows
    /// are split before macro expansion).
    fn warn_table_row_break_macros(
        &mut self,
        parsed: &ParsedFile,
        block: &RawBlock,
        cell_src: &str,
        cell_offset: usize,
    ) {
        let mut pos = 0usize;
        while let Some(rest) = cell_src.get(pos..).filter(|r| !r.is_empty()) {
            let step = rest.find(['\\', '%']).unwrap_or(rest.len());
            if step > 0 {
                pos += step;
                continue;
            }
            if rest.starts_with('%') {
                pos += rest.find('\n').map_or(rest.len(), |n| n + 1);
                continue;
            }
            let after = &rest[1..];
            let name = control_word(after);
            if name.is_empty() {
                pos += 1 + after.chars().next().map_or(0, char::len_utf8);
                continue;
            }
            if let Some(def) = self.macros.get(name)
                && def.body.contains("\\\\")
            {
                self.warn(
                    parsed,
                    block,
                    cell_offset + pos,
                    DiagnosticCode::Unsupported,
                    format!(
                        "macro `\\{name}` expands to `\\\\` inside a table, which does not start a new row in the built-in backend"
                    ),
                );
            }
            pos += 1 + name.len();
        }
    }

    pub(crate) fn eval_figure(
        &mut self,
        parsed: &ParsedFile,
        block: &RawBlock,
        body: &str,
        body_offset: usize,
        starred: bool,
        placement: FloatPlacement,
    ) {
        self.counters.figure += 1;
        let fig_num = format!("{}", self.counters.figure);
        self.counters.last_label_num = fig_num.clone();

        let mut image: Option<ResolvedFigureImage> = None;
        let mut caption_text: Option<(String, usize)> = None;
        let mut labels = Vec::new();

        if let Some(pos) = find_command_uncommented(body, "\\includegraphics") {
            let after = &body[pos + "\\includegraphics".len()..];
            let (opts, arg) = parse_opt_and_braced(after);
            if let Some(img_path) = arg {
                if let Some((_fid, fmt, w_px, h_px, hash)) =
                    resolve_image_in_vfs(self.vfs, parsed.file_id, &img_path)
                {
                    if let Some(image_id) =
                        register_resolved_image(self.resources, fmt, w_px, h_px, hash)
                    {
                        let (width_frac_bp, width_is_textwidth, explicit_width_dp) =
                            opts.as_deref().map_or((None, false, None), |o| {
                                parse_graphics_width(
                                    &split_alt_option(o).0,
                                    self.config.base_font_size_pt,
                                )
                            });
                        let alt_text = opts
                            .as_deref()
                            .and_then(|o| split_alt_option(o).1)
                            .or_else(|| extract_alt_command(body))
                            .unwrap_or(img_path);
                        image = Some(ResolvedFigureImage {
                            image_id,
                            format: fmt,
                            intrinsic_w_px: w_px,
                            intrinsic_h_px: h_px,
                            width_frac_bp,
                            width_is_textwidth,
                            explicit_width_dp,
                            alt_text,
                        });
                    }
                } else {
                    let loc = parsed
                        .line_index
                        .source_location(parsed.file_id, body_offset + pos)
                        .ok();
                    self.diagnostics.push(Diagnostic::new(
                        Severity::Warning,
                        DiagnosticCode::MissingImage,
                        block.span_for_offset(body_offset + pos),
                        loc,
                        format!("image `{img_path}` not found or unsupported format"),
                        None,
                    ));
                }
            }
        }

        if let Some(pos) = find_nth_command_uncommented(body, "\\includegraphics", 1) {
            self.warn(
                parsed,
                block,
                body_offset + pos,
                DiagnosticCode::Unsupported,
                "only the first image of a figure is drawn".to_owned(),
            );
        }

        if let Some(pos) = find_command_uncommented(body, "\\caption") {
            let after = &body[pos + "\\caption".len()..];
            let (_, arg) = parse_opt_and_braced(after);
            caption_text = arg.map(|cap| {
                let offset = body_offset + offset_in(body, after) + after.find(&cap).unwrap_or(0);
                (cap, offset)
            });
        }

        for key in extract_labels_in_str(body) {
            labels.push(LabelDef {
                key,
                section_num: fig_num.clone(),
            });
        }

        // Extract optional inner tabular if present inside figure.
        let tabular = find_tabular(body).map(|(_, tab_body)| {
            let offset = body_offset + offset_in(body, tab_body);
            self.parse_tabular_data(parsed, block, tab_body, offset)
        });

        // Lower any remaining inline body (e.g. `\rule{...}{...}` or placeholder text) when no image/tabular.
        let body_para = if image.is_none() && tabular.is_none() {
            let cleaned = strip_float_control_commands(body);
            let trimmed = cleaned.trim();
            if trimmed.is_empty() {
                None
            } else {
                let style = TextStyle::body(self.config.base_font_size_pt);
                let mut atoms = Vec::new();
                let mut body_labels = Vec::new();
                self.lower_inline_text(
                    parsed,
                    block,
                    trimmed,
                    body_offset,
                    style,
                    &mut atoms,
                    &mut body_labels,
                    0,
                );
                if atoms.is_empty() {
                    None
                } else {
                    Some(HashedParagraph::new(block.span_id, atoms, body_labels))
                }
            }
        } else {
            None
        };

        let caption = caption_text.map(|(cap, cap_offset)| {
            let style = TextStyle::body(self.config.base_font_size_pt * 0.92);
            let mut atoms = Vec::new();
            let mut cap_labels = Vec::new();
            atoms.push(InlineAtom::Text {
                text: format!("Figure {fig_num}: "),
                style: TextStyle {
                    bold: true,
                    ..style
                },
                span: block.span_id,
            });
            self.lower_inline_text(
                parsed,
                block,
                &cap,
                cap_offset,
                style,
                &mut atoms,
                &mut cap_labels,
                0,
            );
            HashedParagraph::new(block.span_id, atoms, cap_labels)
        });

        let loc = parsed
            .line_index
            .source_location(parsed.file_id, block.range.start)
            .ok();

        self.blocks.push(DocBlock::Float(Box::new(FloatBlock {
            kind: FloatKind::Figure,
            starred,
            placement,
            image,
            tabular,
            body_para,
            caption,
            caption_above: false,
            span_id: block.span_id,
            location: loc,
            content_hash: block.content_hash,
            labels,
        })));
    }

    pub(crate) fn eval_table_float(
        &mut self,
        parsed: &ParsedFile,
        block: &RawBlock,
        body: &str,
        body_offset: usize,
        starred: bool,
        placement: FloatPlacement,
    ) {
        self.counters.table += 1;
        let tab_num = format!("{}", self.counters.table);
        self.counters.last_label_num = tab_num.clone();

        let cap_pos = find_command_uncommented(body, "\\caption");
        let caption_text = cap_pos.and_then(|pos| {
            let after = &body[pos + "\\caption".len()..];
            let (_, arg) = parse_opt_and_braced(after);
            arg.map(|cap| {
                let offset = body_offset + offset_in(body, after) + after.find(&cap).unwrap_or(0);
                (cap, offset)
            })
        });

        let mut labels = Vec::new();
        for key in extract_labels_in_str(body) {
            labels.push(LabelDef {
                key,
                section_num: tab_num.clone(),
            });
        }

        let found = find_tabular(body);
        let tab_pos = found.map(|(pos, _)| pos);
        let tabular = found.map(|(_, tab_body)| {
            let offset = body_offset + offset_in(body, tab_body);
            self.parse_tabular_data(parsed, block, tab_body, offset)
        });

        let caption_above = match (cap_pos, tab_pos) {
            (Some(cp), Some(tp)) => cp < tp,
            _ => true,
        };

        let body_para = if tabular.is_none() {
            let cleaned = strip_float_control_commands(body);
            let trimmed = cleaned.trim();
            if trimmed.is_empty() {
                None
            } else {
                let style = TextStyle::body(self.config.base_font_size_pt);
                let mut atoms = Vec::new();
                let mut body_labels = Vec::new();
                self.lower_inline_text(
                    parsed,
                    block,
                    trimmed,
                    body_offset,
                    style,
                    &mut atoms,
                    &mut body_labels,
                    0,
                );
                if atoms.is_empty() {
                    None
                } else {
                    Some(HashedParagraph::new(block.span_id, atoms, body_labels))
                }
            }
        } else {
            None
        };

        let caption = caption_text.map(|(cap, cap_offset)| {
            let style = TextStyle::body(self.config.base_font_size_pt * 0.92);
            let mut atoms = Vec::new();
            let mut cap_labels = Vec::new();
            atoms.push(InlineAtom::Text {
                text: format!("Table {tab_num}: "),
                style: TextStyle {
                    bold: true,
                    ..style
                },
                span: block.span_id,
            });
            self.lower_inline_text(
                parsed,
                block,
                &cap,
                cap_offset,
                style,
                &mut atoms,
                &mut cap_labels,
                0,
            );
            HashedParagraph::new(block.span_id, atoms, cap_labels)
        });

        let loc = parsed
            .line_index
            .source_location(parsed.file_id, block.range.start)
            .ok();

        self.blocks.push(DocBlock::Float(Box::new(FloatBlock {
            kind: FloatKind::Table,
            starred,
            placement,
            image: None,
            tabular,
            body_para,
            caption,
            caption_above,
            span_id: block.span_id,
            location: loc,
            content_hash: block.content_hash,
            labels,
        })));
    }

    /// Lowers inline LaTeX to atoms and returns the text style in effect at its end.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn lower_inline_text(
        &mut self,
        parsed: &ParsedFile,
        block: &RawBlock,
        src: &str,
        base_offset: usize,
        initial_style: TextStyle,
        atoms: &mut Vec<InlineAtom>,
        labels: &mut Vec<LabelDef>,
        macro_depth: usize,
    ) -> TextStyle {
        let mut style_stack: Vec<TextStyle> = vec![initial_style];
        let mut cur_style = initial_style;
        let mut pos = 0usize;
        let mut text_buf = String::new();
        let mut buf_span = block.span_for_offset(base_offset);

        let flush = flush_text;

        while pos < src.len() {
            let Some(rest) = src.get(pos..) else {
                break;
            };
            let Some(ch) = rest.chars().next() else {
                break;
            };
            let abs_off = base_offset + pos;

            match ch {
                '%' => {
                    // Line comment: skip until newline.
                    if let Some(nl) = rest.find('\n') {
                        pos += nl + 1;
                    } else {
                        break;
                    }
                }
                '\n' => {
                    // Flush at newline boundaries so each line carries its exact child SpanId!
                    if !text_buf.is_empty() {
                        if !text_buf.ends_with(' ') {
                            text_buf.push(' ');
                        }
                        flush(&mut text_buf, buf_span, cur_style, atoms);
                    }
                    pos += 1;
                    buf_span = block.span_for_offset(base_offset + pos);
                }
                '\r' => {
                    pos += 1;
                }
                '$' => {
                    flush(&mut text_buf, buf_span, cur_style, atoms);
                    let math_span = block.span_for_offset(abs_off);
                    let width = if rest.starts_with("$$") { 2 } else { 1 };
                    let after = &rest[width..];
                    let end = if width == 2 {
                        after.find("$$")
                    } else {
                        find_unescaped_char(after, '$')
                    };
                    let inner = &after[..end.unwrap_or(after.len())];
                    let atom =
                        self.math_atom(parsed, block, inner, abs_off + width, cur_style, math_span);
                    atoms.push(atom);
                    pos = end.map_or(src.len(), |end| pos + width + end + width);
                    buf_span = block.span_for_offset(base_offset + pos);
                }
                '{' => {
                    flush(&mut text_buf, buf_span, cur_style, atoms);
                    style_stack.push(cur_style);
                    pos += 1;
                    buf_span = block.span_for_offset(base_offset + pos);
                }
                '}' => {
                    flush(&mut text_buf, buf_span, cur_style, atoms);
                    if style_stack.len() > 1 {
                        cur_style = style_stack.pop().unwrap_or(initial_style);
                    }
                    pos += 1;
                    buf_span = block.span_for_offset(base_offset + pos);
                }
                '~' => {
                    text_buf.push('\u{00A0}');
                    pos += 1;
                }
                '\'' | '`' | '-' if !cur_style.mono && ligature(rest).is_some() => {
                    if text_buf.is_empty() {
                        buf_span = block.span_for_offset(abs_off);
                    }
                    let (drawn, len) = ligature(rest).unwrap_or(("", 1));
                    text_buf.push_str(drawn);
                    pos += len;
                }
                '\\' => {
                    if let Some((text, len)) =
                        decode_escape(rest, |name| self.macros.get(name).is_some())
                    {
                        if text_buf.is_empty() {
                            buf_span = block.span_for_offset(abs_off);
                        }
                        text_buf.push_str(&text);
                        pos += len;
                        continue;
                    }
                    flush(&mut text_buf, buf_span, cur_style, atoms);
                    let cmd_span = block.span_for_offset(abs_off);
                    let after_bs = &rest[1..];
                    let Some(first) = after_bs.chars().next() else {
                        pos += 1;
                        continue;
                    };

                    // Escaped single characters & inline math \( ... \).
                    if first == '(' {
                        let inner_start = &after_bs[1..];
                        if let Some(end) = inner_start.find("\\)") {
                            let atom = self.math_atom(
                                parsed,
                                block,
                                &inner_start[..end],
                                abs_off + 2,
                                cur_style,
                                cmd_span,
                            );
                            atoms.push(atom);
                            pos += 2 + end + 2;
                        } else {
                            pos += 2;
                        }
                        buf_span = block.span_for_offset(base_offset + pos);
                        continue;
                    }
                    if first == '\\' {
                        atoms.push(InlineAtom::LineBreak);
                        pos += 2 + line_break_options_len(&after_bs[1..]);
                        pos += leading_space_len(src.get(pos..).unwrap_or(""));
                        buf_span = block.span_for_offset(base_offset + pos);
                        continue;
                    }
                    if !first.is_ascii_alphabetic() {
                        pos += 1 + first.len_utf8();
                        continue;
                    }

                    let mut cmd = control_word(after_bs);
                    let cmd_len = cmd.len();
                    let mut definition = self.macros.get(cmd).cloned();
                    // `\let\name\bfseries`: carry on as if the original command were written.
                    let primitive = definition.take_if(|def| def.primitive).map(|def| def.body);
                    if let Some(body) = &primitive {
                        match body.strip_prefix('\\') {
                            Some(name) => cmd = name,
                            None => {
                                text_buf.push_str(body);
                                pos += 1 + cmd_len;
                                continue;
                            }
                        }
                    }
                    let mut next_pos = pos + 1 + cmd_len;
                    if src.get(next_pos..).is_some_and(|s| s.starts_with('*')) {
                        next_pos += 1;
                    }
                    let cmd_rest = src.get(next_pos..).unwrap_or("");

                    // Inline macro expansion with recursion guard.
                    if let Some(mdef) = definition {
                        self.flow.macro_expansions += 1;
                        if macro_depth >= MAX_MACRO_DEPTH
                            || self.flow.macro_expansions > MAX_MACRO_EXPANSIONS
                        {
                            let loc = parsed
                                .line_index
                                .source_location(parsed.file_id, abs_off)
                                .ok();
                            self.diagnostics.push(Diagnostic::new(
                                Severity::Error,
                                DiagnosticCode::MacroRecursionLimit,
                                cmd_span,
                                loc,
                                format!(
                                    "macro `\\{cmd}` exceeded maximum recursion depth ({MAX_MACRO_DEPTH})"
                                ),
                                None,
                            ));
                            pos = next_pos;
                            continue;
                        }
                        let (expanded, consumed) = expand_macro(&mdef, cmd_rest);
                        let consumed = if mdef.argc == 0 {
                            space_after_command(cmd_rest)
                        } else {
                            consumed
                        };
                        cur_style = self.lower_inline_text(
                            parsed,
                            block,
                            &expanded,
                            abs_off,
                            cur_style,
                            atoms,
                            labels,
                            macro_depth + 1,
                        );
                        pos = next_pos + consumed;
                        buf_span = block.span_for_offset(base_offset + pos);
                        continue;
                    }

                    match cmd {
                        "textbf" => {
                            let (arg, consumed) = take_braced_or_recover(cmd_rest);
                            let mut st = cur_style;
                            st.bold = true;
                            let arg_off = abs_off + 1 + cmd_len + 1;
                            self.lower_inline_text(
                                parsed,
                                block,
                                &arg,
                                arg_off,
                                st,
                                atoms,
                                labels,
                                macro_depth,
                            );
                            pos = next_pos + consumed;
                        }
                        "textit" | "emph" => {
                            let (arg, consumed) = take_braced_or_recover(cmd_rest);
                            let mut st = cur_style;
                            st.italic = !st.italic;
                            let arg_off = abs_off + 1 + cmd_len + 1;
                            self.lower_inline_text(
                                parsed,
                                block,
                                &arg,
                                arg_off,
                                st,
                                atoms,
                                labels,
                                macro_depth,
                            );
                            pos = next_pos + consumed;
                        }
                        "texttt" => {
                            let (arg, consumed) = take_braced_or_recover(cmd_rest);
                            let mut st = cur_style;
                            st.mono = true;
                            let arg_off = abs_off + 1 + cmd_len + 1;
                            self.lower_inline_text(
                                parsed,
                                block,
                                &arg,
                                arg_off,
                                st,
                                atoms,
                                labels,
                                macro_depth,
                            );
                            pos = next_pos + consumed;
                        }
                        "underline" => {
                            let (arg, consumed) = take_braced_or_recover(cmd_rest);
                            let mut st = cur_style;
                            st.underline = true;
                            let arg_off = abs_off + 1 + cmd_len + 1;
                            self.lower_inline_text(
                                parsed,
                                block,
                                &arg,
                                arg_off,
                                st,
                                atoms,
                                labels,
                                macro_depth,
                            );
                            pos = next_pos + consumed;
                        }
                        "textrm" | "text" | "textsf" | "textsc" | "textnormal" | "textup"
                        | "textmd" | "textsl" | "mbox" | "fbox" | "hbox" | "uppercase"
                        | "MakeUppercase" => {
                            let (mut arg, consumed) = take_braced_or_recover(cmd_rest);
                            let mut st = cur_style;
                            match cmd {
                                "textsc" => st.small_caps = true,
                                "textsl" => st.italic = true,
                                "textup" => st.italic = false,
                                "textmd" => st.bold = false,
                                "textnormal" => {
                                    st = TextStyle {
                                        bold: false,
                                        italic: false,
                                        mono: false,
                                        small_caps: false,
                                        ..st
                                    }
                                }
                                "uppercase" | "MakeUppercase" if !arg.contains(['\\', '$']) => {
                                    arg = arg.to_uppercase();
                                }
                                _ => {}
                            }
                            let arg_off = abs_off + 1 + cmd_len + 1;
                            self.lower_inline_text(
                                parsed,
                                block,
                                &arg,
                                arg_off,
                                st,
                                atoms,
                                labels,
                                macro_depth,
                            );
                            pos = next_pos + consumed;
                        }
                        "textcolor" => {
                            let mut args = ArgReader::new(cmd_rest);
                            if let Some(model) = args.optional() {
                                self.warn(
                                    parsed,
                                    block,
                                    abs_off,
                                    DiagnosticCode::Unsupported,
                                    format!(
                                        "color model `[{model}]` in `\\textcolor` is not supported; using the default color"
                                    ),
                                );
                            }
                            let c_before_col = args.pos;
                            let after_opt = cmd_rest.get(c_before_col..).unwrap_or("");
                            let (col_name, c1) = take_braced_or_recover(after_opt);
                            let after_col = after_opt.get(c1..).unwrap_or("");
                            let (arg, c2) = take_braced_or_recover(after_col);
                            let mut st = cur_style;
                            if args.pos == 0 {
                                st.color = parse_named_color(&col_name);
                            }
                            let arg_off = abs_off + 1 + cmd_len + c_before_col + c1 + 1;
                            self.lower_inline_text(
                                parsed,
                                block,
                                &arg,
                                arg_off,
                                st,
                                atoms,
                                labels,
                                macro_depth,
                            );
                            pos = next_pos + c_before_col + c1 + c2;
                        }
                        "color" => {
                            let mut args = ArgReader::new(cmd_rest);
                            if let Some(model) = args.optional() {
                                self.warn(
                                    parsed,
                                    block,
                                    abs_off,
                                    DiagnosticCode::Unsupported,
                                    format!(
                                        "color model `[{model}]` in `\\color` is not supported; using the default color"
                                    ),
                                );
                            }
                            let c_before_col = args.pos;
                            let after_opt = cmd_rest.get(c_before_col..).unwrap_or("");
                            let (col_name, c1) = take_braced_or_recover(after_opt);
                            if args.pos == 0 {
                                cur_style.color = parse_named_color(&col_name);
                            }
                            pos = next_pos + c_before_col + c1;
                        }
                        "tiny" | "scriptsize" | "footnotesize" | "small" | "normalsize"
                        | "large" | "Large" | "LARGE" | "huge" | "Huge" => {
                            let factor = font_size_factor(cmd);
                            let new_dp = (self.config.base_font_size_pt * factor * 10.0)
                                .round()
                                .max(40.0) as u32;
                            cur_style.size_dp = new_dp;
                            pos = skip_ws_bytes(src, next_pos);
                        }
                        "bfseries" | "bf" | "mdseries" | "itshape" | "it" | "slshape" | "sl"
                        | "em" | "upshape" | "ttfamily" | "tt" | "scshape" | "sc" | "rmfamily"
                        | "rm" | "sffamily" | "sf" | "normalfont" => {
                            cur_style = switch_style(cmd, cur_style);
                            pos = next_pos + space_after_command(cmd_rest);
                        }
                        "paragraph" | "subparagraph" => {
                            let (arg, consumed) = take_braced_or_recover(cmd_rest);
                            let mut st = cur_style;
                            st.bold = true;
                            self.lower_inline_text(
                                parsed,
                                block,
                                &arg,
                                abs_off + 1 + cmd_len + 1,
                                st,
                                atoms,
                                labels,
                                macro_depth,
                            );
                            text_buf.push_str("\u{00A0}\u{00A0} ");
                            pos = next_pos + consumed + space_after_command(&cmd_rest[consumed..]);
                        }
                        "verb" => match verb_argument(&after_bs[cmd_len..]) {
                            Some((text, consumed)) => {
                                atoms.push(InlineAtom::Text {
                                    text: text.replace(' ', "\u{00A0}"),
                                    style: TextStyle {
                                        mono: true,
                                        small_caps: false,
                                        ..cur_style
                                    },
                                    span: cmd_span,
                                });
                                pos += 1 + cmd_len + consumed;
                            }
                            None => pos = next_pos,
                        },
                        "textsuperscript" | "textsubscript" | "ensuremath" => {
                            let (arg, consumed) = take_braced_or_recover(cmd_rest);
                            let source = match cmd {
                                "textsuperscript" => format!("^{{\\text{{{arg}}}}}"),
                                "textsubscript" => format!("_{{\\text{{{arg}}}}}"),
                                _ => arg,
                            };
                            let atom = self
                                .math_atom(parsed, block, &source, abs_off, cur_style, cmd_span);
                            atoms.push(atom);
                            pos = next_pos + consumed;
                        }
                        "SI" | "qty" | "si" | "unit" | "num" | "ang" => {
                            let (source, consumed) =
                                self.quantity(parsed, block, abs_off, cmd, cmd_rest);
                            let atom = self
                                .math_atom(parsed, block, &source, abs_off, cur_style, cmd_span);
                            atoms.push(atom);
                            pos = next_pos + consumed;
                        }
                        "hfill" | "hrulefill" | "dotfill" => {
                            atoms.push(InlineAtom::Fill);
                            pos = next_pos + space_after_command(cmd_rest);
                        }
                        "begin" => {
                            pos += self.lower_inline_environment(
                                parsed,
                                block,
                                rest,
                                abs_off,
                                cur_style,
                                atoms,
                                labels,
                                macro_depth,
                            );
                        }
                        "includegraphics" => {
                            let mut args = ArgReader::new(cmd_rest);
                            let _ = args.star();
                            let _ = args.optional();
                            let path = args.group().unwrap_or("").trim();
                            let what = format!("Image {path} outside a figure");
                            self.push_placeholder(parsed, block, abs_off, &what, atoms);
                            pos = next_pos + args.pos;
                        }
                        "tikz" => {
                            self.push_placeholder(parsed, block, abs_off, "TikZ picture", atoms);
                            pos = next_pos + inline_tikz_len(cmd_rest);
                        }
                        "thanks" => {
                            let (_, consumed) = take_braced_or_recover(cmd_rest);
                            self.warn(
                                parsed,
                                block,
                                abs_off,
                                DiagnosticCode::Unsupported,
                                "`\\thanks` notes are not drawn".to_owned(),
                            );
                            pos = next_pos + consumed;
                        }
                        "newtheorem" | "theoremstyle" | "numberwithin" => {
                            pos = next_pos
                                + self
                                    .eval_theorem_command(
                                        cmd,
                                        src[pos..next_pos].ends_with('*'),
                                        cmd_rest,
                                    )
                                    .unwrap_or(0);
                        }
                        "label" => {
                            let (key, consumed) = take_braced_or_recover(cmd_rest);
                            let key = key.trim().to_owned();
                            if !key.is_empty() {
                                labels.push(LabelDef {
                                    key,
                                    section_num: self.counters.last_label_num.clone(),
                                });
                            }
                            pos = next_pos + consumed;
                            // A label prints nothing, so it must not leave two spaces or an indent.
                            let after_space = matches!(
                                atoms.last(),
                                None | Some(InlineAtom::LabelEnd { .. } | InlineAtom::LineBreak)
                            );
                            if after_space {
                                pos += leading_space_len(src.get(pos..).unwrap_or(""));
                            }
                        }
                        "ref" | "eqref" => {
                            let (key, consumed) = take_braced_or_recover(cmd_rest);
                            atoms.push(InlineAtom::Ref {
                                key: key.trim().to_owned(),
                                eqref: cmd == "eqref",
                                style: cur_style,
                                span: cmd_span,
                            });
                            pos = next_pos + consumed;
                        }
                        "pageref" => {
                            let (key, consumed) = take_braced_or_recover(cmd_rest);
                            atoms.push(InlineAtom::PageRef {
                                key: key.trim().to_owned(),
                                style: cur_style,
                                span: cmd_span,
                            });
                            pos = next_pos + consumed;
                        }
                        "cite" | "citep" | "citet" => {
                            let (pre_note, post_note, keys_raw, consumed) =
                                take_cite_args(cmd_rest);
                            let kind = match cmd {
                                "citep" => CiteKind::Citep,
                                "citet" => CiteKind::Citet,
                                _ => CiteKind::Cite,
                            };
                            let loc = parsed
                                .line_index
                                .source_location(parsed.file_id, abs_off)
                                .ok();
                            let keys: Vec<String> = keys_raw
                                .split(',')
                                .map(str::trim)
                                .filter(|k| !k.is_empty())
                                .map(str::to_owned)
                                .collect();
                            for k in &keys {
                                self.cited_uses.push(CitedKeyUse {
                                    key_lower: k.to_ascii_lowercase(),
                                    raw_key: k.clone(),
                                    span: cmd_span,
                                    location: loc,
                                });
                            }
                            atoms.push(InlineAtom::Cite {
                                keys,
                                pre_note,
                                post_note,
                                kind,
                                style: cur_style,
                                span: cmd_span,
                            });
                            pos = next_pos + consumed;
                        }
                        "nocite" => {
                            let (keys_raw, consumed) = take_braced_or_recover(cmd_rest);
                            let loc = parsed
                                .line_index
                                .source_location(parsed.file_id, abs_off)
                                .ok();
                            for k in keys_raw.split(',') {
                                let key = k.trim();
                                if key.is_empty() {
                                    continue;
                                }
                                if key == "*" {
                                    self.cite_all = true;
                                } else {
                                    self.cited_uses.push(CitedKeyUse {
                                        key_lower: key.to_ascii_lowercase(),
                                        raw_key: key.to_owned(),
                                        span: cmd_span,
                                        location: loc,
                                    });
                                }
                            }
                            pos = next_pos + consumed;
                        }
                        "bibliographystyle" => {
                            let (st, consumed) = take_braced_or_recover(cmd_rest);
                            self.apply_bib_style(parsed, block, &st);
                            pos = next_pos + consumed;
                        }
                        "addbibresource" => {
                            let (opt_len, path) = take_optional_and_braced(cmd_rest);
                            self.register_bib_files(parsed, block, &path);
                            pos = next_pos + opt_len;
                        }
                        "href" => {
                            let (uri, c1) = take_braced_or_recover(cmd_rest);
                            let after_uri = cmd_rest.get(c1..).unwrap_or("");
                            let (label, c2) = take_braced_or_recover(after_uri);
                            let mut link_style = cur_style;
                            link_style.color = [0, 74, 173, 255];
                            link_style.underline = true;
                            let label = self.plain_text(parsed, block, &label);
                            atoms.push(InlineAtom::Link {
                                uri: uri.trim().to_owned(),
                                label,
                                style: link_style,
                                span: cmd_span,
                            });
                            pos = next_pos + c1 + c2;
                        }
                        "url" => {
                            let (uri, consumed) = take_braced_or_recover(cmd_rest);
                            let mut link_style = cur_style;
                            link_style.mono = true;
                            link_style.color = [0, 74, 173, 255];
                            atoms.push(InlineAtom::Link {
                                uri: uri.trim().to_owned(),
                                label: uri.trim().to_owned(),
                                style: link_style,
                                span: cmd_span,
                            });
                            pos = next_pos + consumed;
                        }
                        "footnote" => {
                            let (body, consumed) = take_braced_or_recover(cmd_rest);
                            self.counters.footnote += 1;
                            let num = self.counters.footnote;
                            let mut fn_atoms = Vec::new();
                            let mut fn_labels = Vec::new();
                            let fn_style = TextStyle::body(self.config.base_font_size_pt * 0.8);
                            self.lower_inline_text(
                                parsed,
                                block,
                                &body,
                                abs_off + 1 + cmd_len + 1,
                                fn_style,
                                &mut fn_atoms,
                                &mut fn_labels,
                                macro_depth,
                            );
                            if fn_atoms.iter().any(|atom| {
                                matches!(
                                    atom,
                                    InlineAtom::Ref { .. }
                                        | InlineAtom::PageRef { .. }
                                        | InlineAtom::Cite { .. }
                                        | InlineAtom::InlineMath { .. }
                                )
                            }) {
                                self.warn(
                                    parsed,
                                    block,
                                    abs_off,
                                    DiagnosticCode::Unsupported,
                                    "references, citations, and math inside `\\footnote` are simplified in the built-in backend".to_owned(),
                                );
                            }
                            labels.extend(fn_labels);
                            atoms.push(InlineAtom::Footnote {
                                number: num,
                                atoms: fn_atoms,
                                span: cmd_span,
                            });
                            pos = next_pos + consumed;
                        }
                        "rule" => {
                            let mut rem = cmd_rest;
                            let mut c_total = 0usize;
                            let lead = rem.len() - rem.trim_start().len();
                            let tr = &rem[lead..];
                            if tr.starts_with('[')
                                && let Some(end) = tr.find(']')
                            {
                                c_total += lead + end + 1;
                                rem = &tr[end + 1..];
                            }
                            let (w_str, c1) = take_braced_or_recover(rem);
                            let after_w = rem.get(c1..).unwrap_or("");
                            let (h_str, c2) = take_braced_or_recover(after_w);
                            let width = parse_table_dim(&w_str, self.config.base_font_size_pt)
                                .unwrap_or(TableDim::PtDp(100));
                            let height = parse_table_dim(&h_str, self.config.base_font_size_pt)
                                .unwrap_or(TableDim::PtDp(100));
                            atoms.push(InlineAtom::Rule {
                                width,
                                height,
                                color: cur_style.color,
                                span: cmd_span,
                            });
                            pos = next_pos + c_total + c1 + c2;
                        }
                        "par" => {
                            atoms.push(InlineAtom::LineBreak);
                            pos = next_pos + space_after_command(cmd_rest);
                        }
                        "centering" => {
                            self.flow.paragraph_centered = true;
                            if style_stack.len() == 1 {
                                self.flow.centered = true;
                            }
                            pos = next_pos + space_after_command(cmd_rest);
                        }
                        "hspace" => {
                            let (width, consumed) = take_braced_or_recover(cmd_rest);
                            let base = self.config.base_font_size_pt;
                            if let Some(width) = parse_dimension_pt_with_em(&width, base) {
                                // A space is a little over a quarter of the font size.
                                let spaces = (width / f64::from(base) / 0.3).round();
                                for _ in 0..(spaces.clamp(0.0, 100.0) as usize) {
                                    text_buf.push('\u{00A0}');
                                }
                            }
                            pos = next_pos + consumed;
                        }
                        "vskip" => {
                            let consumed = consume_tex_dimen_len(cmd_rest);
                            self.warn(
                                parsed,
                                block,
                                abs_off,
                                DiagnosticCode::Unsupported,
                                "`\\vskip` spacing is ignored by the built-in backend".to_owned(),
                            );
                            pos = next_pos + consumed;
                        }
                        "newcommand"
                        | "renewcommand"
                        | "providecommand"
                        | "def"
                        | "gdef"
                        | "edef"
                        | "xdef"
                        | "let"
                        | "DeclareMathOperator"
                        | "DeclareRobustCommand"
                        | "newenvironment"
                        | "renewenvironment" => match parse_definition(rest, &self.macros) {
                            Some((definition, len)) => {
                                self.apply_definition(parsed, block, abs_off, definition);
                                pos += len;
                            }
                            None => {
                                self.warn_ignored_definition(parsed, block, abs_off, rest);
                                pos = src.len();
                            }
                        },
                        "newline" => {
                            atoms.push(InlineAtom::LineBreak);
                            pos = next_pos + leading_space_len(cmd_rest);
                        }
                        "quad" => {
                            text_buf.push_str("  ");
                            pos = next_pos;
                        }
                        "qquad" => {
                            text_buf.push_str("    ");
                            pos = next_pos;
                        }
                        "LaTeX" => {
                            text_buf.push_str("LaTeX");
                            pos = next_pos + space_after_command(cmd_rest);
                        }
                        "TeX" => {
                            text_buf.push_str("TeX");
                            pos = next_pos + space_after_command(cmd_rest);
                        }
                        "today" => {
                            text_buf.push_str("2026");
                            pos = next_pos + space_after_command(cmd_rest);
                        }
                        _ if is_ignored_command(cmd) => {
                            pos = next_pos + space_after_command(cmd_rest);
                        }
                        _ if ignored_command_args(cmd).is_some() => {
                            if let Some(reason) = unsupported_layout_setting(cmd) {
                                self.warn(
                                    parsed,
                                    block,
                                    abs_off,
                                    DiagnosticCode::Unsupported,
                                    format!("`\\{cmd}`: {reason}"),
                                );
                            }
                            let mut args = ArgReader::new(cmd_rest);
                            let _ = args.optional();
                            for _ in 0..ignored_command_args(cmd).unwrap_or(0) {
                                let _ = args.token();
                            }
                            pos = next_pos + args.pos;
                        }
                        _ => {
                            let loc = parsed
                                .line_index
                                .source_location(parsed.file_id, abs_off)
                                .ok();
                            let suggestion = suggest_command(cmd);
                            self.diagnostics.push(Diagnostic::new(
                                Severity::Warning,
                                DiagnosticCode::UnknownCommand,
                                cmd_span,
                                loc,
                                format!("unknown command `\\{cmd}`"),
                                suggestion,
                            ));
                            // Gracefully consume braced arg text if present so surrounding text renders.
                            if cmd_rest.trim_start().starts_with('{') {
                                let (arg, consumed) = take_braced_or_recover(cmd_rest);
                                let arg_off = abs_off + 1 + cmd_len + 1;
                                self.lower_inline_text(
                                    parsed,
                                    block,
                                    &arg,
                                    arg_off,
                                    cur_style,
                                    atoms,
                                    labels,
                                    macro_depth,
                                );
                                pos = next_pos + consumed;
                            } else {
                                pos = next_pos;
                            }
                        }
                    }
                    buf_span = block.span_for_offset(base_offset + pos);
                }
                ' ' | '\t' => {
                    if !text_buf.ends_with(' ') {
                        text_buf.push(' ');
                    }
                    pos += ch.len_utf8();
                }
                _ => {
                    if text_buf.is_empty() {
                        buf_span = block.span_for_offset(abs_off);
                    }
                    text_buf.push(ch);
                    pos += ch.len_utf8();
                }
            }
        }

        flush(&mut text_buf, buf_span, cur_style, atoms);
        cur_style
    }
}

// ---------------------------------------------------------------------------
// Parsing helpers
// ---------------------------------------------------------------------------

pub(crate) fn resolve_bib_file_in_vfs(
    vfs: &impl VfsRead,
    base_file: FileId,
    raw_path: &str,
) -> Option<FileId> {
    let trimmed = raw_path.trim();
    if trimmed.is_empty() {
        return None;
    }
    let base_dir = vfs
        .path(base_file)
        .ok()
        .and_then(|p| p.rsplit_once('/').map(|(d, _)| d))
        .unwrap_or("");
    let with_ext = if trimmed.ends_with(".bib") {
        trimmed.to_owned()
    } else {
        format!("{trimmed}.bib")
    };
    let candidates = if trimmed.starts_with('/') || base_dir.is_empty() {
        vec![with_ext, trimmed.to_owned()]
    } else {
        vec![
            format!("{base_dir}/{with_ext}"),
            format!("{base_dir}/{trimmed}"),
            with_ext,
            trimmed.to_owned(),
        ]
    };
    for c in candidates {
        if let Ok(Some(fid)) = vfs.file_id(&c) {
            return Some(fid);
        }
    }
    None
}

fn take_cite_args(src: &str) -> (Option<String>, Option<String>, String, usize) {
    let mut consumed = 0usize;
    let mut opts: Vec<String> = Vec::new();
    for _ in 0..2 {
        let rem = src.get(consumed..).unwrap_or("");
        let lead = rem.len() - rem.trim_start().len();
        let trimmed = &rem[lead..];
        if let Some(after_open) = trimmed.strip_prefix('[')
            && let Some(end) = after_open.find(']')
        {
            opts.push(decode_latex_accents(&after_open[..end]).trim().to_owned());
            consumed += lead + 1 + end + 1;
        } else {
            break;
        }
    }
    let rem = src.get(consumed..).unwrap_or("");
    let (keys, braced_len) = take_braced_or_recover(rem);
    consumed += braced_len;

    let (pre_note, post_note) = match opts.len() {
        0 => (None, None),
        1 => (
            None,
            if opts[0].is_empty() {
                None
            } else {
                Some(opts.remove(0))
            },
        ),
        _ => {
            let pre = if opts[0].is_empty() {
                None
            } else {
                Some(opts[0].clone())
            };
            let post = if opts[1].is_empty() {
                None
            } else {
                Some(opts[1].clone())
            };
            (pre, post)
        }
    };
    (pre_note, post_note, keys, consumed)
}

fn take_optional_and_braced(src: &str) -> (usize, String) {
    let mut consumed = 0usize;
    let rem = src.get(consumed..).unwrap_or("");
    let lead = rem.len() - rem.trim_start().len();
    let trimmed = &rem[lead..];
    if let Some(after_open) = trimmed.strip_prefix('[')
        && let Some(end) = after_open.find(']')
    {
        consumed += lead + 1 + end + 1;
    }
    let rem2 = src.get(consumed..).unwrap_or("");
    let (arg, braced_len) = take_braced_or_recover(rem2);
    (consumed + braced_len, arg)
}

fn extract_bib_title_option(opts: &str) -> Option<String> {
    for part in opts.split(',') {
        if let Some((k, v)) = part.split_once('=')
            && k.trim() == "title"
        {
            let val = v.trim();
            let stripped = val
                .strip_prefix('{')
                .and_then(|s| s.strip_suffix('}'))
                .unwrap_or(val)
                .trim();
            if !stripped.is_empty() {
                return Some(stripped.to_owned());
            }
        }
    }
    None
}

fn resolve_tex_file_in_vfs(
    vfs: &impl VfsRead,
    base_file: FileId,
    raw_path: &str,
) -> Option<FileId> {
    let trimmed = raw_path.trim();
    if trimmed.is_empty() {
        return None;
    }
    let base_dir = vfs
        .path(base_file)
        .ok()
        .and_then(|p| p.rsplit_once('/').map(|(d, _)| d))
        .unwrap_or("");
    let candidates = if trimmed.starts_with('/') || base_dir.is_empty() {
        vec![trimmed.to_owned(), format!("{trimmed}.tex")]
    } else {
        vec![
            format!("{base_dir}/{trimmed}"),
            format!("{base_dir}/{trimmed}.tex"),
            trimmed.to_owned(),
            format!("{trimmed}.tex"),
        ]
    };
    for c in candidates {
        if let Ok(Some(fid)) = vfs.file_id(&c) {
            return Some(fid);
        }
    }
    None
}

/// Discovers `\input{...}` and `\include{...}` targets inside a parsed file so the backend can
/// ensure they are parsed before evaluation.
pub(crate) fn find_included_files(parsed: &ParsedFile, vfs: &impl VfsRead) -> Vec<FileId> {
    let mut out = Vec::new();
    for block in &parsed.blocks {
        if !matches!(
            block.kind,
            RawBlockKind::Command | RawBlockKind::Environment
        ) {
            continue;
        }
        let slice = parsed
            .text
            .get(block.range.start..block.range.end)
            .unwrap_or("")
            .trim();
        let mut pos = 0usize;
        while let Some(rest) = slice.get(pos..).filter(|r| !r.is_empty()) {
            let step = rest.find(['\\', '%']).unwrap_or(rest.len());
            if step > 0 {
                pos += step;
                continue;
            }
            if rest.starts_with('%') {
                pos += rest.find('\n').map_or(rest.len(), |n| n + 1);
                continue;
            }
            if let Some(after) = rest
                .strip_prefix("\\input")
                .or_else(|| rest.strip_prefix("\\include"))
            {
                let next_is_alpha = after
                    .as_bytes()
                    .first()
                    .is_some_and(|b| b.is_ascii_alphabetic());
                if !next_is_alpha {
                    let (_, arg) = parse_opt_and_braced(after);
                    if let Some(path) = arg
                        && let Some(fid) = resolve_tex_file_in_vfs(vfs, parsed.file_id, &path)
                        && !out.contains(&fid)
                    {
                        out.push(fid);
                    }
                }
            }
            pos += 1;
        }
    }
    out
}

/// Finds the byte offset of the first uncommented occurrence of `needle` (a LaTeX command such
/// as `\caption` or `\includegraphics`) in `src`.
fn find_command_uncommented(src: &str, needle: &str) -> Option<usize> {
    find_nth_command_uncommented(src, needle, 0)
}

/// Finds the byte offset of the `nth` (0-indexed) uncommented occurrence of `needle` in `src`.
fn find_nth_command_uncommented(src: &str, needle: &str, nth: usize) -> Option<usize> {
    let mut seen = 0usize;
    let mut pos = 0usize;
    while let Some(rest) = src.get(pos..).filter(|r| !r.is_empty()) {
        let step = rest.find(['\\', '%']).unwrap_or(rest.len());
        if step > 0 {
            pos += step;
            continue;
        }
        if rest.starts_with('%') {
            pos += rest.find('\n').map_or(rest.len(), |n| n + 1);
            continue;
        }
        if let Some(after) = rest.strip_prefix(needle) {
            let needle_ends_alpha = needle
                .as_bytes()
                .last()
                .is_some_and(|b| b.is_ascii_alphabetic());
            let next_is_alpha = after
                .as_bytes()
                .first()
                .is_some_and(|b| b.is_ascii_alphabetic());
            if !needle_ends_alpha || !next_is_alpha {
                if seen == nth {
                    return Some(pos);
                }
                seen += 1;
                pos += needle.len();
                continue;
            }
        }
        // Skip escaped character like `\%` or `\\`.
        pos += 1 + rest[1..].chars().next().map_or(0, char::len_utf8);
    }
    None
}

/// Consumes a TeX dimension/glue argument like `1cm`, `-2.5pt plus 1pt minus 0.5pt`, or `{1em}`
/// starting at `src`, returning the number of bytes consumed.
fn consume_tex_dimen_len(src: &str) -> usize {
    let mut pos = leading_space_len(src);
    let rest = src.get(pos..).unwrap_or("");
    if let Some(len) = group_len(rest) {
        return pos + len;
    }
    // Optional sign.
    if rest.starts_with(['+', '-']) {
        pos += 1;
    }
    pos += leading_space_len(src.get(pos..).unwrap_or(""));
    // Digits and decimal point.
    let num_rest = src.get(pos..).unwrap_or("");
    let num_len = num_rest
        .bytes()
        .take_while(|b| b.is_ascii_digit() || *b == b'.' || *b == b',')
        .count();
    pos += num_len;
    pos += leading_space_len(src.get(pos..).unwrap_or(""));
    // Two-letter unit (pt, pc, in, bp, cm, mm, dd, cc, sp, em, ex, mu) or optional `true`.
    let unit_rest = src.get(pos..).unwrap_or("");
    if let Some(after_true) = unit_rest.strip_prefix("true") {
        pos += 4 + leading_space_len(after_true);
    }
    let unit_rest = src.get(pos..).unwrap_or("");
    if unit_rest.len() >= 2
        && unit_rest.as_bytes()[..2]
            .iter()
            .all(u8::is_ascii_alphabetic)
    {
        pos += 2;
    }
    // Consume optional `plus`/`minus` glue parts.
    for kw in ["plus", "minus"] {
        let ws = leading_space_len(src.get(pos..).unwrap_or(""));
        let kw_rest = src.get(pos + ws..).unwrap_or("");
        if let Some(after_kw) = kw_rest.strip_prefix(kw) {
            let next_is_alpha = after_kw
                .as_bytes()
                .first()
                .is_some_and(|b| b.is_ascii_alphabetic());
            if !next_is_alpha {
                pos += ws + kw.len() + consume_tex_dimen_len(after_kw);
            }
        }
    }
    pos
}

fn parse_opt_and_braced(src: &str) -> (Option<String>, Option<String>) {
    let mut s = src.trim_start();
    let mut opt = None;
    if s.starts_with('[')
        && let Some(end) = find_option_end(s)
    {
        opt = Some(s[1..end].to_owned());
        s = s[end + 1..].trim_start();
    }
    let arg = if s.starts_with('{') {
        extract_braced(s).map(|(a, _)| a)
    } else {
        None
    };
    (opt, arg)
}

/// Appends the text collected so far as an atom, with small capitals as separate, smaller runs.
fn flush_text(buf: &mut String, span: SpanId, style: TextStyle, out: &mut Vec<InlineAtom>) {
    if buf.is_empty() {
        return;
    }
    let text = std::mem::take(buf);
    if !style.small_caps {
        out.push(InlineAtom::Text { text, style, span });
        return;
    }
    let small = TextStyle {
        size_dp: (style.size_dp * 4 / 5).max(40),
        ..style
    };
    let mut rest = text.as_str();
    while let Some(first) = rest.chars().next() {
        let lower = first.is_lowercase();
        let len = rest
            .find(|c: char| c.is_lowercase() != lower)
            .unwrap_or(rest.len());
        out.push(InlineAtom::Text {
            text: if lower {
                rest[..len].to_uppercase()
            } else {
                rest[..len].to_owned()
            },
            style: if lower { small } else { style },
            span,
        });
        rest = &rest[len..];
    }
}

/// Applies a font switch such as `\bfseries`.
fn switch_style(cmd: &str, style: TextStyle) -> TextStyle {
    let mut st = style;
    match cmd {
        "bfseries" | "bf" => st.bold = true,
        "mdseries" => st.bold = false,
        "itshape" | "it" | "slshape" | "sl" => st.italic = true,
        "em" => st.italic = !st.italic,
        "upshape" => {
            st.italic = false;
            st.small_caps = false;
        }
        "ttfamily" | "tt" => st.mono = true,
        "scshape" | "sc" => st.small_caps = true,
        "rmfamily" | "rm" | "sffamily" | "sf" => st.mono = false,
        _ => {
            st.bold = false;
            st.italic = false;
            st.mono = false;
            st.small_caps = false;
        }
    }
    st
}

fn leading_space_len(src: &str) -> usize {
    src.len() - src.trim_start().len()
}

/// Length of the `*` and `[space]` that can follow `\\`.
fn line_break_options_len(src: &str) -> usize {
    let mut args = ArgReader::new(src);
    let _ = args.star();
    let after_star = args.pos;
    match args.optional() {
        // `\\ [text]` is far more likely text than space unless it is a length.
        Some(space) if parse_dimension_pt(space).is_some() => args.pos,
        _ => after_star,
    }
}

/// Length of the options and the `{...}` or `...;` that follow `\tikz`.
fn inline_tikz_len(src: &str) -> usize {
    let mut args = ArgReader::new(src);
    let _ = args.optional();
    if args.group().is_some() {
        return args.pos;
    }
    args.pos + args.rest().find(';').map_or(0, |end| end + 1)
}

/// Byte offset of `part` within `whole`, or `0` when `part` is not a slice of it.
pub(crate) fn offset_in(whole: &str, part: &str) -> usize {
    (part.as_ptr() as usize)
        .checked_sub(whole.as_ptr() as usize)
        .filter(|&offset| offset <= whole.len())
        .unwrap_or(0)
}

/// Returns the byte index of the `]` closing a leading `[...]`, ignoring brackets inside braces.
fn find_option_end(src: &str) -> Option<usize> {
    let mut depth = 0usize;
    for (i, b) in src.bytes().enumerate() {
        match b {
            b'{' => depth += 1,
            b'}' => depth = depth.saturating_sub(1),
            b']' if depth == 0 => return Some(i),
            _ => {}
        }
    }
    // Unbalanced braces: fall back to the first bracket.
    src.find(']')
}

/// Splits graphicx options into the options without `alt={...}` and the alternative text.
fn split_alt_option(opts: &str) -> (String, Option<String>) {
    let mut rest = Vec::new();
    let mut alt = None;
    let mut depth = 0usize;
    let mut start = 0usize;
    let mut parts = Vec::new();
    for (i, b) in opts.bytes().enumerate() {
        match b {
            b'{' => depth += 1,
            b'}' => depth = depth.saturating_sub(1),
            b',' if depth == 0 => {
                parts.push(&opts[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    parts.push(&opts[start..]);
    for part in parts {
        match part.split_once('=') {
            Some((key, value)) if key.trim() == "alt" => {
                let value = value.trim();
                let text = extract_braced(value).map_or_else(|| value.to_owned(), |(v, _)| v);
                alt = normalize_alt_text(&text);
            }
            _ => rest.push(part),
        }
    }
    (rest.join(","), alt)
}

/// Extracts the argument of a standalone `\alt{...}` command inside a figure body.
fn extract_alt_command(body: &str) -> Option<String> {
    let pos = body.find("\\alt{")?;
    let (text, _) = extract_braced(&body[pos + "\\alt".len()..])?;
    normalize_alt_text(&text)
}

/// Collapses source line breaks and runs of spaces; blank text counts as missing.
fn normalize_alt_text(text: &str) -> Option<String> {
    let joined = text.split_whitespace().collect::<Vec<_>>().join(" ");
    (!joined.is_empty()).then_some(joined)
}

fn extract_braced(src: &str) -> Option<(String, &str)> {
    if !src.starts_with('{') {
        return None;
    }
    let mut depth = 0usize;
    let mut escaped = false;
    for (i, ch) in src.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' => escaped = true,
            '{' => depth += 1,
            '}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some((src[1..i].to_owned(), &src[i + 1..]));
                }
            }
            _ => {}
        }
    }
    // Unclosed brace recovery: return remainder as group body.
    Some((src[1..].to_owned(), ""))
}

pub(crate) fn take_braced_or_recover(src: &str) -> (String, usize) {
    let lead = src.len() - src.trim_start().len();
    let trimmed = &src[lead..];
    if !trimmed.starts_with('{') {
        return (String::new(), 0);
    }
    let mut depth = 0usize;
    let mut escaped = false;
    for (i, ch) in trimmed.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' => escaped = true,
            '{' => depth += 1,
            '}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return (trimmed[1..i].to_owned(), lead + i + 1);
                }
            }
            _ => {}
        }
    }
    // Unclosed `{`: return remaining bytes so surrounding text still renders live!
    (trimmed[1..].to_owned(), src.len())
}

/// First table environment in `body`: its position, and its content from the column spec on.
fn find_tabular(body: &str) -> Option<(usize, &str)> {
    TABLE_ENVIRONMENTS
        .iter()
        .filter_map(|name| {
            let begin = find_command_uncommented(body, &format!("\\begin{{{name}}}"))?;
            let rest = &body[begin..];
            let len = environment_len(rest)?;
            let (_, _, content, _) = strip_environment_with_opt(&rest[..len])?;
            Some((begin, table_content(name, content)))
        })
        .min_by_key(|&(begin, _)| begin)
}

/// Environments laid out as a `tabular`.
pub(crate) const TABLE_ENVIRONMENTS: &[&str] = &["tabular", "tabular*", "tabularx", "longtable"];

/// Drops the width argument that `tabularx` and `tabular*` have before the column spec.
pub(crate) fn table_content<'a>(name: &str, content: &'a str) -> &'a str {
    let trimmed = content.trim_start();
    match group_len(trimmed) {
        Some(len) if matches!(name, "tabularx" | "tabular*") => {
            let rest = trimmed[len..].trim_start();
            // `[t]` between the width and the columns.
            match rest.strip_prefix('[').and_then(|r| r.split_once(']')) {
                Some((_, columns)) => columns,
                None => rest,
            }
        }
        _ => content,
    }
}

/// Length of the environment that `src` starts with, including nested ones of the same name.
pub(crate) fn environment_len(src: &str) -> Option<usize> {
    let name = src.strip_prefix("\\begin{")?.split_once('}')?.0;
    let begin_tag = format!("\\begin{{{name}}}");
    let end_tag = format!("\\end{{{name}}}");
    let mut depth = 1usize;
    let mut pos = begin_tag.len();
    loop {
        let end = pos + src.get(pos..)?.find(&end_tag)?;
        depth += src[pos..end].matches(&begin_tag).count();
        depth -= 1;
        pos = end + end_tag.len();
        if depth == 0 {
            return Some(pos);
        }
    }
}

pub(crate) fn strip_environment_with_opt(src: &str) -> Option<(&str, Option<&str>, &str, usize)> {
    let after_begin = src.strip_prefix("\\begin{")?;
    let name_end = after_begin.find('}')?;
    let env_name = after_begin[..name_end].trim();
    let mut body_start = "\\begin{".len() + name_end + 1;
    let mut opt_arg: Option<&str> = None;
    // Extract optional `[placement]` arg such as `\begin{figure}[htbp]`.
    if let Some(after_opt) = src.get(body_start..) {
        let tr = after_opt.trim_start();
        if tr.starts_with('[')
            && let Some(close) = find_option_end(tr)
        {
            opt_arg = Some(&tr[1..close]);
            body_start = src.len() - tr.len() + close + 1;
        }
    }
    let end_tag = format!("\\end{{{env_name}}}");
    let body = if let Some(rel_end) = src.get(body_start..).and_then(|s| s.rfind(&end_tag)) {
        &src[body_start..body_start + rel_end]
    } else {
        src.get(body_start..).unwrap_or("")
    };
    Some((env_name, opt_arg, body, body_start))
}

fn parse_tabular_col_specs(
    spec_str: &str,
    base_font_size_pt: f32,
) -> (Vec<TableColAlign>, Vec<u8>) {
    let mut ignored = Vec::new();
    parse_tabular_col_specs_reporting(spec_str, base_font_size_pt, &mut ignored)
}

fn parse_tabular_col_specs_reporting(
    spec_str: &str,
    base_font_size_pt: f32,
    unknown_specs: &mut Vec<char>,
) -> (Vec<TableColAlign>, Vec<u8>) {
    let mut cols = Vec::new();
    let mut vrules = vec![0u8];
    parse_col_spec_into(
        spec_str,
        base_font_size_pt,
        &mut cols,
        &mut vrules,
        unknown_specs,
        0,
    );
    if cols.is_empty() {
        cols.push(TableColAlign::Left);
        vrules = vec![0, 0];
    }
    let share = 9_500 / u32::try_from(cols.len()).unwrap_or(u32::MAX).max(1);
    for col in &mut cols {
        if let TableColAlign::Paragraph {
            width: TableDim::FracBp(width @ 0),
        } = col
        {
            *width = share;
        }
    }
    (cols, vrules)
}

fn parse_col_spec_into(
    spec_str: &str,
    base_font_size_pt: f32,
    cols: &mut Vec<TableColAlign>,
    vrules: &mut Vec<u8>,
    unknown_specs: &mut Vec<char>,
    depth: usize,
) {
    if depth > 8 {
        return;
    }
    let mut pos = 0usize;
    while pos < spec_str.len() {
        let Some(rest) = spec_str.get(pos..) else {
            break;
        };
        let Some(ch) = rest.chars().next() else {
            break;
        };
        if ch.is_whitespace() {
            pos += ch.len_utf8();
            continue;
        }
        match ch {
            '|' => {
                if let Some(last) = vrules.last_mut() {
                    *last = (*last).saturating_add(1).min(2);
                }
                pos += 1;
            }
            'l' => {
                cols.push(TableColAlign::Left);
                vrules.push(0);
                pos += 1;
            }
            'c' => {
                cols.push(TableColAlign::Center);
                vrules.push(0);
                pos += 1;
            }
            'r' => {
                cols.push(TableColAlign::Right);
                vrules.push(0);
                pos += 1;
            }
            // `tabularx` column: an equal share of the width, set once all columns are known.
            'X' => {
                cols.push(TableColAlign::Paragraph {
                    width: TableDim::FracBp(0),
                });
                vrules.push(0);
                pos += 1;
            }
            'p' | 'm' | 'b' => {
                pos += 1;
                let after = spec_str.get(pos..).unwrap_or("");
                let (dim_str, consumed) = take_braced_or_recover(after);
                let dim =
                    parse_table_dim(&dim_str, base_font_size_pt).unwrap_or(TableDim::PtDp(720));
                cols.push(TableColAlign::Paragraph { width: dim });
                vrules.push(0);
                pos += consumed;
            }
            '@' | '!' | '>' | '<' => {
                pos += 1;
                let after = spec_str.get(pos..).unwrap_or("");
                let (_, consumed) = take_braced_or_recover(after);
                pos += consumed;
            }
            '*' => {
                pos += 1;
                let after = spec_str.get(pos..).unwrap_or("");
                let (count_str, c1) = take_braced_or_recover(after);
                let after2 = after.get(c1..).unwrap_or("");
                let (inner_spec, c2) = take_braced_or_recover(after2);
                let count = count_str.trim().parse::<usize>().unwrap_or(0).min(64);
                for _ in 0..count {
                    parse_col_spec_into(
                        &inner_spec,
                        base_font_size_pt,
                        cols,
                        vrules,
                        unknown_specs,
                        depth + 1,
                    );
                }
                pos += c1 + c2;
            }
            _ => {
                if !unknown_specs.contains(&ch) {
                    unknown_specs.push(ch);
                }
                pos += ch.len_utf8();
            }
        }
    }
}

fn split_top_level_table_rows(content: &str) -> Vec<&str> {
    let mut rows = Vec::new();
    let mut row_start = 0usize;
    let mut pos = 0usize;
    let mut brace_depth = 0usize;
    let mut in_math = false;
    let mut escaped = false;

    while pos < content.len() {
        let Some(rest) = content.get(pos..) else {
            break;
        };
        let Some(ch) = rest.chars().next() else {
            break;
        };
        if escaped {
            escaped = false;
            pos += ch.len_utf8();
            continue;
        }
        match ch {
            '%' => {
                if let Some(nl) = rest.find('\n') {
                    pos += nl + 1;
                } else {
                    break;
                }
            }
            '\\' => {
                if brace_depth == 0 && !in_math && rest.starts_with("\\\\") {
                    rows.push(&content[row_start..pos]);
                    pos += 2;
                    // Skip optional `[<dim>]` after `\\` (e.g., `\\[4pt]`).
                    let after = content.get(pos..).unwrap_or("");
                    let lead = after.len() - after.trim_start_matches([' ', '\t']).len();
                    let tr = &after[lead..];
                    if tr.starts_with('[')
                        && let Some(close) = tr.find(']')
                        && !tr[..close].contains('\n')
                    {
                        pos += lead + close + 1;
                    }
                    row_start = pos;
                } else {
                    escaped = true;
                    pos += 1;
                }
            }
            '{' => {
                brace_depth += 1;
                pos += 1;
            }
            '}' => {
                brace_depth = brace_depth.saturating_sub(1);
                pos += 1;
            }
            '$' => {
                if rest.starts_with("$$") {
                    pos += 2;
                } else {
                    in_math = !in_math;
                    pos += 1;
                }
            }
            _ => {
                pos += ch.len_utf8();
            }
        }
    }

    if row_start <= content.len() {
        rows.push(&content[row_start..]);
    }
    rows
}

fn split_top_level_table_cells(row: &str) -> Vec<&str> {
    let mut cells = Vec::new();
    let mut cell_start = 0usize;
    let mut pos = 0usize;
    let mut brace_depth = 0usize;
    let mut in_math = false;
    let mut escaped = false;

    while pos < row.len() {
        let Some(rest) = row.get(pos..) else {
            break;
        };
        let Some(ch) = rest.chars().next() else {
            break;
        };
        if escaped {
            escaped = false;
            pos += ch.len_utf8();
            continue;
        }
        match ch {
            '\\' => {
                escaped = true;
                pos += 1;
            }
            '{' => {
                brace_depth += 1;
                pos += 1;
            }
            '}' => {
                brace_depth = brace_depth.saturating_sub(1);
                pos += 1;
            }
            '$' => {
                if rest.starts_with("$$") {
                    pos += 2;
                } else {
                    in_math = !in_math;
                    pos += 1;
                }
            }
            '&' if brace_depth == 0 && !in_math => {
                cells.push(&row[cell_start..pos]);
                pos += 1;
                cell_start = pos;
            }
            _ => {
                pos += ch.len_utf8();
            }
        }
    }
    cells.push(&row[cell_start..]);
    cells
}

fn skip_ws_and_comments_slice(mut s: &str) -> &str {
    loop {
        s = s.trim_start();
        if s.starts_with('%') {
            if let Some(nl) = s.find('\n') {
                s = &s[nl + 1..];
                continue;
            }
            return "";
        }
        return s;
    }
}

fn is_cmd_prefix(s: &str, cmd: &str) -> bool {
    if let Some(after) = s.strip_prefix(cmd) {
        !after
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic())
    } else {
        false
    }
}

fn strip_optional_bracket(s: &str) -> &str {
    let tr = s.trim_start();
    if let Some(after) = tr.strip_prefix('[')
        && let Some(close) = after.find(']')
    {
        return &after[close + 1..];
    }
    s
}

fn strip_leading_table_rule(s: &str) -> Option<(TableRuleKind, &str)> {
    if is_cmd_prefix(s, "\\hline") {
        return Some((TableRuleKind::HLine, &s["\\hline".len()..]));
    }
    if is_cmd_prefix(s, "\\toprule") {
        let rest = strip_optional_bracket(&s["\\toprule".len()..]);
        return Some((TableRuleKind::TopRule, rest));
    }
    if is_cmd_prefix(s, "\\midrule") {
        let rest = strip_optional_bracket(&s["\\midrule".len()..]);
        return Some((TableRuleKind::MidRule, rest));
    }
    if is_cmd_prefix(s, "\\bottomrule") {
        let rest = strip_optional_bracket(&s["\\bottomrule".len()..]);
        return Some((TableRuleKind::BottomRule, rest));
    }
    let partial_rule = if is_cmd_prefix(s, "\\cline") {
        Some(&s["\\cline".len()..])
    } else if is_cmd_prefix(s, "\\cmidrule") {
        // `\cmidrule[width](trim){a-b}`: width and trim only fine-tune the rule's ends.
        let rest = strip_optional_bracket(&s["\\cmidrule".len()..]).trim_start();
        Some(
            match rest.strip_prefix('(').and_then(|r| r.split_once(')')) {
                Some((_, after_trim)) => after_trim,
                None => rest,
            },
        )
    } else {
        None
    };
    if let Some(after) = partial_rule {
        let after = after.trim_start();
        if let Some((arg, rest)) = extract_braced(after) {
            let (start_col, end_col) = if let Some((a, b)) = arg.split_once('-') {
                let s_col = a.trim().parse::<usize>().unwrap_or(1).max(1);
                let e_col = b.trim().parse::<usize>().unwrap_or(s_col).max(s_col);
                (s_col, e_col)
            } else {
                let c = arg.trim().parse::<usize>().unwrap_or(1).max(1);
                (c, c)
            };
            return Some((TableRuleKind::CLine { start_col, end_col }, rest));
        }
    }
    None
}

fn strip_trailing_table_rule(s: &str) -> Option<(TableRuleKind, &str)> {
    if let Some(before) = s.strip_suffix("\\hline") {
        return Some((TableRuleKind::HLine, before));
    }
    if let Some(before) = s.strip_suffix("\\toprule") {
        return Some((TableRuleKind::TopRule, before));
    }
    if let Some(before) = s.strip_suffix("\\midrule") {
        return Some((TableRuleKind::MidRule, before));
    }
    if let Some(before) = s.strip_suffix("\\bottomrule") {
        return Some((TableRuleKind::BottomRule, before));
    }
    None
}

fn parse_multicolumn(cell: &str) -> Option<(usize, String, String)> {
    if !is_cmd_prefix(cell, "\\multicolumn") {
        return None;
    }
    let rest = cell["\\multicolumn".len()..].trim_start();
    let (n_str, after_n) = extract_braced(rest)?;
    let n = n_str.trim().parse::<usize>().unwrap_or(1).max(1);
    let (spec_str, after_spec) = extract_braced(after_n.trim_start())?;
    let (content, _) = extract_braced(after_spec.trim_start())?;
    Some((n, spec_str, content))
}

fn strip_float_control_commands(body: &str) -> String {
    let mut out = body.to_owned();
    for (cmd, has_opt, num_braced) in [
        ("\\includegraphics", true, 1),
        ("\\caption", true, 1),
        ("\\alt", false, 1),
        ("\\label", false, 1),
        ("\\centering", false, 0),
    ] {
        out = remove_command_occurrences(&out, cmd, has_opt, num_braced);
    }
    out
}

fn remove_command_occurrences(src: &str, cmd: &str, has_opt: bool, num_braced: usize) -> String {
    let mut out = String::with_capacity(src.len());
    let mut pos = 0usize;
    while let Some(rel) = src.get(pos..).and_then(|s| s.find(cmd)) {
        let abs = pos + rel;
        let after_cmd = src.get(abs + cmd.len()..).unwrap_or("");
        if after_cmd
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic())
        {
            out.push_str(&src[pos..abs + cmd.len()]);
            pos = abs + cmd.len();
            continue;
        }
        out.push_str(&src[pos..abs]);
        let mut cur = abs + cmd.len();
        if has_opt {
            let rem = src.get(cur..).unwrap_or("");
            let lead = rem.len() - rem.trim_start().len();
            let tr = &rem[lead..];
            if tr.starts_with('[')
                && let Some(close) = find_option_end(tr)
            {
                cur += lead + close + 1;
            }
        }
        for _ in 0..num_braced {
            let rem = src.get(cur..).unwrap_or("");
            let (_, consumed) = take_braced_or_recover(rem);
            cur += consumed;
        }
        pos = cur;
    }
    out.push_str(src.get(pos..).unwrap_or(""));
    out
}

fn extract_labels_in_str(src: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rem = src;
    while let Some(pos) = rem.find("\\label{") {
        let after = &rem[pos + "\\label".len()..];
        if let Some((key, rest)) = extract_braced(after) {
            let k = key.trim();
            if !k.is_empty() {
                out.push(k.to_owned());
            }
            rem = rest;
        } else {
            break;
        }
    }
    out
}

pub(crate) fn extract_plain_text(atoms: &[InlineAtom]) -> String {
    let mut out = String::new();
    for a in atoms {
        match a {
            InlineAtom::Text { text, .. } => out.push_str(text),
            InlineAtom::Link { label, .. } => out.push_str(label),
            InlineAtom::InlineMath { latex, .. } => {
                out.push_str(&crate::math::math_to_plain(latex));
            }
            _ => {}
        }
    }
    out.trim().to_owned()
}

fn apply_geometry_options(cfg: &mut DocumentConfig, opts: &str) {
    for part in opts.split(',') {
        let part = part.trim();
        if part == "a4paper" {
            cfg.page_size = Size::A4;
        } else if part == "letterpaper" {
            cfg.page_size = Size::US_LETTER;
        } else if let Some((k, v)) = part.split_once('=')
            && let Some(pt) = parse_dimension_pt(v.trim())
        {
            match k.trim() {
                "margin" => {
                    cfg.margin_left = pt;
                    cfg.margin_right = pt;
                    cfg.margin_top = pt;
                    cfg.margin_bottom = pt;
                }
                "left" => cfg.margin_left = pt,
                "right" => cfg.margin_right = pt,
                "top" => cfg.margin_top = pt,
                "bottom" => cfg.margin_bottom = pt,
                _ => {}
            }
        }
    }
}

fn parse_dimension_pt(raw: &str) -> Option<f64> {
    parse_dimension_pt_with_em(raw, 10.0)
}

fn parse_dimension_pt_with_em(raw: &str, base_font_size_pt: f32) -> Option<f64> {
    let r = raw.trim();
    if let Some(v) = r.strip_suffix("pt") {
        v.trim().parse::<f64>().ok()
    } else if let Some(v) = r.strip_suffix("in") {
        v.trim().parse::<f64>().ok().map(|n| n * 72.0)
    } else if let Some(v) = r.strip_suffix("cm") {
        v.trim().parse::<f64>().ok().map(|n| n * (72.0 / 2.54))
    } else if let Some(v) = r.strip_suffix("mm") {
        v.trim().parse::<f64>().ok().map(|n| n * (72.0 / 25.4))
    } else if let Some(v) = r.strip_suffix("em") {
        v.trim()
            .parse::<f64>()
            .ok()
            .map(|n| n * f64::from(base_font_size_pt))
    } else if let Some(v) = r.strip_suffix("ex") {
        v.trim()
            .parse::<f64>()
            .ok()
            .map(|n| n * f64::from(base_font_size_pt) * 0.45)
    } else {
        None
    }
}

pub(crate) fn parse_table_dim(raw: &str, base_font_size_pt: f32) -> Option<TableDim> {
    let r = raw.trim();
    if let Some(num) = r
        .strip_suffix("\\linewidth")
        .or_else(|| r.strip_suffix("\\columnwidth"))
        .or_else(|| r.strip_suffix("\\textwidth"))
    {
        let n = num.trim();
        let frac = if n.is_empty() {
            1.0
        } else {
            n.parse::<f64>().ok()?
        };
        let clamped = frac.clamp(0.02, 2.0);
        return Some(TableDim::FracBp((clamped * 10_000.0).round() as u32));
    }
    if let Some(pt) = parse_dimension_pt_with_em(r, base_font_size_pt) {
        return Some(TableDim::PtDp((pt * 10.0).round().max(10.0) as u32));
    }
    None
}

fn parse_graphics_width(opts: &str, base_font_size_pt: f32) -> (Option<u32>, bool, Option<u32>) {
    for part in opts.split(',') {
        if let Some((k, v)) = part.split_once('=')
            && k.trim() == "width"
        {
            let v = v.trim();
            if let Some(num) = v.strip_suffix("\\textwidth") {
                let n = num.trim();
                let frac = if n.is_empty() {
                    1.0
                } else {
                    n.parse::<f64>().unwrap_or(1.0)
                }
                .clamp(0.05, 1.0);
                return (Some((frac * 10_000.0).round() as u32), true, None);
            }
            if let Some(num) = v
                .strip_suffix("\\linewidth")
                .or_else(|| v.strip_suffix("\\columnwidth"))
            {
                let n = num.trim();
                let frac = if n.is_empty() {
                    1.0
                } else {
                    n.parse::<f64>().unwrap_or(1.0)
                }
                .clamp(0.05, 1.0);
                return (Some((frac * 10_000.0).round() as u32), false, None);
            }
            if let Some(pt) = parse_dimension_pt_with_em(v, base_font_size_pt) {
                return (None, false, Some((pt * 10.0).round().max(10.0) as u32));
            }
        }
    }
    (None, false, None)
}

fn parse_named_color(name: &str) -> [u8; 4] {
    match name.trim().to_ascii_lowercase().as_str() {
        "red" => [200, 0, 0, 255],
        "green" => [0, 140, 0, 255],
        "blue" => [0, 60, 200, 255],
        "gray" | "grey" => [120, 120, 120, 255],
        "white" => [255, 255, 255, 255],
        "orange" => [220, 110, 0, 255],
        "purple" | "violet" => [130, 0, 160, 255],
        "cyan" => [0, 150, 180, 255],
        "magenta" => [180, 0, 140, 255],
        _ => [0, 0, 0, 255],
    }
}

fn font_size_factor(cmd: &str) -> f32 {
    match cmd {
        "tiny" => 0.5,
        "scriptsize" => 0.7,
        "footnotesize" => 0.8,
        "small" => 0.9,
        "normalsize" => 1.0,
        "large" => 1.2,
        "Large" => 1.44,
        "LARGE" => 1.728,
        "huge" => 2.074,
        "Huge" => 2.488,
        _ => 1.0,
    }
}

fn find_unescaped_char(src: &str, target: char) -> Option<usize> {
    let mut escaped = false;
    for (i, ch) in src.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if ch == '\\' {
            escaped = true;
            continue;
        }
        if ch == target {
            return Some(i);
        }
    }
    None
}

fn skip_ws_bytes(src: &str, mut pos: usize) -> usize {
    while let Some(ch) = src.get(pos..).and_then(|s| s.chars().next()) {
        if ch.is_whitespace() {
            pos += ch.len_utf8();
        } else {
            break;
        }
    }
    pos
}

fn classify_display_math_slice(trimmed: &str) -> (DisplayMathKind, bool, usize, usize) {
    if let Some(after) = trimmed.strip_prefix("$$") {
        let end = after
            .strip_suffix("$$")
            .map_or(trimmed.len(), |s| 2 + s.len());
        return (DisplayMathKind::Equation, false, 2, end);
    }
    if let Some(after) = trimmed.strip_prefix("\\[") {
        let end = after
            .strip_suffix("\\]")
            .map_or(trimmed.len(), |s| 2 + s.len());
        return (DisplayMathKind::Equation, false, 2, end);
    }
    if let Some(after_begin) = trimmed.strip_prefix("\\begin{")
        && let Some(name_end) = after_begin.find('}')
    {
        let env_name = after_begin[..name_end].trim();
        let mut body_start = "\\begin{".len() + name_end + 1;
        if let Some(after_opt) = trimmed.get(body_start..) {
            let tr = after_opt.trim_start();
            if tr.starts_with('[')
                && let Some(close) = tr.find(']')
            {
                body_start =
                    trimmed.len() - after_opt.len() + (after_opt.len() - tr.len()) + close + 1;
            }
        }
        // Skip column count argument on `\begin{alignat}{n}` / `alignat*`.
        if matches!(env_name, "alignat" | "alignat*")
            && let Some(after_arg) = trimmed.get(body_start..)
        {
            let tr = after_arg.trim_start();
            if tr.starts_with('{')
                && let Some(close) = tr.find('}')
            {
                body_start =
                    trimmed.len() - after_arg.len() + (after_arg.len() - tr.len()) + close + 1;
            }
        }
        let end_tag = format!("\\end{{{env_name}}}");
        let body_end = trimmed
            .get(body_start..)
            .and_then(|s| s.rfind(&end_tag))
            .map_or(trimmed.len(), |rel| body_start + rel);

        if matches!(
            env_name,
            "matrix"
                | "pmatrix"
                | "bmatrix"
                | "Bmatrix"
                | "vmatrix"
                | "Vmatrix"
                | "smallmatrix"
                | "cases"
        ) {
            // Preserve the outer `\begin{pmatrix}...\end{pmatrix}` so MathParser builds Matrix.
            return (DisplayMathKind::Equation, false, 0, trimmed.len());
        }

        let (kind, numbered) = match env_name {
            "align" | "eqnarray" | "flalign" | "alignat" => (DisplayMathKind::Align, true),
            "align*" | "eqnarray*" | "flalign*" | "alignat*" => (DisplayMathKind::Align, false),
            "gather" | "multline" => (DisplayMathKind::Gather, true),
            "gather*" | "multline*" => (DisplayMathKind::Gather, false),
            "equation" => (DisplayMathKind::Equation, true),
            _ => (DisplayMathKind::Equation, false),
        };
        return (kind, numbered, body_start, body_end);
    }

    (DisplayMathKind::Equation, false, 0, trimmed.len())
}

fn has_top_level_nonumber(src: &str) -> bool {
    let mut brace_depth = 0usize;
    let mut i = 0usize;
    while i < src.len() {
        let Some(rest) = src.get(i..) else {
            break;
        };
        match rest.as_bytes()[0] {
            b'{' => {
                brace_depth += 1;
                i += 1;
            }
            b'}' => {
                brace_depth = brace_depth.saturating_sub(1);
                i += 1;
            }
            b'\\' => {
                if brace_depth == 0
                    && (rest.starts_with("\\nonumber") || rest.starts_with("\\notag"))
                {
                    let cmd_len = if rest.starts_with("\\nonumber") { 9 } else { 6 };
                    let next_is_alpha = rest
                        .as_bytes()
                        .get(cmd_len)
                        .is_some_and(|b| b.is_ascii_alphabetic());
                    if !next_is_alpha {
                        return true;
                    }
                }
                i += 1;
            }
            _ => {
                i += rest.chars().next().map_or(1, char::len_utf8);
            }
        }
    }
    false
}
