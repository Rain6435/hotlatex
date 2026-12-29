use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use hlx_scene::{
    ContentHash, FontId, FontResource, MAX_GROUP_DEPTH, PageScene, PositionedGlyph,
    ResourceRegistry, SceneItem, SceneKind,
};
use pdf_writer::Ref;
use ttf_parser::{Face, GlyphId, PlatformId, cmap::Format as CmapFormat, name_id};

use crate::allocator::ObjIdAllocator;
use crate::error::PdfError;

/// Number of indirect objects allocated for each unique live-mode font face.
pub const REFS_PER_LIVE_FONT: usize = 5;

/// Embedded OpenType/TrueType program format determining PDF CIDFont subtype.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FontProgramFormat {
    /// TrueType outlines (`glyf` table) → `/CIDFontType2` with `/FontFile2`.
    TrueType,
    /// OpenType CFF/CFF2 outlines (`CFF ` or `CFF2` table) → `/CIDFontType0` with `/FontFile3`.
    OpenTypeCff,
}

/// Compact encoding entry for a PDF CIDFont `/W` width array (ISO 32000-2 §9.7.4.3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CidWidthEntry {
    /// Inclusive range `start_cid..=end_cid` sharing a single glyph width in 1000-unit space.
    Range {
        /// First CID in the run.
        start_cid: u16,
        /// Last CID in the run (inclusive).
        end_cid: u16,
        /// Advance width in 1000-unit PDF glyph space.
        width: u16,
    },
    /// Contiguous list of individual widths beginning at `start_cid`.
    List {
        /// First CID in the list.
        start_cid: u16,
        /// Individual advance widths in 1000-unit PDF glyph space.
        widths: Vec<u16>,
    },
}

/// Stable PDF indirect object references assigned to a live-mode Type 0 composite font.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct LiveFontRefs {
    /// Type 0 composite font dictionary (`/Encoding /Identity-H`).
    pub font_ref: Ref,
    /// Descendant CIDFont dictionary (`CIDFontType2` or `CIDFontType0`).
    pub cid_font_ref: Ref,
    /// `/FontDescriptor` dictionary.
    pub descriptor_ref: Ref,
    /// Embedded full (unsubsetted) Flate-compressed font program stream.
    pub font_file_ref: Ref,
    /// Full Unicode `/ToUnicode` CMap stream.
    pub tounicode_ref: Ref,
}

/// Metrics and Unicode mapping extracted safely from an OpenType/TrueType binary via `ttf-parser`.
#[derive(Debug, Clone, PartialEq)]
pub struct ParsedFontMetrics {
    /// Outline format (`TrueType` vs `OpenTypeCff`).
    pub format: FontProgramFormat,
    /// Sanitized PostScript name suitable for PDF name objects.
    pub postscript_name: String,
    /// Font design units per em (`> 0`).
    pub units_per_em: u16,
    /// Total number of glyphs declared in `maxp`.
    pub glyph_count: u16,
    /// Font bounding box `[llx, lly, urx, ury]` scaled to 1000-unit PDF glyph space.
    pub font_bbox: [i32; 4],
    /// Typographic ascender scaled to 1000-unit PDF glyph space.
    pub ascent: i32,
    /// Typographic descender scaled to 1000-unit PDF glyph space.
    pub descent: i32,
    /// Cap height scaled to 1000-unit PDF glyph space.
    pub cap_height: i32,
    /// Italic slant angle in degrees (finite, `-0.0` canonicalized to `+0.0`).
    pub italic_angle: f32,
    /// Estimated dominant vertical stem thickness (`/StemV`).
    pub stem_v: i32,
    /// PDF `/FontDescriptor` `/Flags` bitfield (ISO 32000-2 §9.8.2).
    pub flags: u32,
    /// Default advance width (`/DW`) in 1000-unit PDF glyph space.
    pub default_width: u16,
    /// Advance widths indexed by glyph ID (0..`glyph_count`), scaled to 1000-unit PDF space.
    pub glyph_widths: Vec<u16>,
    /// Deterministic reverse mapping from non-zero GID to Unicode scalar value for `/ToUnicode`.
    pub gid_to_unicode: BTreeMap<u16, char>,
}

impl ParsedFontMetrics {
    /// Safely parses `font_bytes` into PDF-ready metrics without `unsafe` or panics.
    pub fn parse(
        font_bytes: &[u8],
        fallback_postscript_name: Option<&str>,
        fallback_weight: Option<u16>,
        font_id: Option<FontId>,
    ) -> Result<Self, PdfError> {
        if font_bytes.is_empty() {
            return Err(PdfError::InvalidFont {
                font_id,
                reason: "font data is empty".to_string(),
            });
        }

        let face = Face::parse(font_bytes, 0).map_err(|err| PdfError::InvalidFont {
            font_id,
            reason: err.to_string(),
        })?;

        let units_per_em = face.units_per_em();
        if units_per_em == 0 {
            return Err(PdfError::InvalidFont {
                font_id,
                reason: "units_per_em is zero".to_string(),
            });
        }

        let tables = face.tables();
        let format = if tables.glyf.is_some() {
            FontProgramFormat::TrueType
        } else if tables.cff.is_some() || tables.cff2.is_some() {
            FontProgramFormat::OpenTypeCff
        } else {
            return Err(PdfError::InvalidFont {
                font_id,
                reason: "font contains neither glyf nor CFF/CFF2 outline tables".to_string(),
            });
        };

        let glyph_count = face.number_of_glyphs();
        let bbox = face.global_bounding_box();
        let font_bbox = [
            scale_to_pdf_units(i32::from(bbox.x_min), units_per_em),
            scale_to_pdf_units(i32::from(bbox.y_min), units_per_em),
            scale_to_pdf_units(i32::from(bbox.x_max), units_per_em),
            scale_to_pdf_units(i32::from(bbox.y_max), units_per_em),
        ];

        let ascent = scale_to_pdf_units(i32::from(face.ascender()), units_per_em);
        let descent = scale_to_pdf_units(i32::from(face.descender()), units_per_em);
        let cap_height = face
            .capital_height()
            .map(|h| scale_to_pdf_units(i32::from(h), units_per_em))
            .unwrap_or(ascent);

        let raw_angle = face.italic_angle();
        let italic_angle = if !raw_angle.is_finite() || raw_angle == 0.0 {
            0.0
        } else {
            raw_angle
        };

        // Bit 3 (4): Symbolic, Bit 1 (1): FixedPitch, Bit 7 (64): Italic.
        let mut flags: u32 = 4;
        if face.is_monospaced() {
            flags |= 1;
        }
        if face.is_italic() || italic_angle != 0.0 {
            flags |= 64;
        }

        let weight = fallback_weight.unwrap_or_else(|| if face.is_bold() { 700 } else { 400 });
        let stem_v = estimate_stem_v(weight);

        let mut glyph_widths = Vec::with_capacity(glyph_count as usize);
        for gid in 0..glyph_count {
            let adv = face
                .glyph_hor_advance(GlyphId(gid))
                .map(|w| scale_to_pdf_units_u16(w, units_per_em))
                .unwrap_or(0);
            glyph_widths.push(adv);
        }

        let default_width = most_frequent_width(&glyph_widths);

        let extracted_name = face
            .names()
            .into_iter()
            .filter(|n| n.name_id == name_id::POST_SCRIPT_NAME)
            .find_map(|n| n.to_string());
        let raw_name = extracted_name
            .as_deref()
            .or(fallback_postscript_name)
            .unwrap_or("HLXFont");
        let postscript_name = sanitize_pdf_name(raw_name);

        let gid_to_unicode = extract_gid_to_unicode(&face);

        Ok(Self {
            format,
            postscript_name,
            units_per_em,
            glyph_count,
            font_bbox,
            ascent,
            descent,
            cap_height,
            italic_angle,
            stem_v,
            flags,
            default_width,
            glyph_widths,
            gid_to_unicode,
        })
    }

    /// Encodes all glyph widths that differ from `default_width` into compact PDF `/W` entries.
    #[must_use]
    pub fn compact_w_array(&self) -> Vec<CidWidthEntry> {
        encode_compact_w_array(&self.glyph_widths, self.default_width)
    }

    /// Generates a deterministic ISO 32000-2 §9.10.3 `/ToUnicode` CMap stream for all mapped GIDs.
    ///
    /// Emits `beginbfchar` / `endbfchar` blocks capped at 100 entries per section and encodes
    /// Unicode code points above `U+FFFF` as UTF-16BE surrogate pairs.
    #[must_use]
    pub fn build_tounicode_cmap(&self) -> String {
        let texts: Vec<(u16, String)> = self
            .gid_to_unicode
            .iter()
            .map(|(&gid, ch)| (gid, ch.to_string()))
            .collect();
        write_tounicode_cmap(texts.iter().map(|(gid, text)| (*gid, text.as_str())))
    }
}

/// Live-session registration record for a single deduplicated font binary.
#[derive(Debug, Clone, PartialEq)]
pub struct LiveFontEntry {
    /// Content hash identifying the raw font bytes.
    pub content_hash: ContentHash,
    /// Stable PDF indirect object references allocated on first registration.
    pub refs: LiveFontRefs,
    /// Safely parsed OpenType/TrueType metrics and Unicode `cmap`.
    pub metrics: ParsedFontMetrics,
    /// What each glyph stands for on the first page that shows it. The font's own `cmap` lacks small
    /// capitals and ligatures, and names a glyph that has several characters by any of them.
    pub shown_texts: BTreeMap<u16, String>,
    /// `true` when `shown_texts` has news since the `/ToUnicode` stream was written.
    pub texts_changed: bool,
    /// `true` once the font dictionaries and full font stream have been emitted into a revision.
    pub emitted: bool,
}

impl LiveFontEntry {
    /// Remembers what a glyph stands for on the first page that shows it.
    fn record_text(&mut self, glyph_id: u32, text: &str) {
        let Ok(gid) = u16::try_from(glyph_id) else {
            return;
        };
        if gid == 0 || self.shown_texts.contains_key(&gid) {
            return;
        }
        let known = self.metrics.gid_to_unicode.get(&gid);
        let is_known = known.is_some_and(|ch| *text == *ch.encode_utf8(&mut [0; 4]));
        self.texts_changed |= !is_known;
        self.shown_texts.insert(gid, text.to_string());
    }

    /// Generates the `/ToUnicode` CMap: the font's own `cmap` and the texts seen on pages.
    #[must_use]
    pub fn build_tounicode_cmap(&self) -> String {
        let mut texts: BTreeMap<u16, String> = self
            .metrics
            .gid_to_unicode
            .iter()
            .map(|(&gid, ch)| (gid, ch.to_string()))
            .collect();
        texts.extend(self.shown_texts.iter().map(|(&gid, s)| (gid, s.clone())));
        write_tounicode_cmap(texts.iter().map(|(&gid, text)| (gid, text.as_str())))
    }
}

/// Two-mode live font registry (ISO 32000-2 §9.6–9.10).
///
/// Allocates stable indirect object references once per unique font `ContentHash`, tracks whether
/// each font has been emitted into the incremental PDF stream (preventing re-embedding on edits),
/// and maintains exact per-page glyph usage so `T07`'s Compactor can compute minimal subsets.
#[derive(Debug, Clone, Default)]
pub struct LiveFontRegistry {
    entries_by_hash: BTreeMap<ContentHash, LiveFontEntry>,
    id_to_hash: BTreeMap<FontId, ContentHash>,
    page_glyphs: BTreeMap<Ref, BTreeMap<FontId, BTreeSet<u32>>>,
    glyph_ref_counts: BTreeMap<FontId, BTreeMap<u32, usize>>,
}

impl LiveFontRegistry {
    /// Creates an empty [`LiveFontRegistry`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the deterministic PDF `/Resources /Font` entry name for `font_id` (e.g., `"F0"`).
    #[must_use]
    pub fn pdf_resource_name(font_id: FontId) -> String {
        format!("F{}", font_id.as_u32())
    }

    /// Registers a font resource and its raw OpenType/TrueType bytes.
    ///
    /// If `resource.content_hash` is already registered, reuses the existing [`LiveFontEntry`]
    /// without allocating new object IDs or resetting `emitted`.
    /// Malformed font bytes are rejected **before** allocating any object IDs.
    pub fn register_font(
        &mut self,
        resource: &FontResource,
        font_bytes: &[u8],
        alloc: &mut ObjIdAllocator,
    ) -> Result<&LiveFontEntry, PdfError> {
        resource.validate()?;
        let hash = resource.content_hash;

        if self.entries_by_hash.contains_key(&hash) {
            self.id_to_hash.insert(resource.id, hash);
            return self
                .entries_by_hash
                .get(&hash)
                .ok_or(PdfError::UnknownFontHash { content_hash: hash });
        }

        // Parse and validate before consuming object IDs so errors leave allocator untouched.
        let metrics = ParsedFontMetrics::parse(
            font_bytes,
            Some(&resource.postscript_name),
            Some(resource.weight),
            Some(resource.id),
        )?;

        if alloc.remaining() < REFS_PER_LIVE_FONT {
            return Err(PdfError::ObjectIdExhausted);
        }

        let refs = LiveFontRefs {
            font_ref: alloc.alloc()?,
            cid_font_ref: alloc.alloc()?,
            descriptor_ref: alloc.alloc()?,
            font_file_ref: alloc.alloc()?,
            tounicode_ref: alloc.alloc()?,
        };

        self.id_to_hash.insert(resource.id, hash);
        self.entries_by_hash.insert(
            hash,
            LiveFontEntry {
                content_hash: hash,
                refs,
                metrics,
                shown_texts: BTreeMap::new(),
                texts_changed: false,
                emitted: false,
            },
        );
        self.entries_by_hash
            .get(&hash)
            .ok_or(PdfError::UnknownFontHash { content_hash: hash })
    }

    /// Looks up `font_id` in `resources` and registers it via [`Self::register_font`].
    pub fn register_from_scene(
        &mut self,
        font_id: FontId,
        resources: &ResourceRegistry,
        font_bytes: &[u8],
        alloc: &mut ObjIdAllocator,
    ) -> Result<&LiveFontEntry, PdfError> {
        let resource = resources
            .font(font_id)
            .ok_or(PdfError::UnknownFont { font_id })?;
        self.register_font(resource, font_bytes, alloc)
    }

    /// Looks up a registered font entry by [`FontId`].
    #[must_use]
    pub fn get(&self, font_id: FontId) -> Option<&LiveFontEntry> {
        let hash = self.id_to_hash.get(&font_id)?;
        self.entries_by_hash.get(hash)
    }

    /// Looks up a registered font entry by [`ContentHash`].
    #[must_use]
    pub fn get_by_hash(&self, content_hash: ContentHash) -> Option<&LiveFontEntry> {
        self.entries_by_hash.get(&content_hash)
    }

    /// Returns the allocated PDF object references for `font_id`, if registered.
    #[must_use]
    pub fn refs(&self, font_id: FontId) -> Option<LiveFontRefs> {
        self.get(font_id).map(|entry| entry.refs)
    }

    /// Returns all fonts not yet emitted, sorted deterministically by `font_ref`.
    #[must_use]
    pub fn pending_fonts(&self) -> Vec<&LiveFontEntry> {
        let mut pending: Vec<&LiveFontEntry> = self
            .entries_by_hash
            .values()
            .filter(|entry| !entry.emitted)
            .collect();
        pending.sort_by_key(|entry| entry.refs.font_ref);
        pending
    }

    /// Marks the font identified by `content_hash` as emitted into the incremental PDF stream.
    pub fn mark_emitted(&mut self, content_hash: ContentHash) -> Result<(), PdfError> {
        let entry = self
            .entries_by_hash
            .get_mut(&content_hash)
            .ok_or(PdfError::UnknownFontHash { content_hash })?;
        entry.emitted = true;
        entry.texts_changed = false;
        Ok(())
    }

    /// Marks the font identified by `font_id` as emitted into the incremental PDF stream.
    pub fn mark_font_emitted(&mut self, font_id: FontId) -> Result<(), PdfError> {
        let hash = *self
            .id_to_hash
            .get(&font_id)
            .ok_or(PdfError::UnknownFont { font_id })?;
        self.mark_emitted(hash)
    }

    /// Marks all currently registered fonts as emitted.
    pub fn mark_all_emitted(&mut self) {
        for entry in self.entries_by_hash.values_mut() {
            entry.emitted = true;
            entry.texts_changed = false;
        }
    }

    /// Collects the texts of the glyphs on `page`.
    pub fn record_shown_texts(&mut self, page: &PageScene) -> Result<(), PdfError> {
        self.collect_shown_texts(&page.items, 0)
    }

    fn collect_shown_texts(&mut self, items: &[SceneItem], depth: usize) -> Result<(), PdfError> {
        if depth > MAX_GROUP_DEPTH {
            return Err(PdfError::Scene(hlx_scene::SceneError::NestingTooDeep {
                max_depth: MAX_GROUP_DEPTH,
            }));
        }
        for item in items {
            match &item.kind {
                SceneKind::GlyphRun(run) => {
                    if let Some(entry) = self
                        .id_to_hash
                        .get(&run.font)
                        .and_then(|hash| self.entries_by_hash.get_mut(hash))
                    {
                        for (glyph, text) in own_texts(&run.glyphs) {
                            entry.record_text(glyph, text);
                        }
                    }
                }
                SceneKind::Group(group) => self.collect_shown_texts(&group.children, depth + 1)?,
                SceneKind::Path(_) | SceneKind::Image(_) | SceneKind::LinkAnnotation(_) => {}
            }
        }
        Ok(())
    }

    /// Returns written fonts whose `/ToUnicode` stream lacks texts found since, sorted by
    /// `font_ref`.
    #[must_use]
    pub fn fonts_with_new_texts(&self) -> Vec<&LiveFontEntry> {
        let mut fonts: Vec<&LiveFontEntry> = self
            .entries_by_hash
            .values()
            .filter(|entry| entry.emitted && entry.texts_changed)
            .collect();
        fonts.sort_by_key(|entry| entry.refs.font_ref);
        fonts
    }

    /// Extracts all glyph IDs used on `page` and replaces the tracked usage for `page_ref`.
    pub fn record_page_usage(&mut self, page_ref: Ref, page: &PageScene) -> Result<(), PdfError> {
        let mut glyphs_by_font: BTreeMap<FontId, BTreeSet<u32>> = BTreeMap::new();
        collect_page_glyphs(&page.items, &mut glyphs_by_font, 0)?;
        self.record_page_glyphs(page_ref, glyphs_by_font);
        Ok(())
    }

    /// Replaces the tracked per-font glyph set for `page_ref`, keeping document-wide reference
    /// counts exact.
    pub fn record_page_glyphs(
        &mut self,
        page_ref: Ref,
        glyphs_by_font: BTreeMap<FontId, BTreeSet<u32>>,
    ) {
        self.remove_page_usage(page_ref);
        if glyphs_by_font.is_empty() {
            return;
        }
        for (&font_id, glyphs) in &glyphs_by_font {
            let counts = self.glyph_ref_counts.entry(font_id).or_default();
            for &gid in glyphs {
                *counts.entry(gid).or_insert(0) += 1;
            }
        }
        self.page_glyphs.insert(page_ref, glyphs_by_font);
    }

    /// Removes all glyph usage previously recorded for `page_ref`, decrementing ref-counts and
    /// pruning unused entries.
    pub fn remove_page_usage(&mut self, page_ref: Ref) {
        let Some(old_usage) = self.page_glyphs.remove(&page_ref) else {
            return;
        };
        for (font_id, glyphs) in old_usage {
            if let Some(counts) = self.glyph_ref_counts.get_mut(&font_id) {
                for gid in glyphs {
                    if let Some(count) = counts.get_mut(&gid) {
                        *count = count.saturating_sub(1);
                        if *count == 0 {
                            counts.remove(&gid);
                        }
                    }
                }
                if counts.is_empty() {
                    self.glyph_ref_counts.remove(&font_id);
                }
            }
        }
    }

    /// Returns the sorted set of glyph IDs currently used by `font_id` across all tracked pages.
    #[must_use]
    pub fn used_glyphs(&self, font_id: FontId) -> BTreeSet<u32> {
        self.glyph_ref_counts
            .get(&font_id)
            .map(|counts| counts.keys().copied().collect())
            .unwrap_or_default()
    }

    /// Returns the union of glyph IDs used by all [`FontId`] handles sharing `content_hash`.
    #[must_use]
    pub fn used_glyphs_by_hash(&self, content_hash: ContentHash) -> BTreeSet<u32> {
        let mut union = BTreeSet::new();
        for (&font_id, &hash) in &self.id_to_hash {
            if hash == content_hash
                && let Some(counts) = self.glyph_ref_counts.get(&font_id)
            {
                union.extend(counts.keys().copied());
            }
        }
        union
    }

    /// Returns a deterministic snapshot of used glyphs keyed by [`FontId`].
    #[must_use]
    pub fn all_used_glyphs(&self) -> BTreeMap<FontId, BTreeSet<u32>> {
        self.glyph_ref_counts
            .iter()
            .map(|(&font_id, counts)| (font_id, counts.keys().copied().collect()))
            .collect()
    }

    /// Returns the number of unique deduplicated font binaries registered.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries_by_hash.len()
    }

    /// Returns `true` if no fonts have been registered.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries_by_hash.is_empty()
    }
}

fn collect_page_glyphs(
    items: &[SceneItem],
    out: &mut BTreeMap<FontId, BTreeSet<u32>>,
    depth: usize,
) -> Result<(), PdfError> {
    if depth > MAX_GROUP_DEPTH {
        return Err(PdfError::Scene(hlx_scene::SceneError::NestingTooDeep {
            max_depth: MAX_GROUP_DEPTH,
        }));
    }
    for item in items {
        match &item.kind {
            SceneKind::GlyphRun(run) => {
                if !run.glyphs.is_empty() {
                    let set = out.entry(run.font).or_default();
                    for glyph in &run.glyphs {
                        set.insert(glyph.glyph_id);
                    }
                }
            }
            SceneKind::Group(group) => {
                collect_page_glyphs(&group.children, out, depth + 1)?;
            }
            SceneKind::Path(_) | SceneKind::Image(_) | SceneKind::LinkAnnotation(_) => {}
        }
    }
    Ok(())
}

/// Returns the glyphs that have a text of their own, and not one that several of them share.
pub(crate) fn own_texts(glyphs: &[PositionedGlyph]) -> impl Iterator<Item = (u32, &str)> {
    glyphs.iter().enumerate().filter_map(|(index, glyph)| {
        let next = glyphs.get(index + 1);
        let is_shared = next.is_some_and(|next| next.unicode_cluster.is_empty());
        let text = glyph.unicode_cluster.as_str();
        (!is_shared && !text.is_empty()).then_some((glyph.glyph_id, text))
    })
}

/// Returns the letters of a Latin ligature. Programs that search a PDF or read it, such as those that
/// sort job applications, do not find `office` if it is written with the character for `ffi`.
const fn ligature_letters(ch: char) -> Option<&'static str> {
    Some(match ch {
        '\u{FB00}' => "ff",
        '\u{FB01}' => "fi",
        '\u{FB02}' => "fl",
        '\u{FB03}' => "ffi",
        '\u{FB04}' => "ffl",
        '\u{FB05}' | '\u{FB06}' => "st",
        _ => return None,
    })
}

/// Generates a deterministic ISO 32000-2 §9.10.3 `/ToUnicode` CMap supporting multi-codepoint
/// ligatures (`fi`, `fl`, `ffi`) and UTF-16BE surrogate pairs for non-BMP Unicode math symbols.
pub(crate) fn write_tounicode_cmap<'a>(texts: impl Iterator<Item = (u16, &'a str)>) -> String {
    let mut out = String::new();
    out.push_str("/CIDInit /ProcSet findresource begin\n");
    out.push_str("12 dict begin\n");
    out.push_str("begincmap\n");
    out.push_str("/CIDSystemInfo <<\n");
    out.push_str("  /Registry (Adobe)\n");
    out.push_str("  /Ordering (UCS)\n");
    out.push_str("  /Supplement 0\n");
    out.push_str(">> def\n");
    out.push_str("/CMapName /Adobe-Identity-UCS def\n");
    out.push_str("/CMapType 2 def\n");
    out.push_str("1 begincodespacerange\n");
    out.push_str("<0000> <FFFF>\n");
    out.push_str("endcodespacerange\n");

    let entries: Vec<(u16, &str)> = texts.collect();
    for chunk in entries.chunks(100) {
        let _ = writeln!(out, "{} beginbfchar", chunk.len());
        for &(gid, text) in chunk {
            let _ = write!(out, "<{gid:04X}> <");
            for ch in text.chars() {
                let mut buffer = [0; 4];
                let letters = ligature_letters(ch).unwrap_or(ch.encode_utf8(&mut buffer));
                for unit in letters.encode_utf16() {
                    let _ = write!(out, "{unit:04X}");
                }
            }
            out.push_str(">\n");
        }
        out.push_str("endbfchar\n");
    }

    out.push_str("endcmap\n");
    out.push_str("CMapName currentdict /CMap defineresource pop\n");
    out.push_str("end\n");
    out.push_str("end\n");
    out
}

fn scale_to_pdf_units(value: i32, units_per_em: u16) -> i32 {
    let denom = i64::from(units_per_em);
    let scaled = (i64::from(value) * 1000).div_euclid(denom);
    // Round to nearest integer deterministically (half away from zero).
    let rem = (i64::from(value) * 1000) - scaled * denom;
    let rounded = if rem * 2 >= denom {
        scaled + 1
    } else if rem * 2 <= -denom {
        scaled - 1
    } else {
        scaled
    };
    rounded.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32
}

fn scale_to_pdf_units_u16(value: u16, units_per_em: u16) -> u16 {
    let num = u64::from(value) * 1000 + u64::from(units_per_em) / 2;
    let scaled = num / u64::from(units_per_em);
    scaled.min(u64::from(u16::MAX)) as u16
}

pub(crate) fn encode_compact_w_array(
    glyph_widths: &[u16],
    default_width: u16,
) -> Vec<CidWidthEntry> {
    let mut entries = Vec::new();
    let len = glyph_widths.len();
    let mut i = 0usize;

    while i < len {
        let w = glyph_widths[i];
        if w == default_width {
            i += 1;
            continue;
        }

        // Measure run of equal widths starting at `i`.
        let mut run_end = i + 1;
        while run_end < len && glyph_widths[run_end] == w {
            run_end += 1;
        }
        let run_len = run_end - i;
        if run_len >= 3 {
            entries.push(CidWidthEntry::Range {
                start_cid: i as u16,
                end_cid: (run_end - 1) as u16,
                width: w,
            });
            i = run_end;
            continue;
        }

        // Otherwise accumulate a contiguous list until hitting a default width or an equal-run
        // of length >= 3.
        let list_start = i;
        let mut widths = Vec::new();
        while i < len {
            let cur = glyph_widths[i];
            if cur == default_width {
                break;
            }
            let mut eq_end = i + 1;
            while eq_end < len && glyph_widths[eq_end] == cur {
                eq_end += 1;
            }
            if eq_end - i >= 3 {
                break;
            }
            widths.push(cur);
            i += 1;
        }
        if !widths.is_empty() {
            entries.push(CidWidthEntry::List {
                start_cid: list_start as u16,
                widths,
            });
        }
    }

    entries
}

pub(crate) fn most_frequent_width(widths: &[u16]) -> u16 {
    if widths.is_empty() {
        return 1000;
    }
    let mut counts: BTreeMap<u16, usize> = BTreeMap::new();
    for &w in widths {
        *counts.entry(w).or_insert(0) += 1;
    }
    counts
        .into_iter()
        .max_by(|(w_a, c_a), (w_b, c_b)| c_a.cmp(c_b).then_with(|| w_b.cmp(w_a)))
        .map(|(w, _)| w)
        .unwrap_or(1000)
}

fn estimate_stem_v(weight: u16) -> i32 {
    match weight {
        0..=299 => 50,
        300..=399 => 65,
        400..=499 => 80,
        500..=599 => 100,
        600..=699 => 120,
        700..=799 => 140,
        _ => 170,
    }
}

fn sanitize_pdf_name(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch.is_ascii_graphic()
            && !matches!(
                ch,
                '(' | ')' | '<' | '>' | '[' | ']' | '{' | '}' | '/' | '%' | '#'
            )
        {
            out.push(ch);
        }
    }
    if out.is_empty() {
        "HLXFont".to_string()
    } else {
        out
    }
}

fn subtable_priority(subtable: &ttf_parser::cmap::Subtable<'_>) -> u8 {
    let is_full = matches!(
        subtable.format,
        CmapFormat::SegmentedCoverage(..) | CmapFormat::ManyToOneRangeMappings(..)
    );
    match (subtable.platform_id, is_full) {
        (PlatformId::Unicode, true) => 0,
        (PlatformId::Windows, true) => 1,
        (PlatformId::Unicode, false) => 2,
        (PlatformId::Windows, false) => 3,
        (_, true) => 4,
        (_, false) => 5,
    }
}

fn extract_gid_to_unicode(face: &Face<'_>) -> BTreeMap<u16, char> {
    let mut mapping = BTreeMap::new();
    let Some(cmap) = face.tables().cmap else {
        return mapping;
    };

    let mut subtables: Vec<_> = cmap
        .subtables
        .into_iter()
        .filter(|s| s.is_unicode())
        .collect();
    subtables.sort_by_key(subtable_priority);

    for subtable in subtables {
        subtable.codepoints(|cp| {
            let Some(ch) = char::from_u32(cp) else {
                return;
            };
            if let Some(gid) = subtable.glyph_index(cp)
                && gid.0 != 0
            {
                mapping.entry(gid.0).or_insert(ch);
            }
        });
    }

    mapping
}

#[cfg(test)]
mod tests {
    use super::write_tounicode_cmap;

    #[test]
    fn ligatures_are_written_as_their_letters() {
        let texts = [(1, "\u{FB03}"), (2, "fi"), (3, "\u{E9}")];
        let cmap = write_tounicode_cmap(texts.into_iter());
        assert!(cmap.contains("<0001> <006600660069>\n<0002> <00660069>\n<0003> <00E9>"));
    }
}
