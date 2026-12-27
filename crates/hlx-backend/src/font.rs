use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};

use hlx_scene::{
    ContentHash, FontDescriptor, FontId, FontStyle, PositionedGlyph, ResourceRegistry,
};
use rustybuzz::{Face as BuzzFace, UnicodeBuffer, shape};
use ttf_parser::Face as TtfFace;

use crate::error::BackendError;

/// Standard logical font slots used by the pure-Rust LaTeX frontend.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum FontSlot {
    /// Upright serif body font.
    SerifRegular,
    /// Bold serif font (`\textbf`, headings).
    SerifBold,
    /// Italic serif font (`\textit`, `\emph`).
    SerifItalic,
    /// Bold italic serif font.
    SerifBoldItalic,
    /// Monospaced typewriter font (`\texttt`, `verbatim`).
    MonoRegular,
    /// Math font (regular + Greek + operators).
    MathRegular,
}

impl FontSlot {
    /// All built-in font slots in deterministic order.
    pub const ALL: [Self; 6] = [
        Self::SerifRegular,
        Self::SerifBold,
        Self::SerifItalic,
        Self::SerifBoldItalic,
        Self::MonoRegular,
        Self::MathRegular,
    ];

    fn family_name(self) -> &'static str {
        match self {
            Self::SerifRegular
            | Self::SerifBold
            | Self::SerifItalic
            | Self::SerifBoldItalic
            | Self::MathRegular => "DejaVu Serif",
            Self::MonoRegular => "DejaVu Sans Mono",
        }
    }

    fn postscript_name(self) -> &'static str {
        match self {
            Self::SerifRegular | Self::MathRegular => "DejaVuSerif",
            Self::SerifBold => "DejaVuSerif-Bold",
            Self::SerifItalic => "DejaVuSerif-Italic",
            Self::SerifBoldItalic => "DejaVuSerif-BoldItalic",
            Self::MonoRegular => "DejaVuSansMono",
        }
    }

    fn style(self) -> FontStyle {
        match self {
            Self::SerifItalic | Self::SerifBoldItalic => FontStyle::Italic,
            _ => FontStyle::Normal,
        }
    }

    fn weight(self) -> u16 {
        match self {
            Self::SerifBold | Self::SerifBoldItalic => 700,
            _ => 400,
        }
    }
}

/// Basic font metrics extracted from a loaded OpenType/TrueType binary.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FontMetricsInfo {
    /// Units per em from the `head` table.
    pub units_per_em: u16,
    /// Ascender normalized to `1.0 pt` em size.
    pub ascender_ratio: f32,
    /// Descender normalized to `1.0 pt` em size (typically negative).
    pub descender_ratio: f32,
    /// Line gap normalized to `1.0 pt` em size.
    pub line_gap_ratio: f32,
    /// Approximate space advance normalized to `1.0 pt` em size.
    pub space_ratio: f32,
}

impl Eq for FontMetricsInfo {}

impl std::hash::Hash for FontMetricsInfo {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.units_per_em.hash(state);
        canonical_f32(self.ascender_ratio).to_bits().hash(state);
        canonical_f32(self.descender_ratio).to_bits().hash(state);
        canonical_f32(self.line_gap_ratio).to_bits().hash(state);
        canonical_f32(self.space_ratio).to_bits().hash(state);
    }
}

impl FontMetricsInfo {
    /// Computes the ascender in points at `font_size_pt`.
    #[must_use]
    pub fn ascender_pt(self, font_size_pt: f32) -> f32 {
        self.ascender_ratio * font_size_pt
    }

    /// Computes the descender magnitude (positive) in points at `font_size_pt`.
    #[must_use]
    pub fn descender_mag_pt(self, font_size_pt: f32) -> f32 {
        (-self.descender_ratio).max(0.0) * font_size_pt
    }

    /// Computes a natural line height in points at `font_size_pt`.
    #[must_use]
    pub fn line_height_pt(self, font_size_pt: f32) -> f32 {
        ((self.ascender_ratio - self.descender_ratio + self.line_gap_ratio).max(1.15))
            * font_size_pt
    }
}

/// Output of shaping a text segment via `rustybuzz`.
#[derive(Debug, Clone, PartialEq)]
pub struct ShapedRun {
    /// Positioned glyphs in visual order.
    pub glyphs: Vec<PositionedGlyph>,
    /// Total horizontal advance width in points.
    pub total_advance_pt: f32,
}

/// Shared OpenType/TrueType font bytes keyed by deterministic `blake3` [`ContentHash`] so
/// `comemo` validates cached calls in `O(1)` time without re-hashing full font binaries.
#[derive(Debug, Clone)]
pub struct FontBytes {
    /// Deterministic `blake3` digest of `bytes`.
    pub hash: ContentHash,
    /// Shared immutable font binary bytes.
    pub bytes: Arc<[u8]>,
}

impl FontBytes {
    /// Constructs a [`FontBytes`] wrapper computing the `blake3` hash once.
    #[must_use]
    pub fn new(bytes: Arc<[u8]>) -> Self {
        let hash = ContentHash::hash_bytes(&bytes);
        Self { hash, bytes }
    }

    /// Creates a [`FontBytes`] from a precomputed hash and shared byte buffer.
    #[must_use]
    pub fn from_parts(hash: ContentHash, bytes: Arc<[u8]>) -> Self {
        Self { hash, bytes }
    }

    /// Borrows the underlying raw font byte slice.
    #[must_use]
    pub fn as_slice(&self) -> &[u8] {
        &self.bytes
    }
}

impl PartialEq for FontBytes {
    fn eq(&self, other: &Self) -> bool {
        self.hash == other.hash
    }
}

impl Eq for FontBytes {}

impl std::hash::Hash for FontBytes {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.hash.hash(state);
    }
}

#[derive(Debug, Clone)]
struct LoadedFont {
    id: FontId,
    bytes: FontBytes,
    metrics: FontMetricsInfo,
}

/// Manages built-in deterministic OpenType fonts and optional caller-supplied overrides.
#[derive(Debug, Clone)]
pub struct FontStore {
    slots: BTreeMap<FontSlot, FontId>,
    by_id: BTreeMap<FontId, LoadedFont>,
    fast: Vec<Option<LoadedFont>>,
}

impl FontStore {
    /// Creates a [`FontStore`] populated with the deterministic built-in TrueType fonts,
    /// registering them into `resources`.
    pub fn with_defaults(resources: &mut ResourceRegistry) -> Result<Self, BackendError> {
        let mut store = Self {
            slots: BTreeMap::new(),
            by_id: BTreeMap::new(),
            fast: Vec::new(),
        };
        for slot in FontSlot::ALL {
            let bytes = builtin_font_bytes(slot);
            store.register_slot_bytes(slot, bytes, resources)?;
        }
        Ok(store)
    }

    /// Overrides `slot` with caller-supplied OpenType/TrueType font bytes.
    pub fn register_font_bytes(
        &mut self,
        slot: FontSlot,
        bytes: impl Into<Arc<[u8]>>,
        resources: &mut ResourceRegistry,
    ) -> Result<FontId, BackendError> {
        self.register_slot_bytes(slot, bytes.into(), resources)
    }

    fn register_slot_bytes(
        &mut self,
        slot: FontSlot,
        bytes: Arc<[u8]>,
        resources: &mut ResourceRegistry,
    ) -> Result<FontId, BackendError> {
        let metrics = extract_font_metrics(&bytes)?;
        let hash = ContentHash::hash_bytes(&bytes);
        let desc = FontDescriptor {
            family_name: slot.family_name().to_owned(),
            postscript_name: slot.postscript_name().to_owned(),
            style: slot.style(),
            weight: slot.weight(),
            content_hash: hash,
            units_per_em: metrics.units_per_em,
        };
        let id = resources.register_font(desc)?;
        let loaded = LoadedFont {
            id,
            bytes: FontBytes::from_parts(hash, bytes),
            metrics,
        };
        self.slots.insert(slot, id);
        self.by_id.insert(id, loaded.clone());
        let idx = id.as_u32() as usize;
        if idx < 64 {
            if self.fast.len() <= idx {
                self.fast.resize(idx + 1, None);
            }
            self.fast[idx] = Some(loaded);
        }
        Ok(id)
    }

    /// Looks up the [`FontId`] bound to `slot`.
    #[must_use]
    pub fn font_id(&self, slot: FontSlot) -> FontId {
        self.slots
            .get(&slot)
            .copied()
            .unwrap_or_else(|| FontId::from_raw(0))
    }

    /// Returns the content-hashed OpenType bytes for `font_id`.
    #[must_use]
    pub fn bytes(&self, font_id: FontId) -> Option<FontBytes> {
        if let Some(Some(f)) = self.fast.get(font_id.as_u32() as usize) {
            return Some(f.bytes.clone());
        }
        self.by_id.get(&font_id).map(|f| f.bytes.clone())
    }

    /// Returns extracted normalized metrics for `font_id`.
    #[must_use]
    pub fn metrics(&self, font_id: FontId) -> Option<FontMetricsInfo> {
        if let Some(Some(f)) = self.fast.get(font_id.as_u32() as usize) {
            return Some(f.metrics);
        }
        self.by_id.get(&font_id).map(|f| f.metrics)
    }

    /// Returns all registered `(FontId, metrics)` pairs.
    pub fn loaded_ids(&self) -> impl Iterator<Item = FontId> + '_ {
        self.by_id.values().map(|f| f.id)
    }
}

/// Extracts basic metrics from raw OpenType/TrueType bytes via `ttf-parser`.
pub fn extract_font_metrics(font_bytes: &[u8]) -> Result<FontMetricsInfo, BackendError> {
    let face = TtfFace::parse(font_bytes, 0)
        .map_err(|err| BackendError::FontError(format!("failed to parse font: {err}")))?;
    let upem = face.units_per_em();
    if upem == 0 {
        return Err(BackendError::FontError("font units_per_em is zero".into()));
    }
    let upem_f = f32::from(upem);
    let ascender_ratio = f32::from(face.ascender()) / upem_f;
    let descender_ratio = f32::from(face.descender()) / upem_f;
    let line_gap_ratio = f32::from(face.line_gap()).max(0.0) / upem_f;
    let space_ratio = face
        .glyph_index(' ')
        .and_then(|gid| face.glyph_hor_advance(gid))
        .map_or(0.28, |adv| f32::from(adv) / upem_f);

    Ok(FontMetricsInfo {
        units_per_em: upem,
        ascender_ratio,
        descender_ratio,
        line_gap_ratio,
        space_ratio,
    })
}

/// Returns the glyph that `font_bytes` maps U+0020 to, or `0` when the font has none.
#[must_use]
pub(crate) fn space_glyph_id(font_bytes: &[u8]) -> u32 {
    TtfFace::parse(font_bytes, 0)
        .ok()
        .and_then(|face| face.glyph_index(' '))
        .map_or(0, |gid| u32::from(gid.0))
}

/// Shapes `text` using `rustybuzz` with kerning and standard ligatures (`fi`, `fl`, `ff`, etc.).
///
/// Returns positioned glyphs in PDF User Space points (`+y` down) with exact Unicode cluster
/// mappings and `-0.0` canonicalized to `+0.0`.
#[must_use]
pub fn shape_text_run(font_bytes: &[u8], font_size_pt: f32, text: &str) -> ShapedRun {
    if text.is_empty() || !font_size_pt.is_finite() || font_size_pt <= 0.0 {
        return ShapedRun {
            glyphs: Vec::new(),
            total_advance_pt: 0.0,
        };
    }

    let Some(face) = BuzzFace::from_slice(font_bytes, 0) else {
        return fallback_shape(font_size_pt, text);
    };
    let upem = face.units_per_em().max(1) as f32;
    let scale = font_size_pt / upem;

    let mut buffer = UnicodeBuffer::new();
    buffer.push_str(text);
    buffer.guess_segment_properties();
    let output = shape(&face, &[], buffer);
    let infos = output.glyph_infos();
    let positions = output.glyph_positions();

    // Precompute cluster byte boundaries so each glyph gets its exact Unicode cluster slice.
    let len = text.len();
    let mut glyphs = Vec::with_capacity(infos.len());
    let mut total_advance_pt: f32 = 0.0;

    for (i, (info, pos)) in infos.iter().zip(positions.iter()).enumerate() {
        let start = (info.cluster as usize).min(len);
        let next_cluster = infos
            .get(i + 1)
            .map_or(len, |next| (next.cluster as usize).min(len));
        let (cluster_start, cluster_end) = if start <= next_cluster {
            (start, next_cluster)
        } else {
            (next_cluster, start)
        };
        let unicode_cluster = text
            .get(cluster_start..cluster_end)
            .unwrap_or("")
            .to_owned();

        let x_advance = canonical_f32((pos.x_advance as f32) * scale);
        let x_offset = canonical_f32((pos.x_offset as f32) * scale);
        // HarfBuzz Y offset is Y-up; scene space is Y-down.
        let y_offset = canonical_f32(-(pos.y_offset as f32) * scale);
        total_advance_pt += x_advance;

        glyphs.push(PositionedGlyph {
            glyph_id: info.glyph_id,
            x_advance,
            x_offset,
            y_offset,
            unicode_cluster,
        });
    }

    ShapedRun {
        glyphs,
        total_advance_pt: canonical_f32(total_advance_pt),
    }
}

fn fallback_shape(font_size_pt: f32, text: &str) -> ShapedRun {
    let mut glyphs = Vec::with_capacity(text.len());
    let mut total = 0.0f32;
    for ch in text.chars() {
        let adv = canonical_f32(font_size_pt * if ch == ' ' { 0.28 } else { 0.52 });
        total += adv;
        glyphs.push(PositionedGlyph {
            glyph_id: 0,
            x_advance: adv,
            x_offset: 0.0,
            y_offset: 0.0,
            unicode_cluster: ch.to_string(),
        });
    }
    ShapedRun {
        glyphs,
        total_advance_pt: canonical_f32(total),
    }
}

#[inline]
fn canonical_f32(v: f32) -> f32 {
    if !v.is_finite() || v == 0.0 { 0.0 } else { v }
}

const DEJAVU_SERIF_REGULAR: &[u8] = include_bytes!("../assets/DejaVuSerif.ttf");
const DEJAVU_SERIF_BOLD: &[u8] = include_bytes!("../assets/DejaVuSerif-Bold.ttf");
const DEJAVU_SERIF_ITALIC: &[u8] = include_bytes!("../assets/DejaVuSerif-Italic.ttf");
const DEJAVU_SERIF_BOLD_ITALIC: &[u8] = include_bytes!("../assets/DejaVuSerif-BoldItalic.ttf");
const DEJAVU_SANS_MONO_REGULAR: &[u8] = include_bytes!("../assets/DejaVuSansMono.ttf");

/// Returns cached deterministic built-in TrueType bytes for `slot`.
#[must_use]
pub fn builtin_font_bytes(slot: FontSlot) -> Arc<[u8]> {
    static SERIF_REG: OnceLock<Arc<[u8]>> = OnceLock::new();
    static SERIF_BOLD: OnceLock<Arc<[u8]>> = OnceLock::new();
    static SERIF_ITAL: OnceLock<Arc<[u8]>> = OnceLock::new();
    static SERIF_BOLD_ITAL: OnceLock<Arc<[u8]>> = OnceLock::new();
    static MONO_REG: OnceLock<Arc<[u8]>> = OnceLock::new();

    let (cell, raw) = match slot {
        FontSlot::SerifRegular | FontSlot::MathRegular => (&SERIF_REG, DEJAVU_SERIF_REGULAR),
        FontSlot::SerifBold => (&SERIF_BOLD, DEJAVU_SERIF_BOLD),
        FontSlot::SerifItalic => (&SERIF_ITAL, DEJAVU_SERIF_ITALIC),
        FontSlot::SerifBoldItalic => (&SERIF_BOLD_ITAL, DEJAVU_SERIF_BOLD_ITALIC),
        FontSlot::MonoRegular => (&MONO_REG, DEJAVU_SANS_MONO_REGULAR),
    };

    Arc::clone(cell.get_or_init(|| Arc::from(raw)))
}
