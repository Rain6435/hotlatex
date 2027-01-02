use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use hlx_scene::{
    Color, ContentHash, DocumentScene, FontId, ImageId, LinkTarget, MAX_GROUP_DEPTH,
    ResourceRegistry, SceneItem, SceneKind, Size, StructTag,
};
use miniz_oxide::deflate::compress_to_vec_zlib;
use pdf_writer::types::{
    AnnotationFlags, AnnotationType, CidFontType, FontFlags, OutputIntentSubtype, StructRole2,
    SystemInfo,
};
use pdf_writer::{Chunk, Filter, Finish, Name, Null, Rect as PdfRect, Ref, Settings, Str, TextStr};

use crate::allocator::ObjIdAllocator;
use crate::content::{
    AlphaStateKey, CollectedLink, CompactFontInfo, CompactFontLookup, CompactImageLookup,
    CompactedPageContent, ResourceRefs, StructChildNode, UsedResources, all_ext_gstates,
    lower_page_scene_compacted, write_link_border,
};
use crate::error::{ComplianceIssue, ComplianceIssueKind, PdfError};
use crate::export::{ExportConfig, SRGB_ICC_PROFILE, build_xmp_metadata};
use crate::font_registry::{CidWidthEntry, FontProgramFormat, own_texts};
use crate::image_codec::{DecodedImage, ImageColorSpace, decode_image_for_pdf};
use crate::page_tree::{BalancedPageTree, PageLeaf, PageTreeNode, PagesBranch};
use crate::properties::{CatalogLinks, InfoTexts, PropertyObjects, PropertyRefs};
use crate::session::PdfVersion;
use crate::subset::{SubsetFont, build_subset_font};
use crate::xref::{XrefEmitParams, XrefEntry, append_xref_stream_and_trailer};

/// Default zlib compression level for streams emitted during clean compaction.
const ZLIB_LEVEL: u8 = 6;

/// Maximum number of non-stream indirect objects packed into a single `/Type /ObjStm` stream.
const MAX_OBJ_STM_OBJECTS: usize = 100;

/// Serializes `doc` into a clean, single-xref (exactly 1 `%%EOF`), garbage-collected,
/// font-subsetted PDF 2.0 conforming to `config.profile`.
///
/// Guarantees:
/// - **Single subset per font face** (keyed by [`ContentHash`], avoiding `veraPDF` Rule
///   6.2.11.3-2 duplicate subset violations).
/// - **Lossless `/ToUnicode` CMaps** preserving multi-character ligatures (`fi`, `fl`, `ffi`) and
///   Unicode math symbols.
/// - **Deduplicated images and `ExtGState` dictionaries** across all pages.
/// - **Unreadable images** become a crossed-out box in the standard profile. PDF/A-4 and PDF/UA-2
///   export fail instead.
/// - **Bookmarks, page labels and named destinations** of `doc`. Its title, author, subject,
///   keywords and creator fill in what `config` leaves open. They go into the XMP metadata and,
///   except in PDF/A-4, which does not allow it, into the information dictionary.
/// - **Zero `unsafe`**, **zero panics**, and **byte-for-byte deterministic** output for identical
///   inputs.
pub fn compact_export(
    doc: &DocumentScene,
    resources: &ResourceRegistry,
    font_bytes: &BTreeMap<ContentHash, Vec<u8>>,
    image_bytes: &BTreeMap<ContentHash, Vec<u8>>,
    config: &ExportConfig,
) -> Result<Vec<u8>, PdfError> {
    if doc.pages.is_empty() {
        return Err(PdfError::EmptyDocument);
    }
    resources.validate()?;
    for (idx, page) in doc.pages.iter().enumerate() {
        page.validate(resources)?;
        if page.page_index as usize != idx {
            return Err(PdfError::DiffMismatch {
                reason: format!("expected page index {idx}, found {}", page.page_index),
            });
        }
    }

    let config = &config.with_document_info(&doc.properties.info);

    // 1. Pre-flight compliance validation (PDF/UA-2 metadata & alt text, PDF/A-4 color rules).
    let mut issues = Vec::new();
    validate_compliance(doc, config, &mut issues);
    if !issues.is_empty() {
        return Err(PdfError::ComplianceViolation(issues));
    }

    // 2. Gather only resources actually referenced by live pages (garbage collecting unused assets).
    let mut collected = CollectedResources::default();
    for page in &doc.pages {
        collect_export_resources(&page.items, resources, &mut collected, 0)?;
    }

    // Validate and resolve font binaries (reject unembedded fonts cleanly).
    let mut font_hash_order: Vec<(ContentHash, FontId)> = Vec::new();
    let mut seen_font_hashes: BTreeSet<ContentHash> = BTreeSet::new();
    for &font_id in collected.font_gids_by_id.keys() {
        let res = resources
            .font(font_id)
            .ok_or(PdfError::UnknownFont { font_id })?;
        if !font_bytes.contains_key(&res.content_hash) {
            return Err(PdfError::UnembeddedFont {
                font_id,
                content_hash: res.content_hash,
            });
        }
        if seen_font_hashes.insert(res.content_hash) {
            font_hash_order.push((res.content_hash, font_id));
        }
    }

    // Aggregate used glyph IDs and observed Unicode clusters per unique font ContentHash so
    // multiple FontId aliases sharing identical bytes emit EXACTLY ONE subset.
    let mut gids_by_hash: BTreeMap<ContentHash, BTreeSet<u16>> = BTreeMap::new();
    let mut unicode_by_hash: BTreeMap<ContentHash, BTreeMap<u16, String>> = BTreeMap::new();
    for (&font_id, gids) in &collected.font_gids_by_id {
        let res = resources
            .font(font_id)
            .ok_or(PdfError::UnknownFont { font_id })?;
        gids_by_hash
            .entry(res.content_hash)
            .or_default()
            .extend(gids.iter().copied());
    }
    for (&font_id, umap) in &collected.font_unicode_by_id {
        let res = resources
            .font(font_id)
            .ok_or(PdfError::UnknownFont { font_id })?;
        let target = unicode_by_hash.entry(res.content_hash).or_default();
        for (&gid, text) in umap {
            target.entry(gid).or_insert_with(|| text.clone());
        }
    }

    // Validate and decode each unique referenced image ContentHash once.
    let mut image_hash_order: Vec<(ContentHash, ImageId)> = Vec::new();
    let mut decoded_images: BTreeMap<ContentHash, DecodedImage> = BTreeMap::new();
    for &image_id in &collected.used_images {
        let res = resources
            .image(image_id)
            .ok_or(PdfError::UnknownImage { image_id })?;
        if let std::collections::btree_map::Entry::Vacant(e) =
            decoded_images.entry(res.content_hash)
        {
            let decoded = image_bytes
                .get(&res.content_hash)
                .ok_or(PdfError::MissingImageData {
                    image_id,
                    content_hash: res.content_hash,
                })
                .and_then(|raw| decode_image_for_pdf(res, raw));
            let decoded = match decoded {
                Ok(decoded) => decoded,
                // Archival and accessible files must not silently lose a figure.
                Err(err) if config.profile.is_pdf_a4() || config.profile.is_pdf_ua2() => {
                    return Err(err);
                }
                Err(_) => DecodedImage::placeholder(),
            };
            if config.profile.is_pdf_a4() && is_cmyk_image(&decoded) {
                issues.push(ComplianceIssue::new(
                    ComplianceIssueKind::UnsupportedColorSpace {
                        page_index: 0,
                        reason: format!(
                            "image {image_id} uses DeviceCMYK without a CMYK output intent in PDF/A-4"
                        ),
                    },
                    format!(
                        "image {image_id} uses DeviceCMYK, which requires an RGB/Gray color space under PDF/A-4 with sRGB OutputIntent"
                    ),
                ));
            }
            e.insert(decoded);
            image_hash_order.push((res.content_hash, image_id));
        }
    }
    if !issues.is_empty() {
        return Err(PdfError::ComplianceViolation(issues));
    }

    // 3. Allocate fresh, gap-free indirect object IDs.
    let mut alloc = ObjIdAllocator::new();
    let catalog_ref = alloc.alloc()?;
    let page_tree = BalancedPageTree::build_initial(doc.pages.len(), &mut alloc)?;

    // Build exactly one SubsetFont per unique font ContentHash.
    let mut subset_fonts: Vec<SubsetFont> = Vec::with_capacity(font_hash_order.len());
    let mut font_name_by_hash: BTreeMap<ContentHash, String> = BTreeMap::new();
    let mut font_refs_by_name: BTreeMap<String, Ref> = BTreeMap::new();
    for (idx, (hash, primary_fid)) in font_hash_order.into_iter().enumerate() {
        let res = resources.font(primary_fid).ok_or(PdfError::UnknownFont {
            font_id: primary_fid,
        })?;
        let raw = font_bytes.get(&hash).ok_or(PdfError::UnembeddedFont {
            font_id: primary_fid,
            content_hash: hash,
        })?;
        let used_gids = gids_by_hash.get(&hash).cloned().unwrap_or_default();
        let observed_unicode = unicode_by_hash.get(&hash).cloned().unwrap_or_default();
        let resource_name = format!("F{idx}");
        let subset = build_subset_font(
            res,
            raw,
            &used_gids,
            &observed_unicode,
            resource_name.clone(),
            &mut alloc,
        )?;
        font_refs_by_name.insert(resource_name.clone(), subset.refs.font_ref);
        font_name_by_hash.insert(hash, resource_name);
        subset_fonts.push(subset);
    }

    // Build FontId -> CompactFontInfo lookup.
    let font_idx_by_hash: BTreeMap<ContentHash, usize> = subset_fonts
        .iter()
        .enumerate()
        .map(|(i, s)| (s.content_hash, i))
        .collect();
    let mut font_lookup: CompactFontLookup<'_> = BTreeMap::new();
    for &font_id in collected.font_gids_by_id.keys() {
        let res = resources
            .font(font_id)
            .ok_or(PdfError::UnknownFont { font_id })?;
        if let Some(&sub_idx) = font_idx_by_hash.get(&res.content_hash) {
            let sub = &subset_fonts[sub_idx];
            font_lookup.insert(
                font_id,
                CompactFontInfo {
                    pdf_resource_name: &sub.pdf_resource_name,
                    metrics: &sub.metrics,
                    remapper: &sub.remapper,
                    texts: &sub.texts,
                },
            );
        }
    }

    // Register exactly one image XObject (and optional /SMask) per unique image ContentHash.
    let mut compact_images: Vec<CompactImageEntry> = Vec::with_capacity(image_hash_order.len());
    let mut image_name_by_hash: BTreeMap<ContentHash, String> = BTreeMap::new();
    let mut image_refs_by_name: BTreeMap<String, Ref> = BTreeMap::new();
    for (idx, (hash, primary_iid)) in image_hash_order.into_iter().enumerate() {
        let decoded = decoded_images.get(&hash).ok_or(PdfError::InvalidImage {
            image_id: Some(primary_iid),
            reason: format!("missing decoded image for hash {hash}"),
        })?;
        let xobject_ref = alloc.alloc()?;
        let smask_ref = if decoded.has_soft_mask() {
            Some(alloc.alloc()?)
        } else {
            None
        };
        let resource_name = format!("Im{idx}");
        image_refs_by_name.insert(resource_name.clone(), xobject_ref);
        image_name_by_hash.insert(hash, resource_name);
        compact_images.push(CompactImageEntry {
            hash,
            xobject_ref,
            smask_ref,
            dependency_refs: alloc.alloc_n(decoded.dependency_count())?,
        });
    }

    // Build ImageId -> deduplicated PDF resource name lookup.
    let mut image_lookup: CompactImageLookup = BTreeMap::new();
    for &image_id in &collected.used_images {
        let res = resources
            .image(image_id)
            .ok_or(PdfError::UnknownImage { image_id })?;
        if let Some(name) = image_name_by_hash.get(&res.content_hash) {
            image_lookup.insert(image_id, name.clone());
        }
    }

    // 4. Lower all pages with subsetted GIDs and optional PDF/UA-2 marked content.
    let tagged = config.profile.requires_tagged();
    let mut lowered_pages: Vec<CompactedPageContent> = Vec::with_capacity(doc.pages.len());
    let mut ext_gstates: BTreeMap<AlphaStateKey, Ref> = BTreeMap::new();
    for page in &doc.pages {
        let lowered = lower_page_scene_compacted(page, &font_lookup, &image_lookup, tagged)?;
        for key in all_ext_gstates(&lowered.used, &lowered.layers) {
            if let std::collections::btree_map::Entry::Vacant(e) = ext_gstates.entry(key) {
                e.insert(alloc.alloc()?);
            }
        }
        lowered_pages.push(lowered);
    }

    // Where the names in the pages lead to.
    let mut page_resources: Vec<ResourceRefs> = Vec::with_capacity(lowered_pages.len());
    let mut layers = Vec::new();
    for lowered in &lowered_pages {
        let layer_refs = alloc.alloc_n(lowered.layers.len())?;
        let resources = |used: &UsedResources| {
            let find = |names: &BTreeSet<String>, refs: &BTreeMap<String, Ref>| {
                let known = names.iter().filter_map(|name| refs.get_key_value(name));
                known.map(|(name, &id)| (name.clone(), id)).collect()
            };
            let mut resources = ResourceRefs {
                fonts: find(&used.font_names, &font_refs_by_name),
                x_objects: find(&used.image_names, &image_refs_by_name),
                ext_gstates: Vec::new(),
            };
            resources.add_common(used, &ext_gstates, &layer_refs);
            resources
        };
        for (layer, &id) in lowered.layers.iter().zip(&layer_refs) {
            layers.push((layer, id, resources(&layer.used)));
        }
        page_resources.push(resources(&lowered.used));
    }

    // Allocate link annotation refs per page.
    let mut page_annot_refs: Vec<Vec<Ref>> = Vec::with_capacity(lowered_pages.len());
    for lowered in &lowered_pages {
        let mut refs = Vec::with_capacity(lowered.links.len());
        for _ in &lowered.links {
            refs.push(alloc.alloc()?);
        }
        page_annot_refs.push(refs);
    }

    // Optional uncompressed XMP metadata stream.
    let emit_xmp = config.profile.requires_xmp()
        || config.metadata.has_descriptive_fields()
        || doc
            .properties
            .info
            .producer
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());
    let metadata_ref = if emit_xmp { Some(alloc.alloc()?) } else { None };

    // Embedded sRGB ICC profile for PDF/A-4 OutputIntent.
    let icc_ref = if config.profile.is_pdf_a4() {
        Some(alloc.alloc()?)
    } else {
        None
    };

    // Allocate PDF/UA-2 logical structure tree objects if tagged.
    let struct_alloc = if tagged {
        Some(allocate_struct_tree(&lowered_pages, &mut alloc)?)
    } else {
        None
    };
    let page_struct_dests: Option<Vec<Ref>> = struct_alloc.as_ref().map(|sa| {
        lowered_pages
            .iter()
            .enumerate()
            .map(|(page_idx, lowered)| {
                lowered
                    .struct_capture
                    .as_ref()
                    .and_then(|c| c.root_children.first().copied())
                    .and_then(|elem_idx| sa.page_elem_refs[page_idx].get(elem_idx).copied())
                    .unwrap_or(sa.doc_elem_ref)
            })
            .collect()
    });

    let mut info = if config.profile.is_pdf_a4() {
        InfoTexts::default()
    } else {
        config.metadata.info_texts()
    };
    if !config.profile.is_pdf_a4() {
        info.extend_from_document(&doc.properties);
    }
    let mut property_refs = PropertyRefs::default();
    let properties = PropertyObjects::build_with_struct_dests(
        doc,
        &page_tree,
        &info,
        &mut property_refs,
        &mut alloc,
        page_struct_dests.as_deref(),
    )?;

    // 5. Serialize clean single-revision PDF 2.0.
    let mut out_buf = Vec::new();
    out_buf.extend_from_slice(PdfVersion::Pdf20.header_bytes());

    let mut direct = DirectObjWriter::new(&mut out_buf);

    // Emit /Catalog as top-level uncompressed dictionary.
    direct.write_catalog(
        catalog_ref,
        page_tree.root_ref(),
        metadata_ref,
        icc_ref,
        struct_alloc.as_ref().map(|s| s.struct_tree_root_ref),
        properties.catalog,
        config,
    );

    // Emit clear-text, UNCOMPRESSED XMP metadata stream (no /Filter, ISO 16684).
    if let Some(meta_ref) = metadata_ref {
        let doc_fingerprint = compute_doc_fingerprint(doc, &properties, config);
        let xmp_bytes = build_xmp_metadata(
            config,
            &doc.properties.info,
            !doc.properties.attachments.is_empty(),
            &doc_fingerprint,
        );
        direct.write_xmp_metadata(meta_ref, &xmp_bytes);
    }

    // Emit Flate-compressed sRGB ICC profile stream for PDF/A-4.
    if let Some(icc_obj_ref) = icc_ref {
        let compressed_icc = compress_to_vec_zlib(SRGB_ICC_PROFILE, ZLIB_LEVEL);
        direct.write_icc_profile(icc_obj_ref, &compressed_icc);
    }

    // Emit subsetted font streams and /ToUnicode CMaps as top-level stream objects.
    for sub in &subset_fonts {
        let compressed_font = compress_to_vec_zlib(&sub.subset_bytes, ZLIB_LEVEL);
        direct.write_subset_font_stream(sub, &compressed_font);
        let compressed_cmap = compress_to_vec_zlib(sub.tounicode_cmap.as_bytes(), ZLIB_LEVEL);
        direct.write_tounicode_stream(sub.refs.tounicode_ref, &compressed_cmap);
    }

    // Emit deduplicated image XObjects (and optional /SMask streams).
    for img_entry in &compact_images {
        if let Some(decoded) = decoded_images.get(&img_entry.hash) {
            direct.write_image_xobject(img_entry, decoded);
        }
    }

    // Emit page content streams.
    let leaves: Vec<(Ref, Ref, Ref)> = page_tree
        .leaves()
        .into_iter()
        .map(|l| (l.obj_ref, l.content_ref, l.parent))
        .collect();
    for ((_, content_ref, _), lowered) in leaves.iter().zip(lowered_pages.iter()) {
        direct.write_compressed_stream(*content_ref, &lowered.compressed_stream);
    }
    for (layer, id, resources) in &layers {
        let mut chunk = Chunk::with_settings(Settings { pretty: false });
        layer.write(&mut chunk, *id, resources);
        direct.emit_chunk(*id, &chunk);
    }

    // Embedded file streams must be written top-level, never inside /Type /ObjStm.
    for (id, object) in &properties.objects {
        if properties.stream_ids.contains(&id.get()) {
            direct.emit_chunk(*id, object);
        }
    }

    let mut xref_entries = direct.into_entries();

    // 6. Pack non-stream dictionaries/arrays into Flate-compressed /Type /ObjStm streams.
    let mut packer = ObjStmPacker::new();

    // Font Type0, CIDFont, and FontDescriptor dicts.
    for sub in &subset_fonts {
        pack_subset_font_dicts(&mut packer, sub);
    }

    // Deduplicated ExtGState dicts.
    for (&key, &gs_ref) in &ext_gstates {
        packer.push(gs_ref, |obj| {
            let mut gs = obj.start::<pdf_writer::writers::ExtGraphicsState<'_>>();
            key.write_into(&mut gs);
            gs.finish();
        });
    }

    // Bookmarks, page labels, named destinations, embedded file specs/trees and /Info dict.
    for (id, object) in &properties.objects {
        if !properties.stream_ids.contains(&id.get()) {
            packer.push_chunk(*id, object);
        }
    }

    // Link annotations (with /StructParent when tagged).
    let mut annot_struct_parents: BTreeMap<(usize, usize), i32> = BTreeMap::new();
    if let Some(sa) = &struct_alloc {
        for &(page_idx, link_idx, key) in &sa.link_struct_parents {
            annot_struct_parents.insert((page_idx, link_idx), key);
        }
    }
    for (page_idx, ((page_ref, _, _), lowered)) in
        leaves.iter().zip(lowered_pages.iter()).enumerate()
    {
        for (link_idx, (&annot_ref, link)) in page_annot_refs[page_idx]
            .iter()
            .zip(lowered.links.iter())
            .enumerate()
        {
            let struct_parent = annot_struct_parents.get(&(page_idx, link_idx)).copied();
            // PDF/A-4 requires that annotations are printed, which frames are not meant to be.
            let mut printable = link.clone();
            if config.profile.is_pdf_a4() {
                printable.border = None;
            }
            pack_link_annot(
                &mut packer,
                annot_ref,
                *page_ref,
                &printable,
                struct_parent,
                page_struct_dests.as_deref(),
                &page_tree,
                doc,
            )?;
        }
    }

    // Balanced /Pages tree branches and /Page leaves.
    pack_page_tree(
        &mut packer,
        page_tree.root(),
        doc,
        &page_annot_refs,
        &page_resources,
        tagged,
    )?;

    // PDF/UA-2 logical structure tree objects.
    if let Some(sa) = &struct_alloc {
        pack_struct_tree(&mut packer, sa, &leaves, &lowered_pages, &page_annot_refs);
    }

    // Flush packed objects into /Type /ObjStm streams (up to 100 objects per stream).
    packer.flush(&mut out_buf, &mut alloc, &mut xref_entries)?;

    // 7. Emit the single pure /Type /XRef stream (zero /Prev, exactly 1 %%EOF).
    let xref_ref = alloc.alloc()?;
    append_xref_stream_and_trailer(
        &mut out_buf,
        XrefEmitParams {
            base_offset: 0,
            xref_ref,
            size: alloc.next_id(),
            catalog_ref,
            info_ref: properties.info,
            prev_xref_offset: None,
            doc_seed: config.doc_seed,
            revision: 0,
            entries: xref_entries,
        },
    )?;

    Ok(out_buf)
}

#[derive(Default)]
struct CollectedResources {
    font_gids_by_id: BTreeMap<FontId, BTreeSet<u16>>,
    font_unicode_by_id: BTreeMap<FontId, BTreeMap<u16, String>>,
    used_images: BTreeSet<ImageId>,
}

struct CompactImageEntry {
    hash: ContentHash,
    xobject_ref: Ref,
    smask_ref: Option<Ref>,
    dependency_refs: Vec<Ref>,
}

struct StructTreeAlloc {
    pdf2_ns_ref: Ref,
    struct_tree_root_ref: Ref,
    doc_elem_ref: Ref,
    parent_tree_ref: Ref,
    page_elem_refs: Vec<Vec<Ref>>,
    page_parent_arr_refs: Vec<Option<Ref>>,
    link_struct_parents: Vec<(usize, usize, i32)>,
    link_elem_refs: Vec<(i32, Ref)>,
    parent_tree_next_key: i32,
}

fn validate_compliance(
    doc: &DocumentScene,
    config: &ExportConfig,
    issues: &mut Vec<ComplianceIssue>,
) {
    let check_ua2 = config.profile.is_pdf_ua2();
    let check_a4 = config.profile.is_pdf_a4();
    if !check_ua2 && !check_a4 {
        return;
    }

    if check_ua2 {
        if config
            .metadata
            .title
            .as_deref()
            .is_none_or(|t| t.trim().is_empty())
        {
            issues.push(ComplianceIssue::new(
                ComplianceIssueKind::MissingTitle,
                "DocumentMetadata.title is required and must be non-empty for PDF/UA-2",
            ));
        }
        if config.metadata.language.trim().is_empty() {
            issues.push(ComplianceIssue::new(
                ComplianceIssueKind::MissingLanguage,
                "DocumentMetadata.language (BCP 47 tag) is required for PDF/UA-2",
            ));
        }
    }

    for page in &doc.pages {
        validate_page_compliance(page.page_index, &page.items, check_ua2, check_a4, issues, 0);
    }
}

fn validate_page_compliance(
    page_index: u32,
    items: &[SceneItem],
    check_ua2: bool,
    check_a4: bool,
    issues: &mut Vec<ComplianceIssue>,
    depth: usize,
) {
    if depth > MAX_GROUP_DEPTH {
        return;
    }
    for item in items {
        if check_ua2 && let Some(tag) = &item.struct_tag {
            match tag {
                StructTag::Figure { alt_text } if alt_text.trim().is_empty() => {
                    issues.push(ComplianceIssue::new(
                        ComplianceIssueKind::MissingFigureAltText {
                            page_index,
                            item_id: item.id,
                        },
                        format!(
                            "Figure {} on page {page_index} is missing required alt_text for PDF/UA-2",
                            item.id
                        ),
                    ));
                }
                StructTag::Formula { alt_latex } if alt_latex.trim().is_empty() => {
                    issues.push(ComplianceIssue::new(
                        ComplianceIssueKind::MissingFormulaAltText {
                            page_index,
                            item_id: item.id,
                        },
                        format!(
                            "Formula {} on page {page_index} is missing required alt_latex for PDF/UA-2",
                            item.id
                        ),
                    ));
                }
                _ => {}
            }
        }

        match &item.kind {
            SceneKind::GlyphRun(run) => {
                if check_a4 && matches!(run.color, Color::Cmyk { .. }) {
                    issues.push(ComplianceIssue::new(
                        ComplianceIssueKind::UnsupportedColorSpace {
                            page_index,
                            reason: "GlyphRun uses DeviceCMYK".to_string(),
                        },
                        format!(
                            "GlyphRun {} on page {page_index} uses DeviceCMYK, which is incompatible with PDF/A-4 sRGB OutputIntent",
                            item.id
                        ),
                    ));
                }
            }
            SceneKind::Path(path) => {
                if check_a4 {
                    if let Some(fill) = path.fill
                        && matches!(fill.color, Color::Cmyk { .. })
                    {
                        issues.push(ComplianceIssue::new(
                            ComplianceIssueKind::UnsupportedColorSpace {
                                page_index,
                                reason: "Path fill uses DeviceCMYK".to_string(),
                            },
                            format!(
                                "Path {} fill on page {page_index} uses DeviceCMYK, which is incompatible with PDF/A-4 sRGB OutputIntent",
                                item.id
                            ),
                        ));
                    }
                    if let Some(stroke) = &path.stroke
                        && matches!(stroke.color, Color::Cmyk { .. })
                    {
                        issues.push(ComplianceIssue::new(
                            ComplianceIssueKind::UnsupportedColorSpace {
                                page_index,
                                reason: "Path stroke uses DeviceCMYK".to_string(),
                            },
                            format!(
                                "Path {} stroke on page {page_index} uses DeviceCMYK, which is incompatible with PDF/A-4 sRGB OutputIntent",
                                item.id
                            ),
                        ));
                    }
                }
            }
            SceneKind::Group(group) => {
                validate_page_compliance(
                    page_index,
                    &group.children,
                    check_ua2,
                    check_a4,
                    issues,
                    depth + 1,
                );
            }
            SceneKind::Image(_) | SceneKind::LinkAnnotation(_) => {}
        }
    }
}

fn collect_export_resources(
    items: &[SceneItem],
    resources: &ResourceRegistry,
    out: &mut CollectedResources,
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
                if run.glyphs.is_empty() {
                    continue;
                }
                if !resources.contains_font(run.font) {
                    return Err(PdfError::UnknownFont { font_id: run.font });
                }
                let gids = out.font_gids_by_id.entry(run.font).or_default();
                let umap = out.font_unicode_by_id.entry(run.font).or_default();
                for glyph in &run.glyphs {
                    if glyph.glyph_id > u32::from(u16::MAX) {
                        return Err(PdfError::InvalidGlyphId {
                            font_id: run.font,
                            glyph_id: glyph.glyph_id,
                        });
                    }
                    gids.insert(glyph.glyph_id as u16);
                }
                for (glyph, text) in own_texts(&run.glyphs) {
                    umap.entry(glyph as u16).or_insert_with(|| text.to_owned());
                }
            }
            SceneKind::Image(image) => {
                if image.dest_rect.width <= 0.0 || image.dest_rect.height <= 0.0 {
                    continue;
                }
                if !resources.contains_image(image.image_id) {
                    return Err(PdfError::UnknownImage {
                        image_id: image.image_id,
                    });
                }
                out.used_images.insert(image.image_id);
            }
            SceneKind::Group(group) => {
                collect_export_resources(&group.children, resources, out, depth + 1)?;
            }
            SceneKind::Path(_) | SceneKind::LinkAnnotation(_) => {}
        }
    }
    Ok(())
}

fn is_cmyk_image(decoded: &DecodedImage) -> bool {
    matches!(
        decoded,
        DecodedImage::Jpeg {
            color_space: ImageColorSpace::Cmyk,
            ..
        } | DecodedImage::FlateRaster {
            color_space: ImageColorSpace::Cmyk,
            ..
        }
    )
}

fn allocate_struct_tree(
    lowered_pages: &[CompactedPageContent],
    alloc: &mut ObjIdAllocator,
) -> Result<StructTreeAlloc, PdfError> {
    let pdf2_ns_ref = alloc.alloc()?;
    let struct_tree_root_ref = alloc.alloc()?;
    let doc_elem_ref = alloc.alloc()?;
    let parent_tree_ref = alloc.alloc()?;

    let mut page_elem_refs = Vec::with_capacity(lowered_pages.len());
    let mut page_parent_arr_refs = Vec::with_capacity(lowered_pages.len());

    for lowered in lowered_pages {
        if let Some(capture) = &lowered.struct_capture {
            let elem_refs = alloc.alloc_n(capture.elements.len())?;
            let arr_ref = if capture.mcid_to_elem.is_empty() {
                None
            } else {
                Some(alloc.alloc()?)
            };
            page_elem_refs.push(elem_refs);
            page_parent_arr_refs.push(arr_ref);
        } else {
            page_elem_refs.push(Vec::new());
            page_parent_arr_refs.push(None);
        }
    }

    let mut next_key =
        i32::try_from(lowered_pages.len()).map_err(|_| PdfError::IntegerOverflow {
            context: "ParentTreeNextKey",
        })?;
    let mut link_struct_parents = Vec::new();
    let mut link_elem_refs = Vec::new();

    for (page_idx, lowered) in lowered_pages.iter().enumerate() {
        let Some(capture) = &lowered.struct_capture else {
            continue;
        };
        for (elem_idx, elem) in capture.elements.iter().enumerate() {
            for child in &elem.children {
                if let StructChildNode::LinkAnnot(link_idx) = *child {
                    let key = next_key;
                    next_key = next_key.checked_add(1).ok_or(PdfError::IntegerOverflow {
                        context: "ParentTreeNextKey",
                    })?;
                    link_struct_parents.push((page_idx, link_idx, key));
                    link_elem_refs.push((key, page_elem_refs[page_idx][elem_idx]));
                }
            }
        }
    }

    Ok(StructTreeAlloc {
        pdf2_ns_ref,
        struct_tree_root_ref,
        doc_elem_ref,
        parent_tree_ref,
        page_elem_refs,
        page_parent_arr_refs,
        link_struct_parents,
        link_elem_refs,
        parent_tree_next_key: next_key,
    })
}

fn compute_doc_fingerprint(
    doc: &DocumentScene,
    properties: &PropertyObjects,
    config: &ExportConfig,
) -> [u8; 32] {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"hlx-pdf-inc:export-fp:v1");
    hasher.update(&config.doc_seed);
    hasher.update(&(doc.pages.len() as u64).to_le_bytes());
    for page in &doc.pages {
        hasher.update(page.pdf_hash.as_bytes());
    }
    for (_, object) in &properties.objects {
        hasher.update(object.as_bytes());
    }
    *hasher.finalize().as_bytes()
}

struct DirectObjWriter<'a> {
    out: &'a mut Vec<u8>,
    entries: BTreeMap<i32, XrefEntry>,
}

impl<'a> DirectObjWriter<'a> {
    fn new(out: &'a mut Vec<u8>) -> Self {
        Self {
            out,
            entries: BTreeMap::new(),
        }
    }

    fn emit_chunk(&mut self, obj_ref: Ref, chunk: &Chunk) {
        let offset = self.out.len() as u64;
        self.entries.insert(
            obj_ref.get(),
            XrefEntry::InUse {
                offset,
                generation: 0,
            },
        );
        self.out.extend_from_slice(chunk.as_bytes());
    }

    #[allow(clippy::too_many_arguments)]
    fn write_catalog(
        &mut self,
        catalog_ref: Ref,
        pages_root_ref: Ref,
        metadata_ref: Option<Ref>,
        icc_ref: Option<Ref>,
        struct_tree_root_ref: Option<Ref>,
        links: CatalogLinks,
        config: &ExportConfig,
    ) {
        let mut chunk = Chunk::with_settings(Settings { pretty: false });
        let mut catalog = chunk
            .indirect(catalog_ref)
            .start::<pdf_writer::writers::Catalog<'_>>();
        catalog.pages(pages_root_ref);
        links.write_into(&mut catalog);
        if let Some(meta_ref) = metadata_ref {
            catalog.metadata(meta_ref);
        }
        if let Some(icc_obj_ref) = icc_ref {
            let mut intents = catalog.output_intents();
            let mut oi = intents.push();
            oi.subtype(OutputIntentSubtype::PDFA);
            oi.output_condition(TextStr("sRGB IEC61966-2.1"));
            oi.output_condition_identifier(TextStr("sRGB"));
            oi.registry_name(TextStr("http://www.color.org"));
            oi.info(TextStr("sRGB IEC61966-2.1"));
            oi.dest_output_profile(icc_obj_ref);
            oi.finish();
            intents.finish();
        }
        if config.profile.is_pdf_ua2() {
            catalog.mark_info().marked(true);
            catalog.lang(TextStr(config.metadata.language.trim()));
            catalog.viewer_preferences().display_doc_title(true);
            if let Some(str_ref) = struct_tree_root_ref {
                catalog.pair(Name(b"StructTreeRoot"), str_ref);
            }
        }
        catalog.finish();
        self.emit_chunk(catalog_ref, &chunk);
    }

    fn write_xmp_metadata(&mut self, meta_ref: Ref, xmp_bytes: &[u8]) {
        let mut chunk = Chunk::with_settings(Settings { pretty: false });
        // MUST remain uncompressed (no /Filter) per ISO 16684 / PDF/A-4.
        let metadata = chunk.metadata(meta_ref, xmp_bytes);
        metadata.finish();
        self.emit_chunk(meta_ref, &chunk);
    }

    fn write_icc_profile(&mut self, icc_ref: Ref, compressed_icc: &[u8]) {
        let mut chunk = Chunk::with_settings(Settings { pretty: false });
        let mut icc = chunk.icc_profile(icc_ref, compressed_icc);
        icc.n(3);
        icc.range([0.0, 1.0, 0.0, 1.0, 0.0, 1.0]);
        icc.filter(Filter::FlateDecode);
        icc.finish();
        self.emit_chunk(icc_ref, &chunk);
    }

    fn write_subset_font_stream(&mut self, sub: &SubsetFont, compressed_font: &[u8]) {
        let mut chunk = Chunk::with_settings(Settings { pretty: false });
        let mut ff = chunk.stream(sub.refs.font_file_ref, compressed_font);
        ff.filter(Filter::FlateDecode);
        match sub.metrics.format {
            FontProgramFormat::TrueType => {
                ff.pair(Name(b"Length1"), sub.subset_bytes.len() as i32);
            }
            FontProgramFormat::OpenTypeCff => {
                ff.pair(Name(b"Subtype"), Name(b"OpenType"));
            }
        }
        ff.finish();
        self.emit_chunk(sub.refs.font_file_ref, &chunk);
    }

    fn write_tounicode_stream(&mut self, tounicode_ref: Ref, compressed_cmap: &[u8]) {
        let mut chunk = Chunk::with_settings(Settings { pretty: false });
        let mut cmap = chunk.cmap(tounicode_ref, compressed_cmap);
        cmap.filter(Filter::FlateDecode);
        cmap.finish();
        self.emit_chunk(tounicode_ref, &chunk);
    }

    fn write_image_xobject(&mut self, entry: &CompactImageEntry, decoded: &DecodedImage) {
        match decoded {
            DecodedImage::Jpeg {
                width,
                height,
                bits_per_component,
                color_space,
                raw_bytes,
            } => {
                let mut chunk = Chunk::with_settings(Settings { pretty: false });
                let mut img = chunk.image_xobject(entry.xobject_ref, raw_bytes);
                img.width(*width as i32);
                img.height(*height as i32);
                img.color_space_name(color_space_name(*color_space));
                img.bits_per_component(i32::from(*bits_per_component));
                img.filter(Filter::DctDecode);
                img.finish();
                self.emit_chunk(entry.xobject_ref, &chunk);
            }
            DecodedImage::FlateRaster {
                width,
                height,
                bits_per_component,
                color_space,
                compressed_samples,
                compressed_smask,
            } => {
                if let (Some(smask_ref), Some(smask_data)) = (entry.smask_ref, compressed_smask) {
                    let mut chunk = Chunk::with_settings(Settings { pretty: false });
                    let mut smask = chunk.image_xobject(smask_ref, smask_data);
                    smask.width(*width as i32);
                    smask.height(*height as i32);
                    smask.color_space_name(Name(b"DeviceGray"));
                    smask.bits_per_component(i32::from(*bits_per_component));
                    smask.filter(Filter::FlateDecode);
                    smask.finish();
                    self.emit_chunk(smask_ref, &chunk);
                }
                let mut chunk = Chunk::with_settings(Settings { pretty: false });
                let mut img = chunk.image_xobject(entry.xobject_ref, compressed_samples);
                img.width(*width as i32);
                img.height(*height as i32);
                img.color_space_name(color_space_name(*color_space));
                img.bits_per_component(i32::from(*bits_per_component));
                img.filter(Filter::FlateDecode);
                if let Some(smask_ref) = entry.smask_ref {
                    img.s_mask(smask_ref);
                }
                img.finish();
                self.emit_chunk(entry.xobject_ref, &chunk);
            }
            DecodedImage::FormXObject {
                width,
                height,
                compressed_content,
            } => {
                let mut chunk = Chunk::with_settings(Settings { pretty: false });
                let mut form = chunk.form_xobject(entry.xobject_ref, compressed_content);
                form.bbox(PdfRect::new(0.0, 0.0, *width, *height));
                form.matrix([1.0 / *width, 0.0, 0.0, 1.0 / *height, 0.0, 0.0]);
                form.filter(Filter::FlateDecode);
                form.finish();
                self.emit_chunk(entry.xobject_ref, &chunk);
            }
            DecodedImage::ImportedPdf(form) => {
                for (obj_ref, chunk) in form.renumbered(entry.xobject_ref, &entry.dependency_refs) {
                    self.emit_chunk(obj_ref, &chunk);
                }
            }
        }
    }

    fn write_compressed_stream(&mut self, stream_ref: Ref, compressed: &[u8]) {
        let mut chunk = Chunk::with_settings(Settings { pretty: false });
        let mut stream = chunk.stream(stream_ref, compressed);
        stream.filter(Filter::FlateDecode);
        stream.finish();
        self.emit_chunk(stream_ref, &chunk);
    }

    fn into_entries(self) -> BTreeMap<i32, XrefEntry> {
        self.entries
    }
}

/// Collects non-stream dictionaries/arrays and packs them into Flate-compressed `/Type /ObjStm`
/// streams (ISO 32000-2 §7.5.7).
struct ObjStmPacker {
    objects: Vec<(Ref, Vec<u8>)>,
}

impl ObjStmPacker {
    fn new() -> Self {
        Self {
            objects: Vec::new(),
        }
    }

    fn push<F>(&mut self, obj_ref: Ref, f: F)
    where
        F: FnOnce(pdf_writer::Obj<'_>),
    {
        let mut chunk = Chunk::with_settings(Settings { pretty: false });
        f(chunk.indirect(obj_ref));
        self.push_chunk(obj_ref, &chunk);
    }

    /// Adds an object that `chunk` holds alone.
    fn push_chunk(&mut self, obj_ref: Ref, chunk: &Chunk) {
        let bytes = chunk.as_bytes();
        // Strip leading `<id> 0 obj\n` and trailing `\nendobj\n` produced by `Chunk::indirect`.
        let start = bytes
            .iter()
            .position(|&b| b == b'\n')
            .map_or(0, |idx| idx + 1);
        let trimmed_end = bytes.trim_ascii_end();
        let body_end = trimmed_end.strip_suffix(b"endobj").unwrap_or(trimmed_end);
        let body = body_end[start.min(body_end.len())..].trim_ascii().to_vec();
        self.objects.push((obj_ref, body));
    }

    fn flush(
        mut self,
        out: &mut Vec<u8>,
        alloc: &mut ObjIdAllocator,
        xref_entries: &mut BTreeMap<i32, XrefEntry>,
    ) -> Result<(), PdfError> {
        self.objects.sort_by_key(|(r, _)| r.get());

        for batch in self.objects.chunks(MAX_OBJ_STM_OBJECTS) {
            let obj_stm_ref = alloc.alloc()?;
            let mut header = String::new();
            let mut bodies = Vec::new();
            for (idx, (obj_ref, body)) in batch.iter().enumerate() {
                if idx > 0 {
                    header.push(' ');
                }
                let _ = write!(header, "{} {}", obj_ref.get(), bodies.len());
                bodies.extend_from_slice(body);
                bodies.push(b'\n');
            }
            header.push('\n');
            let first = header.len();

            let mut uncompressed = Vec::with_capacity(first + bodies.len());
            uncompressed.extend_from_slice(header.as_bytes());
            uncompressed.extend_from_slice(&bodies);

            let compressed = compress_to_vec_zlib(&uncompressed, ZLIB_LEVEL);

            let stm_offset = out.len() as u64;
            let mut chunk = Chunk::with_settings(Settings { pretty: false });
            let mut stm = chunk.stream(obj_stm_ref, &compressed);
            stm.pair(Name(b"Type"), Name(b"ObjStm"));
            stm.pair(Name(b"N"), batch.len() as i32);
            stm.pair(Name(b"First"), first as i32);
            stm.filter(Filter::FlateDecode);
            stm.finish();
            out.extend_from_slice(chunk.as_bytes());

            xref_entries.insert(
                obj_stm_ref.get(),
                XrefEntry::InUse {
                    offset: stm_offset,
                    generation: 0,
                },
            );
            for (idx, (obj_ref, _)) in batch.iter().enumerate() {
                xref_entries.insert(
                    obj_ref.get(),
                    XrefEntry::Compressed {
                        obj_stm_id: obj_stm_ref.get(),
                        index: idx as u16,
                    },
                );
            }
        }
        Ok(())
    }
}

fn pack_subset_font_dicts(packer: &mut ObjStmPacker, sub: &SubsetFont) {
    let m = &sub.metrics;
    let refs = sub.refs;
    let subset_ps = sub.subset_postscript_name.clone();

    packer.push(refs.font_ref, |obj| {
        let mut type0 = obj.start::<pdf_writer::writers::Type0Font<'_>>();
        type0.base_font(Name(subset_ps.as_bytes()));
        type0.encoding_predefined(Name(b"Identity-H"));
        type0.descendant_font(refs.cid_font_ref);
        type0.to_unicode(refs.tounicode_ref);
        type0.finish();
    });

    let subset_ps_cid = sub.subset_postscript_name.clone();
    let format = m.format;
    let default_w = sub.remapped_default_width;
    let w_entries = sub.remapped_w_entries.clone();
    packer.push(refs.cid_font_ref, |obj| {
        let mut cid = obj.start::<pdf_writer::writers::CidFont<'_>>();
        match format {
            FontProgramFormat::TrueType => {
                cid.subtype(CidFontType::Type2);
            }
            FontProgramFormat::OpenTypeCff => {
                cid.subtype(CidFontType::Type0);
            }
        }
        cid.base_font(Name(subset_ps_cid.as_bytes()));
        cid.system_info(SystemInfo {
            registry: Str(b"Adobe"),
            ordering: Str(b"Identity"),
            supplement: 0,
        });
        cid.font_descriptor(refs.descriptor_ref);
        cid.default_width(f32::from(default_w));
        if !w_entries.is_empty() {
            let mut widths = cid.widths();
            for entry in w_entries {
                match entry {
                    CidWidthEntry::Range {
                        start_cid,
                        end_cid,
                        width,
                    } => {
                        widths.same(start_cid, end_cid, f32::from(width));
                    }
                    CidWidthEntry::List {
                        start_cid,
                        widths: ws,
                    } => {
                        widths.consecutive(start_cid, ws.into_iter().map(f32::from));
                    }
                }
            }
        }
        if format == FontProgramFormat::TrueType {
            cid.cid_to_gid_map_predefined(Name(b"Identity"));
        }
        cid.finish();
    });

    let subset_ps_desc = sub.subset_postscript_name.clone();
    let flags = m.flags;
    let bbox = m.font_bbox;
    let italic_angle = m.italic_angle;
    let ascent = m.ascent;
    let descent = m.descent;
    let cap_height = m.cap_height;
    let stem_v = m.stem_v;
    packer.push(refs.descriptor_ref, |obj| {
        let mut desc = obj.start::<pdf_writer::writers::FontDescriptor<'_>>();
        desc.name(Name(subset_ps_desc.as_bytes()));
        desc.flags(FontFlags::from_bits_truncate(flags));
        desc.bbox(PdfRect::new(
            bbox[0] as f32,
            bbox[1] as f32,
            bbox[2] as f32,
            bbox[3] as f32,
        ));
        desc.italic_angle(italic_angle);
        desc.ascent(ascent as f32);
        desc.descent(descent as f32);
        desc.cap_height(cap_height as f32);
        desc.stem_v(stem_v as f32);
        match format {
            FontProgramFormat::TrueType => {
                desc.font_file2(refs.font_file_ref);
            }
            FontProgramFormat::OpenTypeCff => {
                desc.font_file3(refs.font_file_ref);
            }
        }
        desc.finish();
    });
}

#[allow(clippy::too_many_arguments)]
fn pack_link_annot(
    packer: &mut ObjStmPacker,
    annot_ref: Ref,
    page_ref: Ref,
    link: &CollectedLink,
    struct_parent: Option<i32>,
    struct_dests: Option<&[Ref]>,
    tree: &BalancedPageTree,
    doc: &DocumentScene,
) -> Result<(), PdfError> {
    let target = link.target.clone();
    let bbox = link.pdf_bbox;
    let internal_dest = if let LinkTarget::InternalPage { page, y_pt } = &target {
        let target_idx = *page as usize;
        let target_ref = tree
            .page_ref(target_idx)
            .ok_or(PdfError::PageIndexOutOfBounds {
                page_index: target_idx,
                page_count: tree.page_count(),
            })?;
        let top_pdf = doc
            .pages
            .get(target_idx)
            .map_or(0.0f32, |p| canon_f32((p.size.height - *y_pt).max(0.0)));
        let struct_ref = struct_dests.and_then(|s| s.get(target_idx).copied());
        Some((target_ref, top_pdf, struct_ref))
    } else {
        None
    };
    let named_struct_dest = if let LinkTarget::NamedDest(name) = &target {
        struct_dests.and_then(|s| {
            let &(page, y_pt) = doc.properties.destinations.get(name)?;
            let target_idx = page as usize;
            let struct_ref = s.get(target_idx).copied()?;
            let top_pdf = doc
                .pages
                .get(target_idx)
                .map_or(0.0f32, |p| canon_f32((p.size.height - y_pt).max(0.0)));
            Some((struct_ref, top_pdf))
        })
    } else {
        None
    };

    packer.push(annot_ref, |obj| {
        let mut annot = obj.start::<pdf_writer::writers::Annotation<'_>>();
        annot.subtype(AnnotationType::Link);
        annot.rect(PdfRect::new(bbox[0], bbox[1], bbox[2], bbox[3]));
        write_link_border(&mut annot, link.border.as_ref());
        // Frames are for the screen only.
        if link.border.is_none() {
            annot.flags(AnnotationFlags::PRINT);
        }
        annot.page(page_ref);
        if let Some(sp) = struct_parent {
            annot.struct_parent(sp);
        }
        match &target {
            LinkTarget::InternalPage { page, .. } => {
                if let Some((target_ref, top_pdf, struct_ref)) = internal_dest {
                    if let Some(sref) = struct_ref {
                        let mut act = annot.insert(Name(b"A")).dict();
                        act.pair(Name(b"S"), Name(b"GoTo"));
                        let mut dest = act.insert(Name(b"D")).array();
                        dest.item(target_ref);
                        dest.item(Name(b"XYZ"));
                        dest.item(Null);
                        dest.item(top_pdf);
                        dest.item(Null);
                        drop(dest);
                        let mut sd = act.insert(Name(b"SD")).array();
                        sd.item(sref);
                        sd.item(Name(b"XYZ"));
                        sd.item(Null);
                        sd.item(top_pdf);
                        sd.item(Null);
                    } else {
                        let mut dest = annot.insert(Name(b"Dest")).array();
                        dest.item(target_ref);
                        dest.item(Name(b"XYZ"));
                        dest.item(Null);
                        dest.item(top_pdf);
                        dest.item(Null);
                    }
                }
                if struct_parent.is_some() {
                    annot.contents(TextStr(&format!("Link to page {}", page + 1)));
                }
            }
            LinkTarget::NamedDest(name) => {
                if let Some((sref, top_pdf)) = named_struct_dest {
                    let mut act = annot.insert(Name(b"A")).dict();
                    act.pair(Name(b"S"), Name(b"GoTo"));
                    act.pair(Name(b"D"), Str(name.as_bytes()));
                    let mut sd = act.insert(Name(b"SD")).array();
                    sd.item(sref);
                    sd.item(Name(b"XYZ"));
                    sd.item(Null);
                    sd.item(top_pdf);
                    sd.item(Null);
                } else {
                    annot.pair(Name(b"Dest"), Str(name.as_bytes()));
                }
                if struct_parent.is_some() {
                    annot.contents(TextStr(name));
                }
            }
            LinkTarget::ExternalUri(uri) => {
                let mut action = annot.action();
                action.action_type(pdf_writer::types::ActionType::Uri);
                action.uri(Str(uri.as_bytes()));
                drop(action);
                if struct_parent.is_some() {
                    annot.contents(TextStr(uri));
                }
            }
        }
        annot.finish();
    });
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn pack_page_tree(
    packer: &mut ObjStmPacker,
    branch: &PagesBranch,
    doc: &DocumentScene,
    page_annot_refs: &[Vec<Ref>],
    page_resources: &[ResourceRefs],
    tagged: bool,
) -> Result<(), PdfError> {
    let parent = branch.parent;
    let kids = branch.child_refs();
    let count = branch.total_page_count as i32;
    packer.push(branch.obj_ref, |obj| {
        let mut pages = obj.start::<pdf_writer::writers::Pages<'_>>();
        if let Some(parent_ref) = parent {
            pages.parent(parent_ref);
        }
        pages.kids(kids);
        pages.count(count);
        pages.finish();
    });

    for child in &branch.children {
        match child {
            PageTreeNode::Branch(sub) => {
                pack_page_tree(packer, sub, doc, page_annot_refs, page_resources, tagged)?;
            }
            PageTreeNode::Leaf(leaf) => {
                pack_page_leaf(packer, leaf, doc, page_annot_refs, page_resources, tagged)?;
            }
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn pack_page_leaf(
    packer: &mut ObjStmPacker,
    leaf: &PageLeaf,
    doc: &DocumentScene,
    page_annot_refs: &[Vec<Ref>],
    page_resources: &[ResourceRefs],
    tagged: bool,
) -> Result<(), PdfError> {
    let idx = leaf.page_index as usize;
    let page_scene = doc.pages.get(idx).ok_or(PdfError::PageIndexOutOfBounds {
        page_index: idx,
        page_count: doc.pages.len(),
    })?;
    let refs = page_resources
        .get(idx)
        .ok_or(PdfError::PageIndexOutOfBounds {
            page_index: idx,
            page_count: page_resources.len(),
        })?;
    let annot_refs = page_annot_refs.get(idx).map(Vec::as_slice).unwrap_or(&[]);
    let media_box: Size = page_scene.size;

    packer.push(leaf.obj_ref, |obj| {
        let mut page = obj.start::<pdf_writer::writers::Page<'_>>();
        page.parent(leaf.parent);
        page.media_box(PdfRect::new(
            0.0,
            0.0,
            canon_f32(media_box.width),
            canon_f32(media_box.height),
        ));
        page.contents(leaf.content_ref);

        let mut resources = page.resources();
        refs.write_into(&mut resources);
        resources.finish();

        if !annot_refs.is_empty() {
            page.annotations(annot_refs.iter().copied());
        }
        if tagged {
            page.struct_parents(idx as i32);
            page.tab_order(pdf_writer::types::TabOrder::StructureOrder);
        }
        page.finish();
    });
    Ok(())
}

fn pack_struct_tree(
    packer: &mut ObjStmPacker,
    sa: &StructTreeAlloc,
    leaves: &[(Ref, Ref, Ref)],
    lowered_pages: &[CompactedPageContent],
    page_annot_refs: &[Vec<Ref>],
) {
    // PDF 2.0 standard structure namespace: http://iso.org/pdf2/ssn
    packer.push(sa.pdf2_ns_ref, |obj| {
        obj.start::<pdf_writer::writers::Namespace<'_>>().pdf_2_ns();
    });

    // Collect top-level /Document children in document page order.
    let mut doc_children = Vec::new();
    for (page_idx, lowered) in lowered_pages.iter().enumerate() {
        if let Some(capture) = &lowered.struct_capture {
            for &root_idx in &capture.root_children {
                doc_children.push(sa.page_elem_refs[page_idx][root_idx]);
            }
        }
    }

    // /StructTreeRoot
    packer.push(sa.struct_tree_root_ref, |obj| {
        let mut root = obj.start::<pdf_writer::writers::StructTreeRoot<'_>>();
        root.child(sa.doc_elem_ref);
        root.pair(Name(b"ParentTree"), sa.parent_tree_ref);
        root.parent_tree_next_key(sa.parent_tree_next_key);
        root.namespaces().item(sa.pdf2_ns_ref);
        root.finish();
    });

    // Root /Document element.
    packer.push(sa.doc_elem_ref, |obj| {
        let mut elem = obj.start::<pdf_writer::writers::StructElement<'_>>();
        elem.kind_2(StructRole2::Document, sa.pdf2_ns_ref);
        elem.parent(sa.struct_tree_root_ref);
        if !doc_children.is_empty() {
            let mut kids = elem.children();
            for &kid_ref in &doc_children {
                kids.struct_element(kid_ref);
            }
        }
        elem.finish();
    });

    // Per-page structure elements and ParentTree MCID arrays.
    for (page_idx, ((page_ref, _, _), lowered)) in
        leaves.iter().zip(lowered_pages.iter()).enumerate()
    {
        let Some(capture) = &lowered.struct_capture else {
            continue;
        };
        let elem_refs = &sa.page_elem_refs[page_idx];

        // Compute parent Ref for each element on this page.
        let mut parent_refs = vec![sa.doc_elem_ref; capture.elements.len()];
        for (elem_idx, elem) in capture.elements.iter().enumerate() {
            for child in &elem.children {
                if let StructChildNode::Elem(child_idx) = *child {
                    parent_refs[child_idx] = elem_refs[elem_idx];
                }
            }
        }

        for (elem_idx, elem) in capture.elements.iter().enumerate() {
            let elem_ref = elem_refs[elem_idx];
            let parent_ref = parent_refs[elem_idx];
            let role = elem.role;
            let alt = elem.alt.clone();
            let children = elem.children.clone();
            let pg_ref = *page_ref;
            let annot_refs = &page_annot_refs[page_idx];

            packer.push(elem_ref, |obj| {
                let mut se = obj.start::<pdf_writer::writers::StructElement<'_>>();
                se.kind_2(role, sa.pdf2_ns_ref);
                se.parent(parent_ref);
                se.page(pg_ref);
                if let Some(alt_str) = &alt {
                    se.alt(TextStr(alt_str));
                }
                if children.len() == 1 {
                    match children[0] {
                        StructChildNode::Mcid(mcid) => {
                            se.pair(Name(b"K"), mcid);
                        }
                        StructChildNode::Elem(child_idx) => {
                            se.child(elem_refs[child_idx]);
                        }
                        StructChildNode::LinkAnnot(link_idx) => {
                            if let Some(&annot_ref) = annot_refs.get(link_idx) {
                                let mut objr = se.object_child();
                                objr.page(pg_ref);
                                objr.object(annot_ref);
                            }
                        }
                    }
                } else if !children.is_empty() {
                    let mut kids = se.children();
                    for child in &children {
                        match *child {
                            StructChildNode::Mcid(mcid) => {
                                kids.marked_content_id(mcid);
                            }
                            StructChildNode::Elem(child_idx) => {
                                kids.struct_element(elem_refs[child_idx]);
                            }
                            StructChildNode::LinkAnnot(link_idx) => {
                                if let Some(&annot_ref) = annot_refs.get(link_idx) {
                                    let mut objr = kids.object_ref();
                                    objr.page(pg_ref);
                                    objr.object(annot_ref);
                                }
                            }
                        }
                    }
                }
                se.finish();
            });
        }

        if let Some(arr_ref) = sa.page_parent_arr_refs[page_idx] {
            let mcid_refs: Vec<Ref> = capture
                .mcid_to_elem
                .iter()
                .map(|&elem_idx| elem_refs[elem_idx])
                .collect();
            packer.push(arr_ref, |obj| {
                obj.array().typed().items(mcid_refs);
            });
        }
    }

    // /ParentTree number tree mapping page /StructParents indices and link /StructParent keys.
    let mut nums_entries: Vec<(i32, Ref)> = Vec::new();
    for (page_idx, arr_ref_opt) in sa.page_parent_arr_refs.iter().enumerate() {
        if let Some(arr_ref) = *arr_ref_opt {
            nums_entries.push((page_idx as i32, arr_ref));
        }
    }
    nums_entries.extend(sa.link_elem_refs.iter().copied());
    nums_entries.sort_by_key(|&(k, _)| k);

    packer.push(sa.parent_tree_ref, |obj| {
        let mut nt = obj.start::<pdf_writer::writers::NumberTree<'_, Ref>>();
        let mut nums = nt.nums();
        for (key, target_ref) in &nums_entries {
            nums.insert(*key, *target_ref);
        }
        nums.finish();
    });
}

fn color_space_name(cs: ImageColorSpace) -> Name<'static> {
    match cs {
        ImageColorSpace::Gray => Name(b"DeviceGray"),
        ImageColorSpace::Rgb => Name(b"DeviceRGB"),
        ImageColorSpace::Cmyk => Name(b"DeviceCMYK"),
    }
}

#[inline]
fn canon_f32(value: f64) -> f32 {
    let f = value as f32;
    if f == 0.0 { 0.0 } else { f }
}
