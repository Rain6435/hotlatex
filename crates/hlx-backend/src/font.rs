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
            Self::SerifRegular | Self::SerifBold | Self::SerifItalic | Self::SerifBoldItalic => {
                "HLX Roman"
            }
            Self::MonoRegular => "HLX Mono",
            Self::MathRegular => "HLX Math",
        }
    }

    fn postscript_name(self) -> &'static str {
        match self {
            Self::SerifRegular => "HLXRoman-Regular",
            Self::SerifBold => "HLXRoman-Bold",
            Self::SerifItalic => "HLXRoman-Italic",
            Self::SerifBoldItalic => "HLXRoman-BoldItalic",
            Self::MonoRegular => "HLXMono-Regular",
            Self::MathRegular => "HLXMath-Regular",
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

    fn is_mono(self) -> bool {
        matches!(self, Self::MonoRegular)
    }

    fn is_bold(self) -> bool {
        matches!(self, Self::SerifBold | Self::SerifBoldItalic)
    }

    fn is_italic(self) -> bool {
        matches!(self, Self::SerifItalic | Self::SerifBoldItalic)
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

/// Returns cached deterministic built-in TrueType bytes for `slot`.
#[must_use]
pub fn builtin_font_bytes(slot: FontSlot) -> Arc<[u8]> {
    static SERIF_REG: OnceLock<Arc<[u8]>> = OnceLock::new();
    static SERIF_BOLD: OnceLock<Arc<[u8]>> = OnceLock::new();
    static SERIF_ITAL: OnceLock<Arc<[u8]>> = OnceLock::new();
    static SERIF_BOLD_ITAL: OnceLock<Arc<[u8]>> = OnceLock::new();
    static MONO_REG: OnceLock<Arc<[u8]>> = OnceLock::new();
    static MATH_REG: OnceLock<Arc<[u8]>> = OnceLock::new();

    let cell = match slot {
        FontSlot::SerifRegular => &SERIF_REG,
        FontSlot::SerifBold => &SERIF_BOLD,
        FontSlot::SerifItalic => &SERIF_ITAL,
        FontSlot::SerifBoldItalic => &SERIF_BOLD_ITAL,
        FontSlot::MonoRegular => &MONO_REG,
        FontSlot::MathRegular => &MATH_REG,
    };

    Arc::clone(cell.get_or_init(|| Arc::from(synthesize_ttf(slot))))
}

// ---------------------------------------------------------------------------
// Deterministic pure-Rust TrueType synthesizer with `kern` + `GSUB` ligatures
// ---------------------------------------------------------------------------

const UNITS_PER_EM: u16 = 1000;

/// Extra non-ASCII BMP characters included in the built-in font repertoire.
const EXTRA_CHARS: &[char] = &[
    // Latin-1 accents / punctuation
    '\u{00A0}', // NBSP
    '\u{00A7}', // §
    '\u{00B0}', // °
    '\u{00B1}', // ±
    '\u{00B7}', // ·
    '\u{00D7}', // ×
    '\u{00F7}', // ÷
    '\u{00E9}', // é
    '\u{00E8}', // è
    '\u{00EA}', // ê
    '\u{00E0}', // à
    '\u{00E1}', // á
    '\u{00E4}', // ä
    '\u{00F6}', // ö
    '\u{00FC}', // ü
    '\u{00DF}', // ß
    '\u{00E7}', // ç
    '\u{00F1}', // ñ
    // Typographic punctuation
    '\u{2013}', // – en-dash
    '\u{2014}', // — em-dash
    '\u{2018}', // ‘
    '\u{2019}', // ’
    '\u{201C}', // “
    '\u{201D}', // ”
    '\u{2020}', // †
    '\u{2022}', // •
    '\u{2026}', // …
    // Standard ligatures (targeted by GSUB)
    '\u{FB00}', // ff
    '\u{FB01}', // fi
    '\u{FB02}', // fl
    '\u{FB03}', // ffi
    '\u{FB04}', // ffl
    // Greek uppercase
    '\u{0393}', // Γ
    '\u{0394}', // Δ
    '\u{0398}', // Θ
    '\u{039B}', // Λ
    '\u{039E}', // Ξ
    '\u{03A0}', // Π
    '\u{03A3}', // Σ
    '\u{03A5}', // Υ
    '\u{03A6}', // Φ
    '\u{03A8}', // Ψ
    '\u{03A9}', // Ω
    // Greek lowercase + variants
    '\u{03B1}', // α
    '\u{03B2}', // β
    '\u{03B3}', // γ
    '\u{03B4}', // δ
    '\u{03B5}', // ε
    '\u{03B6}', // ζ
    '\u{03B7}', // η
    '\u{03B8}', // θ
    '\u{03B9}', // ι
    '\u{03BA}', // κ
    '\u{03BB}', // λ
    '\u{03BC}', // μ
    '\u{03BD}', // ν
    '\u{03BE}', // ξ
    '\u{03BF}', // ο
    '\u{03C0}', // π
    '\u{03C1}', // ρ
    '\u{03C2}', // ς
    '\u{03C3}', // σ
    '\u{03C4}', // τ
    '\u{03C5}', // υ
    '\u{03C6}', // φ
    '\u{03C7}', // χ
    '\u{03C8}', // ψ
    '\u{03C9}', // ω
    '\u{03D1}', // ϑ
    '\u{03D5}', // ϕ
    '\u{03F1}', // ϱ
    '\u{03F5}', // ϵ
    // Math operators & relations
    '\u{2190}', // ←
    '\u{2192}', // →
    '\u{2194}', // ↔
    '\u{21D0}', // ⇐
    '\u{21D2}', // ⇒
    '\u{21D4}', // ⇔
    '\u{2200}', // ∀
    '\u{2202}', // ∂
    '\u{2203}', // ∃
    '\u{2205}', // ∅
    '\u{2207}', // ∇
    '\u{2208}', // ∈
    '\u{2209}', // ∉
    '\u{220F}', // ∏
    '\u{2211}', // ∑
    '\u{2212}', // −
    '\u{221A}', // √
    '\u{221D}', // ∝
    '\u{221E}', // ∞
    '\u{2227}', // ∧
    '\u{2228}', // ∨
    '\u{2229}', // ∩
    '\u{222A}', // ∪
    '\u{222B}', // ∫
    '\u{223C}', // ∼
    '\u{2248}', // ≈
    '\u{2260}', // ≠
    '\u{2261}', // ≡
    '\u{2264}', // ≤
    '\u{2265}', // ≥
    '\u{2282}', // ⊂
    '\u{2283}', // ⊃
    '\u{2286}', // ⊆
    '\u{2287}', // ⊇
    '\u{22A4}', // ⊤
    '\u{22A5}', // ⊥
    '\u{22C5}', // ⋅
    '\u{2032}', // ′
];

fn advance_for_char(slot: FontSlot, ch: char) -> u16 {
    if slot.is_mono() {
        return 600;
    }
    let base: u16 = match ch {
        ' ' | '\u{00A0}' => 260,
        'i' | 'l' | 'I' | '!' | '|' | '.' | ',' | ':' | ';' | '\'' | '`' => 278,
        'f' | 'j' | 'r' | 't' | '(' | ')' | '[' | ']' | '{' | '}' => 340,
        '-' | '\u{2013}' => 380,
        'm' | 'w' | 'M' | 'W' => 780,
        'A'..='Z' => 660,
        '0'..='9' => 500,
        '\u{FB00}' => 560, // ff
        '\u{FB01}' => 520, // fi
        '\u{FB02}' => 520, // fl
        '\u{FB03}' => 780, // ffi
        '\u{FB04}' => 780, // ffl
        '\u{2211}' | '\u{220F}' => 800,
        '\u{222B}' => 520,
        '\u{221E}' | '\u{2014}' | '\u{2026}' => 820,
        '\u{2264}' | '\u{2265}' | '\u{2260}' | '\u{2248}' | '\u{2261}' | '\u{2192}'
        | '\u{2190}' | '\u{21D2}' | '\u{21D0}' | '\u{21D4}' | '\u{2208}' | '\u{2209}'
        | '\u{2282}' | '\u{2286}' | '\u{2283}' | '\u{2287}' | '\u{2229}' | '\u{222A}' => 720,
        '\u{0391}'..='\u{03A9}' => 680,
        '\u{03B1}'..='\u{03C9}' | '\u{03D1}' | '\u{03D5}' | '\u{03F1}' | '\u{03F5}' => 540,
        _ => 480,
    };
    if slot.is_bold() {
        base.saturating_add(30)
    } else {
        base
    }
}

fn synthesize_ttf(slot: FontSlot) -> Vec<u8> {
    let mut chars: Vec<char> = (0x20u8..=0x7Eu8).map(char::from).collect();
    chars.extend_from_slice(EXTRA_CHARS);
    chars.sort_unstable();
    chars.dedup();

    // GID 0 = .notdef, GID 1..=chars.len() = characters.
    let mut char_to_gid: BTreeMap<u16, u16> = BTreeMap::new();
    let mut glyph_widths: Vec<u16> = Vec::with_capacity(chars.len() + 1);
    glyph_widths.push(500); // .notdef

    for (idx, &ch) in chars.iter().enumerate() {
        let gid = (idx + 1) as u16;
        char_to_gid.insert(ch as u16, gid);
        glyph_widths.push(advance_for_char(slot, ch));
    }

    let num_glyphs = glyph_widths.len() as u16;
    let ascender: i16 = 800;
    let descender: i16 = -200;
    let cap_height: i16 = 700;
    let italic_angle: i16 = if slot.is_italic() { -12 } else { 0 };
    let fixed_pitch: u32 = u32::from(slot.is_mono());
    let weight_class: u16 = slot.weight();
    let ps_name = slot.postscript_name();

    let mut tables: Vec<([u8; 4], Vec<u8>)> = Vec::new();

    // head (54 bytes)
    let mut head = vec![0u8; 54];
    head[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
    head[12..16].copy_from_slice(&0x5F0F_3CF5u32.to_be_bytes());
    head[18..20].copy_from_slice(&UNITS_PER_EM.to_be_bytes());
    head[36..38].copy_from_slice(&(-50i16).to_be_bytes()); // xMin
    head[38..40].copy_from_slice(&descender.to_be_bytes()); // yMin
    head[40..42].copy_from_slice(&900i16.to_be_bytes()); // xMax
    head[42..44].copy_from_slice(&ascender.to_be_bytes()); // yMax
    head[50..52].copy_from_slice(&0i16.to_be_bytes()); // indexToLocFormat = short
    tables.push((*b"head", head));

    // hhea (36 bytes)
    let mut hhea = vec![0u8; 36];
    hhea[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
    hhea[4..6].copy_from_slice(&ascender.to_be_bytes());
    hhea[6..8].copy_from_slice(&descender.to_be_bytes());
    hhea[8..10].copy_from_slice(&200i16.to_be_bytes()); // lineGap
    let max_adv = glyph_widths.iter().copied().max().unwrap_or(500);
    hhea[10..12].copy_from_slice(&max_adv.to_be_bytes());
    hhea[34..36].copy_from_slice(&num_glyphs.to_be_bytes());
    tables.push((*b"hhea", hhea));

    // maxp (32 bytes, version 1.0)
    let mut maxp = vec![0u8; 32];
    maxp[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
    maxp[4..6].copy_from_slice(&num_glyphs.to_be_bytes());
    tables.push((*b"maxp", maxp));

    // hmtx
    let mut hmtx = Vec::with_capacity(glyph_widths.len() * 4);
    for &w in &glyph_widths {
        hmtx.extend_from_slice(&w.to_be_bytes());
        hmtx.extend_from_slice(&0i16.to_be_bytes());
    }
    tables.push((*b"hmtx", hmtx));

    // loca (short) + minimal glyf (empty glyphs are valid)
    tables.push((*b"loca", vec![0u8; (glyph_widths.len() + 1) * 2]));
    tables.push((*b"glyf", vec![0u8; 4]));

    // OS/2 (version 4, 96 bytes)
    let mut os2 = vec![0u8; 96];
    os2[0..2].copy_from_slice(&4u16.to_be_bytes());
    os2[4..6].copy_from_slice(&weight_class.to_be_bytes());
    os2[68..70].copy_from_slice(&ascender.to_be_bytes());
    os2[70..72].copy_from_slice(&descender.to_be_bytes());
    os2[72..74].copy_from_slice(&200i16.to_be_bytes()); // sTypoLineGap
    os2[88..90].copy_from_slice(&cap_height.to_be_bytes());
    tables.push((*b"OS/2", os2));

    // post (version 3.0, 32 bytes)
    let mut post = vec![0u8; 32];
    post[0..4].copy_from_slice(&0x0003_0000u32.to_be_bytes());
    post[4..8].copy_from_slice(&(i32::from(italic_angle) << 16).to_be_bytes());
    post[12..16].copy_from_slice(&fixed_pitch.to_be_bytes());
    tables.push((*b"post", post));

    // name (PostScript name)
    tables.push((*b"name", build_name_table(ps_name)));

    // cmap (format 4 BMP)
    tables.push((*b"cmap", build_cmap_format4(&char_to_gid)));

    // kern (format 0) and GSUB (standard ligatures) for proportional fonts
    if !slot.is_mono() {
        tables.push((*b"kern", build_kern_table(&char_to_gid)));
        if let Some(gsub) = build_gsub_ligatures(&char_to_gid) {
            tables.push((*b"GSUB", gsub));
        }
    }

    tables.sort_by_key(|(tag, _)| *tag);

    let num_tables = tables.len() as u16;
    let header_size = 12 + tables.len() * 16;
    let mut out = Vec::new();
    out.extend_from_slice(&0x0001_0000u32.to_be_bytes());
    out.extend_from_slice(&num_tables.to_be_bytes());
    let max_pow2 = num_tables.next_power_of_two() / 2;
    let search_range = max_pow2 * 16;
    let entry_selector = max_pow2.trailing_zeros() as u16;
    let range_shift = num_tables * 16 - search_range;
    out.extend_from_slice(&search_range.to_be_bytes());
    out.extend_from_slice(&entry_selector.to_be_bytes());
    out.extend_from_slice(&range_shift.to_be_bytes());

    let mut offset = header_size;
    let mut body = Vec::new();
    for (tag, data) in &tables {
        let len = data.len();
        out.extend_from_slice(tag);
        out.extend_from_slice(&0u32.to_be_bytes());
        out.extend_from_slice(&(offset as u32).to_be_bytes());
        out.extend_from_slice(&(len as u32).to_be_bytes());
        body.extend_from_slice(data);
        let pad = (4 - (len % 4)) % 4;
        body.extend(std::iter::repeat_n(0u8, pad));
        offset += len + pad;
    }
    out.extend_from_slice(&body);
    out
}

fn build_name_table(ps_name: &str) -> Vec<u8> {
    let mut ps_utf16 = Vec::new();
    for unit in ps_name.encode_utf16() {
        ps_utf16.extend_from_slice(&unit.to_be_bytes());
    }
    let mut name = Vec::new();
    name.extend_from_slice(&0u16.to_be_bytes()); // format
    name.extend_from_slice(&1u16.to_be_bytes()); // count
    name.extend_from_slice(&18u16.to_be_bytes()); // stringOffset
    name.extend_from_slice(&3u16.to_be_bytes()); // platformID = Windows
    name.extend_from_slice(&1u16.to_be_bytes()); // encodingID = Unicode BMP
    name.extend_from_slice(&0x0409u16.to_be_bytes()); // languageID = en-US
    name.extend_from_slice(&6u16.to_be_bytes()); // nameID = PostScript name
    name.extend_from_slice(&(ps_utf16.len() as u16).to_be_bytes());
    name.extend_from_slice(&0u16.to_be_bytes());
    name.extend_from_slice(&ps_utf16);
    name
}

fn build_cmap_format4(char_to_gid: &BTreeMap<u16, u16>) -> Vec<u8> {
    let mut fmt4_entries: Vec<(u16, u16)> = char_to_gid.iter().map(|(&c, &g)| (c, g)).collect();
    fmt4_entries.sort_by_key(|&(cp, _)| cp);

    let seg_count = fmt4_entries.len() + 1;
    let seg_count_x2 = (seg_count * 2) as u16;
    let fmt4_len = 14 + 2 + seg_count * 8;
    let mut fmt4 = Vec::with_capacity(fmt4_len);
    fmt4.extend_from_slice(&4u16.to_be_bytes());
    fmt4.extend_from_slice(&(fmt4_len as u16).to_be_bytes());
    fmt4.extend_from_slice(&0u16.to_be_bytes());
    fmt4.extend_from_slice(&seg_count_x2.to_be_bytes());
    let max_pow2 = seg_count.next_power_of_two() / 2;
    let search_range = (max_pow2 * 2) as u16;
    let entry_selector = max_pow2.trailing_zeros() as u16;
    let range_shift = seg_count_x2 - search_range;
    fmt4.extend_from_slice(&search_range.to_be_bytes());
    fmt4.extend_from_slice(&entry_selector.to_be_bytes());
    fmt4.extend_from_slice(&range_shift.to_be_bytes());

    for &(cp, _) in &fmt4_entries {
        fmt4.extend_from_slice(&cp.to_be_bytes());
    }
    fmt4.extend_from_slice(&0xFFFFu16.to_be_bytes());
    fmt4.extend_from_slice(&0u16.to_be_bytes()); // reservedPad
    for &(cp, _) in &fmt4_entries {
        fmt4.extend_from_slice(&cp.to_be_bytes());
    }
    fmt4.extend_from_slice(&0xFFFFu16.to_be_bytes());
    for &(cp, gid) in &fmt4_entries {
        let delta = gid.wrapping_sub(cp) as i16;
        fmt4.extend_from_slice(&delta.to_be_bytes());
    }
    fmt4.extend_from_slice(&1i16.to_be_bytes());
    for _ in 0..seg_count {
        fmt4.extend_from_slice(&0u16.to_be_bytes());
    }

    let mut cmap = Vec::with_capacity(12 + fmt4.len());
    cmap.extend_from_slice(&0u16.to_be_bytes());
    cmap.extend_from_slice(&1u16.to_be_bytes());
    cmap.extend_from_slice(&3u16.to_be_bytes());
    cmap.extend_from_slice(&1u16.to_be_bytes());
    cmap.extend_from_slice(&12u32.to_be_bytes());
    cmap.extend_from_slice(&fmt4);
    cmap
}

fn build_kern_table(char_to_gid: &BTreeMap<u16, u16>) -> Vec<u8> {
    let raw_pairs: &[(char, char, i16)] = &[
        ('A', 'V', -80),
        ('A', 'W', -70),
        ('A', 'T', -60),
        ('T', 'o', -65),
        ('T', 'e', -60),
        ('T', 'a', -55),
        ('V', 'a', -70),
        ('V', 'o', -70),
        ('W', 'a', -55),
        ('Y', 'o', -65),
        ('L', 'T', -65),
        ('F', '.', -60),
    ];

    let mut pairs: Vec<(u16, u16, i16)> = raw_pairs
        .iter()
        .filter_map(|&(l, r, val)| {
            let lg = *char_to_gid.get(&(l as u16))?;
            let rg = *char_to_gid.get(&(r as u16))?;
            Some((lg, rg, val))
        })
        .collect();
    pairs.sort_by_key(|&(l, r, _)| (l, r));

    let n_pairs = pairs.len() as u16;
    let sub_fmt0_len = 8 + pairs.len() * 6;
    let subtable_len = (6 + sub_fmt0_len) as u16;

    let mut out = Vec::new();
    // kern table header (version 0, nTables 1)
    out.extend_from_slice(&0u16.to_be_bytes());
    out.extend_from_slice(&1u16.to_be_bytes());
    // subtable header
    out.extend_from_slice(&0u16.to_be_bytes()); // version 0
    out.extend_from_slice(&subtable_len.to_be_bytes());
    out.extend_from_slice(&1u16.to_be_bytes()); // coverage: horizontal, format 0
    // format 0 header
    let max_pow2 = if n_pairs == 0 {
        1
    } else {
        n_pairs.next_power_of_two() / 2
    }
    .max(1);
    let search_range = max_pow2 * 6;
    let entry_selector = max_pow2.trailing_zeros() as u16;
    let range_shift = n_pairs.saturating_mul(6).saturating_sub(search_range);
    out.extend_from_slice(&n_pairs.to_be_bytes());
    out.extend_from_slice(&search_range.to_be_bytes());
    out.extend_from_slice(&entry_selector.to_be_bytes());
    out.extend_from_slice(&range_shift.to_be_bytes());
    for (lg, rg, val) in pairs {
        out.extend_from_slice(&lg.to_be_bytes());
        out.extend_from_slice(&rg.to_be_bytes());
        out.extend_from_slice(&val.to_be_bytes());
    }
    out
}

/// Builds a minimal OpenType `GSUB` v1.0 table with standard `liga` substitutions:
/// `ffi`, `ffl`, `ff`, `fi`, `fl`.
fn build_gsub_ligatures(char_to_gid: &BTreeMap<u16, u16>) -> Option<Vec<u8>> {
    let g_f = *char_to_gid.get(&(b'f' as u16))?;
    let g_i = *char_to_gid.get(&(b'i' as u16))?;
    let g_l = *char_to_gid.get(&(b'l' as u16))?;
    let g_ff = *char_to_gid.get(&0xFB00u16)?;
    let g_fi = *char_to_gid.get(&0xFB01u16)?;
    let g_fl = *char_to_gid.get(&0xFB02u16)?;
    let g_ffi = *char_to_gid.get(&0xFB03u16)?;
    let g_ffl = *char_to_gid.get(&0xFB04u16)?;

    // Build Ligature records starting with 'f' (longest sequences first per OpenType spec).
    let ligs: &[(u16, &[u16])] = &[
        (g_ffi, &[g_f, g_i]),
        (g_ffl, &[g_f, g_l]),
        (g_ff, &[g_f]),
        (g_fi, &[g_i]),
        (g_fl, &[g_l]),
    ];

    let mut lig_tables: Vec<Vec<u8>> = Vec::with_capacity(ligs.len());
    for &(lig_glyph, comps) in ligs {
        let mut t = Vec::with_capacity(4 + comps.len() * 2);
        t.extend_from_slice(&lig_glyph.to_be_bytes());
        t.extend_from_slice(&((comps.len() + 1) as u16).to_be_bytes());
        for &c in comps {
            t.extend_from_slice(&c.to_be_bytes());
        }
        lig_tables.push(t);
    }

    let mut lig_set = Vec::new();
    lig_set.extend_from_slice(&(lig_tables.len() as u16).to_be_bytes());
    let mut lig_off = 2 + lig_tables.len() * 2;
    for t in &lig_tables {
        lig_set.extend_from_slice(&(lig_off as u16).to_be_bytes());
        lig_off += t.len();
    }
    for t in &lig_tables {
        lig_set.extend_from_slice(t);
    }

    // Coverage Format 1 for single glyph `g_f`.
    let coverage = [0u8, 1, 0, 1, (g_f >> 8) as u8, g_f as u8];

    // LigatureSubstFormat1 subtable.
    let mut subtable = Vec::new();
    subtable.extend_from_slice(&1u16.to_be_bytes()); // substFormat = 1
    let cov_off = 8u16;
    let lig_set_off = cov_off + coverage.len() as u16;
    subtable.extend_from_slice(&cov_off.to_be_bytes());
    subtable.extend_from_slice(&1u16.to_be_bytes()); // ligatureSetCount
    subtable.extend_from_slice(&lig_set_off.to_be_bytes());
    subtable.extend_from_slice(&coverage);
    subtable.extend_from_slice(&lig_set);

    // Lookup table (LookupType = 4 Ligature Substitution).
    let mut lookup = Vec::new();
    lookup.extend_from_slice(&4u16.to_be_bytes()); // lookupType
    lookup.extend_from_slice(&0u16.to_be_bytes()); // lookupFlag
    lookup.extend_from_slice(&1u16.to_be_bytes()); // subTableCount
    lookup.extend_from_slice(&8u16.to_be_bytes()); // subtableOffset
    lookup.extend_from_slice(&subtable);

    // LookupList
    let mut lookup_list = Vec::new();
    lookup_list.extend_from_slice(&1u16.to_be_bytes());
    lookup_list.extend_from_slice(&4u16.to_be_bytes());
    lookup_list.extend_from_slice(&lookup);

    // FeatureList ('liga' -> lookup 0)
    let mut feature_list = Vec::new();
    feature_list.extend_from_slice(&1u16.to_be_bytes()); // featureCount
    feature_list.extend_from_slice(b"liga");
    feature_list.extend_from_slice(&8u16.to_be_bytes()); // featureOffset
    feature_list.extend_from_slice(&0u16.to_be_bytes()); // featureParamsOffset
    feature_list.extend_from_slice(&1u16.to_be_bytes()); // lookupIndexCount
    feature_list.extend_from_slice(&0u16.to_be_bytes()); // lookupListIndex[0]

    // ScriptList ('DFLT' -> defaultLangSys -> feature 0)
    let mut script_list = Vec::new();
    script_list.extend_from_slice(&1u16.to_be_bytes()); // scriptCount
    script_list.extend_from_slice(b"DFLT");
    script_list.extend_from_slice(&8u16.to_be_bytes()); // scriptOffset
    // ScriptTable at 8
    script_list.extend_from_slice(&4u16.to_be_bytes()); // defaultLangSysOffset (8+4 = 12)
    script_list.extend_from_slice(&0u16.to_be_bytes()); // langSysCount
    // LangSysTable at 12
    script_list.extend_from_slice(&0u16.to_be_bytes()); // lookupOrderOffset
    script_list.extend_from_slice(&0xFFFFu16.to_be_bytes()); // requiredFeatureIndex
    script_list.extend_from_slice(&1u16.to_be_bytes()); // featureIndexCount
    script_list.extend_from_slice(&0u16.to_be_bytes()); // featureIndices[0]

    // GSUB header (v1.0 = 10 bytes)
    let script_off = 10u16;
    let feature_off = script_off + script_list.len() as u16;
    let lookup_off = feature_off + feature_list.len() as u16;

    let mut gsub = Vec::with_capacity(lookup_off as usize + lookup_list.len());
    gsub.extend_from_slice(&1u16.to_be_bytes()); // majorVersion
    gsub.extend_from_slice(&0u16.to_be_bytes()); // minorVersion
    gsub.extend_from_slice(&script_off.to_be_bytes());
    gsub.extend_from_slice(&feature_off.to_be_bytes());
    gsub.extend_from_slice(&lookup_off.to_be_bytes());
    gsub.extend_from_slice(&script_list);
    gsub.extend_from_slice(&feature_list);
    gsub.extend_from_slice(&lookup_list);
    Some(gsub)
}
