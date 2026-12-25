use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use hlx_scene::{ContentHash, FontResource};
use subsetter::GlyphRemapper;

use crate::allocator::ObjIdAllocator;
use crate::error::PdfError;
use crate::font_registry::{
    CidWidthEntry, LiveFontRefs, ParsedFontMetrics, REFS_PER_LIVE_FONT, encode_compact_w_array,
    most_frequent_width,
};

/// A single deduplicated, subsetted OpenType/TrueType font face ready for clean PDF export.
///
/// Exactly one [`SubsetFont`] is constructed per unique [`ContentHash`] across the entire document,
/// preventing duplicate font subsets (`veraPDF` Rule 6.2.11.3-2).
#[derive(Debug, Clone)]
pub(crate) struct SubsetFont {
    pub(crate) content_hash: ContentHash,
    pub(crate) pdf_resource_name: String,
    pub(crate) subset_postscript_name: String,
    pub(crate) metrics: ParsedFontMetrics,
    pub(crate) remapper: GlyphRemapper,
    pub(crate) subset_bytes: Vec<u8>,
    pub(crate) remapped_default_width: u16,
    pub(crate) remapped_w_entries: Vec<CidWidthEntry>,
    pub(crate) tounicode_cmap: String,
    pub(crate) refs: LiveFontRefs,
}

/// Subsets `raw_bytes` to strictly `used_gids` (plus `.notdef` GID `0` and any composite glyph
/// dependencies added automatically by `subsetter`), remaps widths, and builds a lossless
/// `/ToUnicode` CMap preserving multi-character ligatures and SMP math code points.
pub(crate) fn build_subset_font(
    resource: &FontResource,
    raw_bytes: &[u8],
    used_gids: &BTreeSet<u16>,
    observed_unicode: &BTreeMap<u16, String>,
    pdf_resource_name: String,
    alloc: &mut ObjIdAllocator,
) -> Result<SubsetFont, PdfError> {
    let metrics = ParsedFontMetrics::parse(
        raw_bytes,
        Some(&resource.postscript_name),
        Some(resource.weight),
        Some(resource.id),
    )?;

    for &gid in used_gids {
        if gid >= metrics.glyph_count {
            return Err(PdfError::InvalidGlyphId {
                font_id: resource.id,
                glyph_id: u32::from(gid),
            });
        }
    }

    let sorted_gids: Vec<u16> = used_gids.iter().copied().collect();
    let remapper = GlyphRemapper::new_from_glyphs_sorted(&sorted_gids);

    let subset_bytes = subsetter::subset(raw_bytes, 0, &remapper).map_err(|err| {
        PdfError::FontSubsettingFailed {
            font_id: resource.id,
            reason: err.to_string(),
        }
    })?;

    // Compute a deterministic 6-letter uppercase subset tag per ISO 32000-2 §9.6.4.
    let subset_tag = compute_subset_tag(resource.content_hash, &remapper);
    let subset_postscript_name = format!("{subset_tag}+{}", metrics.postscript_name);

    // Remap advance widths in the subset's contiguous GID order.
    let mut remapped_widths = Vec::with_capacity(usize::from(remapper.num_gids()));
    let mut tounicode_mappings: BTreeMap<u16, String> = BTreeMap::new();

    for (new_gid_usize, old_gid) in remapper.remapped_gids().enumerate() {
        let width = metrics
            .glyph_widths
            .get(usize::from(old_gid))
            .copied()
            .unwrap_or(metrics.default_width);
        remapped_widths.push(width);

        let new_gid = new_gid_usize as u16;
        if new_gid == 0 {
            continue;
        }
        // Prefer exact shaped Unicode cluster from GlyphRun (preserves fi/fl/ffi ligatures).
        let mapped = observed_unicode
            .get(&old_gid)
            .filter(|s| !s.is_empty())
            .cloned()
            .or_else(|| {
                metrics
                    .gid_to_unicode
                    .get(&old_gid)
                    .map(|ch| ch.to_string())
            });
        if let Some(unicode) = mapped {
            tounicode_mappings.insert(new_gid, unicode);
        }
    }

    let remapped_default_width = most_frequent_width(&remapped_widths);
    let remapped_w_entries = encode_compact_w_array(&remapped_widths, remapped_default_width);
    let tounicode_cmap = build_subset_tounicode_cmap(&tounicode_mappings);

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

    Ok(SubsetFont {
        content_hash: resource.content_hash,
        pdf_resource_name,
        subset_postscript_name,
        metrics,
        remapper,
        subset_bytes,
        remapped_default_width,
        remapped_w_entries,
        tounicode_cmap,
        refs,
    })
}

fn compute_subset_tag(content_hash: ContentHash, remapper: &GlyphRemapper) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"hlx-pdf-inc:subset-tag:v1");
    hasher.update(content_hash.as_bytes());
    for old_gid in remapper.remapped_gids() {
        hasher.update(&old_gid.to_le_bytes());
    }
    let digest = hasher.finalize();
    let bytes = digest.as_bytes();
    let mut tag = String::with_capacity(6);
    for &b in &bytes[..6] {
        tag.push((b'A' + (b % 26)) as char);
    }
    tag
}

/// Generates a deterministic ISO 32000-2 §9.10.3 `/ToUnicode` CMap supporting multi-codepoint
/// ligatures (`fi`, `fl`, `ffi`) and UTF-16BE surrogate pairs for non-BMP Unicode math symbols.
fn build_subset_tounicode_cmap(mappings: &BTreeMap<u16, String>) -> String {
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

    let entries: Vec<(u16, &str)> = mappings.iter().map(|(&gid, s)| (gid, s.as_str())).collect();
    for chunk in entries.chunks(100) {
        let _ = writeln!(out, "{} beginbfchar", chunk.len());
        for &(gid, text) in chunk {
            let _ = write!(out, "<{gid:04X}> <");
            for unit in text.encode_utf16() {
                let _ = write!(out, "{unit:04X}");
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
