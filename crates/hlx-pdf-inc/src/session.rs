use std::collections::{BTreeMap, BTreeSet};

use hlx_scene::{
    ContentHash, DocumentDiff, DocumentScene, FontId, ImageId, ImageResource, LinkTarget,
    MAX_GROUP_DEPTH, ResourceRegistry, SceneItem, SceneKind, Size,
};
use miniz_oxide::deflate::compress_to_vec_zlib;
use pdf_writer::types::{AnnotationType, CidFontType, FontFlags, SystemInfo};
use pdf_writer::{Chunk, Filter, Finish, Name, Null, Rect as PdfRect, Ref, Settings, Str};

use crate::acroform::{
    CollectedFormField, WidgetRefs, collect_form_fields, write_catalog_acroform, write_helv_font,
    write_widget_and_appearances,
};
use crate::allocator::ObjIdAllocator;
use crate::content::{
    AlphaStateKey, CollectedLink, LoweredPageContent, ResourceRefs, UsedResources, all_ext_gstates,
    lower_page_scene, write_link_border,
};
use crate::error::{PdfError, image_error_reason};
use crate::export::ExportConfig;
use crate::font_registry::{CidWidthEntry, FontProgramFormat, LiveFontEntry, LiveFontRegistry};
use crate::image_codec::{DecodedImage, ImageColorSpace, decode_image_for_pdf};
use crate::image_registry::{LiveImageEntry, LiveImageRegistry};
use crate::page_tree::{BalancedPageTree, PageLeaf, PageTreeNode, PagesBranch};
use crate::properties::{CatalogLinks, InfoTexts, PropertyObjects, PropertyRefs};
use crate::xref::{XrefEmitParams, XrefEntry, append_xref_stream_and_trailer};

/// Default zlib compression level for embedded font and ToUnicode streams.
const ZLIB_LEVEL: u8 = 6;

/// PDF header version emitted on Revision 0 of an [`IncrementalPdfSession`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum PdfVersion {
    /// ISO 32000-1 (`%PDF-1.7`).
    Pdf17,
    /// ISO 32000-2 (`%PDF-2.0`).
    #[default]
    Pdf20,
}

impl PdfVersion {
    /// Returns the Revision 0 header including 4 high-bit binary comment bytes per ISO 32000-2 §7.5.2.
    #[must_use]
    pub const fn header_bytes(self) -> &'static [u8] {
        match self {
            Self::Pdf17 => b"%PDF-1.7\n%\xE2\xE3\xCF\xD3\n",
            Self::Pdf20 => b"%PDF-2.0\n%\xE2\xE3\xCF\xD3\n",
        }
    }
}

/// Exact append-only byte patch emitted by [`IncrementalPdfSession::initialize`] or
/// [`IncrementalPdfSession::apply_diff`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RevisionPatch {
    /// Revision number (`0` for the base PDF from `initialize`, `1..` for incremental updates).
    pub revision: u64,
    /// Byte offset in the full PDF where `appended_bytes` begins (`0` for Revision 0).
    pub base_byte_offset: u64,
    /// Raw bytes appended to the PDF stream for this revision (includes delta `/Type /XRef` and `%%EOF`).
    pub appended_bytes: Vec<u8>,
    /// Sorted 0-based page indices whose content or placement was updated in this revision.
    pub dirty_pages: Vec<u32>,
}

/// An image that a page shows as a placeholder because it cannot be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageFailure {
    /// One of the scene images with this content.
    pub image_id: ImageId,
    /// Content hash of the image file.
    pub content_hash: ContentHash,
    /// Why the image cannot be read.
    pub reason: String,
}

/// Why an image became a placeholder. Kept per [`ContentHash`], so that a bad file is decoded once.
#[derive(Debug, Clone, PartialEq, Eq)]
enum ImageProblem {
    /// No bytes were supplied. Supplying them later replaces the placeholder.
    Missing,
    /// The bytes cannot be decoded.
    Unreadable(String),
}

/// Cached per-leaf metadata enabling cheap `/Page` dict re-emission during B-tree splits/merges.
#[derive(Debug, Clone, PartialEq)]
struct PageEmitMeta {
    media_box: Size,
    /// Images of the page and its layers.
    images: BTreeSet<ImageId>,
    used: UsedResources,
    annot_refs: Vec<Ref>,
    widget_refs: Vec<Ref>,
    widget_object_ids: Vec<i32>,
    layer_refs: Vec<Ref>,
}

impl PageEmitMeta {
    /// Objects that are replaced together with the content of the page.
    fn extra_objects(&self) -> impl Iterator<Item = i32> + '_ {
        let refs = self.annot_refs.iter().chain(&self.layer_refs);
        refs.map(|id| id.get())
            .chain(self.widget_object_ids.iter().copied())
    }
}

fn all_images(lowered: &LoweredPageContent) -> BTreeSet<ImageId> {
    let inner = lowered.layers.iter().flat_map(|layer| &layer.used.images);
    lowered.used.images.iter().chain(inner).copied().collect()
}

/// Looks up the objects behind the names of a page or layer.
fn resource_refs(
    used: &UsedResources,
    font_registry: &LiveFontRegistry,
    image_registry: &LiveImageRegistry,
    ext_gstates: &BTreeMap<AlphaStateKey, Ref>,
    layer_refs: &[Ref],
) -> Result<ResourceRefs, PdfError> {
    let mut resources = ResourceRefs::default();
    for &font_id in &used.fonts {
        let refs = font_registry
            .refs(font_id)
            .ok_or(PdfError::UnknownFont { font_id })?;
        let name = LiveFontRegistry::pdf_resource_name(font_id);
        resources.fonts.push((name, refs.font_ref));
    }
    for &image_id in &used.images {
        let id = image_registry
            .xobject_ref(image_id)
            .ok_or(PdfError::UnknownImage { image_id })?;
        let name = LiveImageRegistry::pdf_resource_name(image_id);
        resources.x_objects.push((name, id));
    }
    resources.add_common(used, ext_gstates, layer_refs);
    Ok(resources)
}

/// Bookmarks and other properties of the document as the file has them.
#[derive(Debug, Clone, Default, PartialEq)]
struct WrittenProperties {
    info: Option<Ref>,
    catalog: CatalogLinks,
    objects: BTreeMap<i32, ContentHash>,
}

impl WrittenProperties {
    fn of(properties: &PropertyObjects) -> Self {
        Self {
            info: properties.info,
            catalog: properties.catalog,
            objects: properties.hashes(),
        }
    }
}

/// Append-only ISO 32000-2 §7.5.6 incremental PDF session using pure `/Type /XRef` streams.
#[derive(Debug)]
pub struct IncrementalPdfSession {
    version: PdfVersion,
    doc_seed: [u8; 16],
    initialized: bool,
    buffer: Vec<u8>,
    allocator: ObjIdAllocator,
    catalog_ref: Option<Ref>,
    page_tree: Option<BalancedPageTree>,
    font_registry: LiveFontRegistry,
    image_registry: LiveImageRegistry,
    font_bytes: BTreeMap<ContentHash, Vec<u8>>,
    image_bytes: BTreeMap<ContentHash, Vec<u8>>,
    image_problems: BTreeMap<ContentHash, ImageProblem>,
    ext_gstates: BTreeMap<AlphaStateKey, Ref>,
    page_meta: BTreeMap<Ref, PageEmitMeta>,
    form_helv_font_ref: Option<Ref>,
    written_acroform_fields: Vec<Ref>,
    property_refs: PropertyRefs,
    written_properties: WrittenProperties,
    prev_xref_offset: Option<u64>,
    prev_xref_obj_id: Option<i32>,
    revision_count: u64,
    live_obj_sizes: BTreeMap<i32, usize>,
    dead_bytes: usize,
}

impl IncrementalPdfSession {
    /// Creates a new uninitialized [`IncrementalPdfSession`].
    #[must_use]
    pub fn new(version: PdfVersion, doc_seed: [u8; 16]) -> Self {
        Self {
            version,
            doc_seed,
            initialized: false,
            buffer: Vec::new(),
            allocator: ObjIdAllocator::new(),
            catalog_ref: None,
            page_tree: None,
            font_registry: LiveFontRegistry::new(),
            image_registry: LiveImageRegistry::new(),
            font_bytes: BTreeMap::new(),
            image_bytes: BTreeMap::new(),
            image_problems: BTreeMap::new(),
            ext_gstates: BTreeMap::new(),
            page_meta: BTreeMap::new(),
            form_helv_font_ref: None,
            written_acroform_fields: Vec::new(),
            property_refs: PropertyRefs::default(),
            written_properties: WrittenProperties::default(),
            prev_xref_offset: None,
            prev_xref_obj_id: None,
            revision_count: 0,
            live_obj_sizes: BTreeMap::new(),
            dead_bytes: 0,
        }
    }

    /// Supplies raw OpenType/TrueType binary bytes keyed by their [`ContentHash`].
    pub fn provide_font_bytes(&mut self, content_hash: ContentHash, bytes: impl Into<Vec<u8>>) {
        self.font_bytes.insert(content_hash, bytes.into());
    }

    /// Returns `true` if the bytes of the font with `content_hash` have been provided.
    #[must_use]
    pub fn has_font_bytes(&self, content_hash: ContentHash) -> bool {
        self.font_bytes.contains_key(&content_hash)
    }

    /// Whether the image with `content_hash` was supplied.
    #[must_use]
    pub fn has_image_bytes(&self, content_hash: ContentHash) -> bool {
        self.image_bytes.contains_key(&content_hash)
    }

    /// Supplies raw image payload bytes (JPEG, PNG, or PDF Form XObject) keyed by [`ContentHash`].
    pub fn provide_image_bytes(&mut self, content_hash: ContentHash, bytes: impl Into<Vec<u8>>) {
        self.image_bytes.insert(content_hash, bytes.into());
    }

    /// Returns the images on current pages that are drawn as placeholders, one per distinct
    /// content, ordered by [`ImageId`].
    ///
    /// An image that cannot be decoded, or has no bytes, never fails a revision.
    #[must_use]
    pub fn image_failures(&self, resources: &ResourceRegistry) -> Vec<ImageFailure> {
        if self.image_problems.is_empty() {
            return Vec::new();
        }
        let used: BTreeSet<ImageId> = self
            .page_meta
            .values()
            .flat_map(|meta| meta.images.iter().copied())
            .collect();
        let mut seen = BTreeSet::new();
        used.into_iter()
            .filter_map(|image_id| {
                let content_hash = resources.image(image_id)?.content_hash;
                let reason = match self.image_problems.get(&content_hash)? {
                    ImageProblem::Missing => "no image data is available".to_string(),
                    ImageProblem::Unreadable(reason) => reason.clone(),
                };
                seen.insert(content_hash).then_some(ImageFailure {
                    image_id,
                    content_hash,
                    reason,
                })
            })
            .collect()
    }

    /// Emits Revision 0 containing the document catalog, balanced page tree, initial fonts/images,
    /// page content streams, link annotations, and pure `/Type /XRef` stream.
    pub fn initialize(
        &mut self,
        doc: &DocumentScene,
        resources: &ResourceRegistry,
    ) -> Result<RevisionPatch, PdfError> {
        if self.initialized {
            return Err(PdfError::SessionAlreadyInitialized);
        }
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

        // Gather required fonts and images across all pages and validate/decode upfront.
        let mut needed_fonts = BTreeSet::new();
        let mut needed_images = BTreeSet::new();
        for page in &doc.pages {
            collect_scene_resources(&page.items, &mut needed_fonts, &mut needed_images, 0)?;
        }

        let mut opt_fonts = needed_fonts.clone();
        for font_id in resources.font_ids() {
            if let Some(res) = resources.font(font_id)
                && self.font_bytes.contains_key(&res.content_hash)
            {
                opt_fonts.insert(font_id);
            }
        }
        let mut opt_images = needed_images.clone();
        for image_id in resources.image_ids() {
            if let Some(res) = resources.image(image_id)
                && self.image_bytes.contains_key(&res.content_hash)
            {
                opt_images.insert(image_id);
            }
        }

        // Ensure all required font/image payloads exist and decode cleanly before allocating IDs.
        for &font_id in &needed_fonts {
            let res = resources
                .font(font_id)
                .ok_or(PdfError::UnknownFont { font_id })?;
            if !self.font_bytes.contains_key(&res.content_hash) {
                return Err(PdfError::MissingFontData {
                    font_id,
                    content_hash: res.content_hash,
                });
            }
        }
        let mut decoded_images: BTreeMap<ContentHash, DecodedImage> = BTreeMap::new();
        let mut image_problems = self.image_problems.clone();
        for &image_id in &opt_images {
            let res = resources
                .image(image_id)
                .ok_or(PdfError::UnknownImage { image_id })?;
            if let std::collections::btree_map::Entry::Vacant(e) =
                decoded_images.entry(res.content_hash)
            {
                e.insert(decode_or_placeholder(
                    res,
                    &self.image_bytes,
                    &mut image_problems,
                ));
            }
        }

        // Work against temporary registries/allocator so any failure leaves `self` untouched.
        let mut alloc = ObjIdAllocator::new();
        let catalog_ref = alloc.alloc()?;
        let mut page_tree = BalancedPageTree::build_initial(doc.pages.len(), &mut alloc)?;
        let mut font_registry = LiveFontRegistry::new();
        let mut image_registry = LiveImageRegistry::new();

        for &font_id in &opt_fonts {
            let res = resources
                .font(font_id)
                .ok_or(PdfError::UnknownFont { font_id })?;
            let raw = self
                .font_bytes
                .get(&res.content_hash)
                .ok_or(PdfError::MissingFontData {
                    font_id,
                    content_hash: res.content_hash,
                })?;
            font_registry.register_font(res, raw, &mut alloc)?;
        }
        for &image_id in &opt_images {
            let res = resources
                .image(image_id)
                .ok_or(PdfError::UnknownImage { image_id })?;
            let has_smask = decoded_images
                .get(&res.content_hash)
                .is_some_and(DecodedImage::has_soft_mask);
            image_registry.register_image(res, has_smask, &mut alloc)?;
        }

        for page in &doc.pages {
            font_registry.record_shown_texts(page)?;
        }

        // Lower all pages.
        let mut lowered_pages = Vec::with_capacity(doc.pages.len());
        let mut new_ext_gstates: BTreeMap<AlphaStateKey, Ref> = BTreeMap::new();
        let mut page_meta = BTreeMap::new();
        let mut ext_gstates = BTreeMap::new();
        for page in &doc.pages {
            let lowered = lower_page_scene(page, &font_registry, &image_registry)?;
            for key in all_ext_gstates(&lowered.used, &lowered.layers) {
                if let std::collections::btree_map::Entry::Vacant(e) = ext_gstates.entry(key) {
                    let gs_ref = alloc.alloc()?;
                    e.insert(gs_ref);
                    new_ext_gstates.insert(key, gs_ref);
                }
            }
            lowered_pages.push(lowered);
        }

        // Allocate link annotation refs after all pages exist in `page_tree`.
        let mut page_annot_refs: Vec<Vec<Ref>> = Vec::with_capacity(lowered_pages.len());
        for lowered in &lowered_pages {
            let mut refs = Vec::with_capacity(lowered.links.len());
            for _ in &lowered.links {
                refs.push(alloc.alloc()?);
            }
            page_annot_refs.push(refs);
        }

        // Collect AcroForm fields and allocate widget + appearance stream refs.
        let mut collected_forms: Vec<Vec<CollectedFormField>> = Vec::with_capacity(doc.pages.len());
        let mut has_any_forms = false;
        for page in &doc.pages {
            let fields = collect_form_fields(&page.form_fields, page.size.height)?;
            if !fields.is_empty() {
                has_any_forms = true;
            }
            collected_forms.push(fields);
        }
        let form_helv_font_ref = if has_any_forms {
            Some(alloc.alloc()?)
        } else {
            None
        };
        let mut page_widget_refs: Vec<Vec<WidgetRefs>> = Vec::with_capacity(collected_forms.len());
        let mut all_acroform_fields: Vec<Ref> = Vec::new();
        for fields in &collected_forms {
            let mut wrefs = Vec::with_capacity(fields.len());
            for cf in fields {
                let wr = WidgetRefs::alloc_for(&cf.field, &mut alloc)?;
                all_acroform_fields.push(wr.annot_ref);
                wrefs.push(wr);
            }
            page_widget_refs.push(wrefs);
        }

        let mut property_refs = PropertyRefs::default();
        let properties = PropertyObjects::build(
            doc,
            &page_tree,
            &InfoTexts::of_document(&doc.properties),
            &mut property_refs,
            &mut alloc,
        )?;

        // Allocate xref stream ref last so `/Size == alloc.next_id()`.
        let xref_ref = alloc.alloc()?;

        // Begin serializing Revision 0.
        let mut patch_buf = Vec::new();
        patch_buf.extend_from_slice(self.version.header_bytes());
        let chunk_base = patch_buf.len() as u64;
        let mut writer = RevisionWriter::new(chunk_base);

        // Emit Catalog.
        let acroform = form_helv_font_ref
            .filter(|_| !all_acroform_fields.is_empty())
            .map(|font_ref| (all_acroform_fields.as_slice(), font_ref));
        writer.write_catalog(
            catalog_ref,
            page_tree.root_ref(),
            properties.catalog,
            acroform,
        );
        if let Some(helv_ref) = form_helv_font_ref {
            writer.write_helv_font(helv_ref);
        }
        for (id, object) in &properties.objects {
            writer.write_object(*id, object);
        }

        // Emit all fonts once.
        let pending_font_hashes: Vec<ContentHash> = font_registry
            .pending_fonts()
            .into_iter()
            .map(|e| e.content_hash)
            .collect();
        for hash in pending_font_hashes {
            if let Some(entry) = font_registry.get_by_hash(hash) {
                let raw = self.font_bytes.get(&hash).ok_or(PdfError::InvalidFont {
                    font_id: None,
                    reason: format!("missing font bytes for hash {hash}"),
                })?;
                writer.write_live_font(entry, raw);
            }
            font_registry.mark_emitted(hash)?;
        }

        // Emit all images once.
        let pending_image_hashes: Vec<ContentHash> = image_registry
            .pending_images()
            .into_iter()
            .map(|e| e.content_hash)
            .collect();
        for hash in pending_image_hashes {
            if let Some(entry) = image_registry.get_by_hash(hash) {
                let decoded = decoded_images.get(&hash).ok_or(PdfError::InvalidImage {
                    image_id: None,
                    reason: format!("missing decoded image for hash {hash}"),
                })?;
                let dependency_refs = alloc.alloc_n(decoded.dependency_count())?;
                writer.write_live_image(entry, decoded, &dependency_refs);
            }
            image_registry.mark_emitted(hash)?;
        }

        // Emit ExtGStates.
        for (&key, &gs_ref) in &new_ext_gstates {
            writer.write_ext_gstate(gs_ref, key);
        }

        // Emit page content streams, annotations, and track usage.
        let leaves: Vec<_> = page_tree
            .leaves()
            .into_iter()
            .map(|l| (l.obj_ref, l.content_ref, l.parent))
            .collect();
        for (idx, ((page_ref, content_ref, _parent), lowered)) in
            leaves.iter().zip(lowered_pages.iter()).enumerate()
        {
            writer.write_compressed_stream(*content_ref, &lowered.compressed_stream);
            let layer_refs = writer.write_layers(
                lowered,
                &mut alloc,
                &font_registry,
                &image_registry,
                &ext_gstates,
            )?;
            let annot_refs = &page_annot_refs[idx];
            for (&annot_ref, link) in annot_refs.iter().zip(lowered.links.iter()) {
                writer.write_link_annot(annot_ref, *page_ref, link, &page_tree, doc)?;
            }
            let wrefs = &page_widget_refs[idx];
            let mut widget_refs = Vec::with_capacity(wrefs.len());
            let mut widget_object_ids = Vec::new();
            if let Some(helv_ref) = form_helv_font_ref {
                for (wr, cf) in wrefs.iter().zip(collected_forms[idx].iter()) {
                    writer.write_widget_annot(wr, *page_ref, helv_ref, cf);
                    widget_refs.push(wr.annot_ref);
                    widget_object_ids.extend(wr.all_object_ids());
                }
            }
            font_registry.record_page_usage(*page_ref, &doc.pages[idx])?;
            image_registry.record_page_usage(*page_ref, &doc.pages[idx])?;
            page_meta.insert(
                *page_ref,
                PageEmitMeta {
                    media_box: doc.pages[idx].size,
                    images: all_images(lowered),
                    used: lowered.used.clone(),
                    annot_refs: annot_refs.clone(),
                    widget_refs,
                    widget_object_ids,
                    layer_refs,
                },
            );
        }

        // Emit all /Pages branches and /Page leaves.
        write_all_tree_nodes(
            &mut writer,
            page_tree.root(),
            &page_meta,
            &font_registry,
            &image_registry,
            &ext_gstates,
            true,
        )?;
        page_tree.clear_dirty();

        let (chunk_bytes, entries, obj_sizes) = writer.finish();
        patch_buf.extend_from_slice(&chunk_bytes);

        let xref_res = append_xref_stream_and_trailer(
            &mut patch_buf,
            XrefEmitParams {
                base_offset: 0,
                xref_ref,
                size: alloc.next_id(),
                catalog_ref,
                info_ref: properties.info,
                prev_xref_offset: None,
                doc_seed: self.doc_seed,
                revision: 0,
                entries: entries
                    .into_iter()
                    .map(|(id, offset)| {
                        (
                            id,
                            XrefEntry::InUse {
                                offset,
                                generation: 0,
                            },
                        )
                    })
                    .collect(),
            },
        )?;

        // Commit session state only after Revision 0 is completely serialized.
        self.buffer = patch_buf.clone();
        self.allocator = alloc;
        self.catalog_ref = Some(catalog_ref);
        self.page_tree = Some(page_tree);
        self.font_registry = font_registry;
        self.image_registry = image_registry;
        self.image_problems = image_problems;
        self.ext_gstates = ext_gstates;
        self.page_meta = page_meta;
        self.form_helv_font_ref = form_helv_font_ref;
        self.written_acroform_fields = all_acroform_fields;
        self.property_refs = property_refs;
        self.written_properties = WrittenProperties::of(&properties);
        self.prev_xref_offset = Some(xref_res.xref_abs_offset);
        self.prev_xref_obj_id = Some(xref_ref.get());
        self.revision_count = 0;
        self.live_obj_sizes = obj_sizes;
        self.live_obj_sizes
            .insert(xref_ref.get(), xref_res.xref_obj_bytes_len);
        self.dead_bytes = 0;
        self.initialized = true;

        let dirty_pages = (0..doc.pages.len() as u32).collect();
        Ok(RevisionPatch {
            revision: 0,
            base_byte_offset: 0,
            appended_bytes: patch_buf,
            dirty_pages,
        })
    }

    /// Applies an incremental [`DocumentDiff`] and appends only newly added or modified indirect
    /// objects plus a delta `/Type /XRef` stream chained via `/Prev`.
    ///
    /// The [`DocumentScene::properties`] of `doc` are compared with those in the file, because
    /// `diff` does not cover them. Only their objects that changed are written.
    ///
    /// Returns `Ok(None)` without growing the PDF buffer when nothing in the PDF changes.
    pub fn apply_diff(
        &mut self,
        diff: &DocumentDiff,
        doc: &DocumentScene,
        resources: &ResourceRegistry,
    ) -> Result<Option<RevisionPatch>, PdfError> {
        if !self.initialized {
            return Err(PdfError::SessionNotInitialized);
        }
        let (Some(current_tree), Some(catalog_ref)) = (&self.page_tree, self.catalog_ref) else {
            return Err(PdfError::SessionNotInitialized);
        };

        let old_page_count = current_tree.page_count();
        if diff.removed_pages.len() > old_page_count {
            return Err(PdfError::DiffMismatch {
                reason: format!(
                    "removed_pages count {} exceeds current page count {old_page_count}",
                    diff.removed_pages.len()
                ),
            });
        }
        let expected_new_count = old_page_count
            .checked_sub(diff.removed_pages.len())
            .and_then(|n| n.checked_add(diff.inserted_pages.len()))
            .ok_or(PdfError::PageCountOverflow)?;
        if expected_new_count != doc.pages.len() {
            return Err(PdfError::DiffMismatch {
                reason: format!(
                    "diff expects {expected_new_count} pages, but DocumentScene has {}",
                    doc.pages.len()
                ),
            });
        }
        if doc.pages.is_empty() {
            return Err(PdfError::EmptyDocument);
        }

        // Check if any PDF-affecting change exists before allocating or touching buffers.
        let mut pdf_modified_indices: BTreeSet<u32> = diff
            .modified_pages
            .iter()
            .filter(|m| m.pdf_changed)
            .map(|m| m.page_index)
            .collect();
        let inserted_indices: BTreeSet<u32> = diff.inserted_pages.iter().copied().collect();

        let has_new_unregistered_font = diff.new_fonts.iter().any(|&fid| {
            resources.font(fid).is_some_and(|res| {
                self.font_bytes.contains_key(&res.content_hash)
                    && (self.font_registry.get_by_hash(res.content_hash).is_none()
                        || self.font_registry.refs(fid).is_none())
            })
        });
        let has_new_unregistered_image = diff.new_images.iter().any(|&iid| {
            resources.image(iid).is_some_and(|res| {
                self.image_bytes.contains_key(&res.content_hash)
                    && (self.image_registry.get_by_hash(res.content_hash).is_none()
                        || self.image_registry.xobject_ref(iid).is_none())
            })
        });

        // Placeholders for missing images whose bytes have arrived since.
        let recovered: BTreeSet<ContentHash> = self
            .image_problems
            .iter()
            .filter(|&(hash, problem)| {
                *problem == ImageProblem::Missing && self.image_bytes.contains_key(hash)
            })
            .map(|(&hash, _)| hash)
            .collect();
        // Pages that show a recovered image refer to its new object. An image that no page shows
        // is no reason for a revision; its placeholder is replaced once a page needs it.
        if !recovered.is_empty() {
            for (idx, page) in (0u32..).zip(&doc.pages) {
                let (mut fonts, mut images) = (BTreeSet::new(), BTreeSet::new());
                collect_scene_resources(&page.items, &mut fonts, &mut images, 0)?;
                let shows_one = images.iter().any(|&id| {
                    resources
                        .image(id)
                        .is_some_and(|res| recovered.contains(&res.content_hash))
                });
                if shows_one && !inserted_indices.contains(&idx) {
                    pdf_modified_indices.insert(idx);
                }
            }
        }

        let has_changes = !diff.inserted_pages.is_empty()
            || !diff.removed_pages.is_empty()
            || !pdf_modified_indices.is_empty()
            || has_new_unregistered_font
            || has_new_unregistered_image;
        let info = InfoTexts::of_document(&doc.properties);
        if !has_changes
            && WrittenProperties::of(&PropertyObjects::build(
                doc,
                current_tree,
                &info,
                &mut self.property_refs.clone(),
                &mut self.allocator.clone(),
            )?) == self.written_properties
        {
            return Ok(None);
        }

        resources.validate()?;

        // Determine dirty pages to re-lower.
        let mut dirty_page_indices: BTreeSet<u32> = BTreeSet::new();
        dirty_page_indices.extend(inserted_indices.iter().copied());
        dirty_page_indices.extend(pdf_modified_indices.iter().copied());

        for &idx in &dirty_page_indices {
            let page = doc
                .pages
                .get(idx as usize)
                .ok_or(PdfError::PageIndexOutOfBounds {
                    page_index: idx as usize,
                    page_count: doc.pages.len(),
                })?;
            page.validate(resources)?;
        }

        // Collect all fonts and images needed by dirty pages + explicitly provided new resources.
        let mut required_fonts = BTreeSet::new();
        let mut required_images = BTreeSet::new();
        for &idx in &dirty_page_indices {
            let page = &doc.pages[idx as usize];
            collect_scene_resources(&page.items, &mut required_fonts, &mut required_images, 0)?;
        }

        let mut fonts_to_register = required_fonts.clone();
        for &font_id in &diff.new_fonts {
            if let Some(res) = resources.font(font_id)
                && self.font_bytes.contains_key(&res.content_hash)
            {
                fonts_to_register.insert(font_id);
            }
        }
        let mut images_to_register = required_images.clone();
        for &image_id in &diff.new_images {
            if let Some(res) = resources.image(image_id)
                && self.image_bytes.contains_key(&res.content_hash)
            {
                images_to_register.insert(image_id);
            }
        }

        // Validate/decode all newly needed font and image payloads before mutating session state.
        for &font_id in &fonts_to_register {
            let res = resources
                .font(font_id)
                .ok_or(PdfError::UnknownFont { font_id })?;
            let needs_hash = self.font_registry.get_by_hash(res.content_hash).is_none();
            if needs_hash && !self.font_bytes.contains_key(&res.content_hash) {
                return Err(PdfError::MissingFontData {
                    font_id,
                    content_hash: res.content_hash,
                });
            }
        }
        let mut decoded_new_images: BTreeMap<ContentHash, DecodedImage> = BTreeMap::new();
        let mut image_problems = self.image_problems.clone();
        for &image_id in &images_to_register {
            let res = resources
                .image(image_id)
                .ok_or(PdfError::UnknownImage { image_id })?;
            let needs_hash = self.image_registry.get_by_hash(res.content_hash).is_none()
                || recovered.contains(&res.content_hash);
            if needs_hash && !decoded_new_images.contains_key(&res.content_hash) {
                let decoded = decode_or_placeholder(res, &self.image_bytes, &mut image_problems);
                decoded_new_images.insert(res.content_hash, decoded);
            }
        }

        // Clone working copies for atomic commit on error.
        let mut alloc = self.allocator.clone();
        let mut tree = current_tree.clone();
        let mut font_registry = self.font_registry.clone();
        let mut image_registry = self.image_registry.clone();
        let mut ext_gstates = self.ext_gstates.clone();
        let mut page_meta = self.page_meta.clone();

        // Register any newly introduced fonts and images (reusing existing refs on hash match).
        for &font_id in &fonts_to_register {
            let res = resources
                .font(font_id)
                .ok_or(PdfError::UnknownFont { font_id })?;
            if font_registry.get_by_hash(res.content_hash).is_none() {
                let raw =
                    self.font_bytes
                        .get(&res.content_hash)
                        .ok_or(PdfError::MissingFontData {
                            font_id,
                            content_hash: res.content_hash,
                        })?;
                font_registry.register_font(res, raw, &mut alloc)?;
            } else if font_registry.refs(font_id).is_none() {
                // Bind new FontId alias to the already-registered ContentHash without allocating.
                font_registry.register_font(res, &[], &mut alloc)?;
            }
        }
        let replaced_images: Vec<Ref> = recovered
            .iter()
            .filter_map(|&hash| image_registry.forget(hash))
            .collect();
        // Recovered images that this revision does not need are decoded when a page shows them.
        image_problems
            .retain(|hash, problem| *problem != ImageProblem::Missing || !recovered.contains(hash));
        for &image_id in &images_to_register {
            let res = resources
                .image(image_id)
                .ok_or(PdfError::UnknownImage { image_id })?;
            if image_registry.get_by_hash(res.content_hash).is_none() {
                let has_smask = decoded_new_images
                    .get(&res.content_hash)
                    .is_some_and(DecodedImage::has_soft_mask);
                image_registry.register_image(res, has_smask, &mut alloc)?;
            } else if image_registry.xobject_ref(image_id).is_none() {
                image_registry.register_image(res, false, &mut alloc)?;
            }
        }

        for &idx in &dirty_page_indices {
            font_registry.record_shown_texts(&doc.pages[idx as usize])?;
        }

        // Lower all dirty pages first (before mutating tree structure).
        let mut lowered_by_idx: BTreeMap<u32, LoweredPageContent> = BTreeMap::new();
        let mut new_ext_gstates: BTreeMap<AlphaStateKey, Ref> = BTreeMap::new();
        for &idx in &dirty_page_indices {
            let lowered =
                lower_page_scene(&doc.pages[idx as usize], &font_registry, &image_registry)?;
            for key in all_ext_gstates(&lowered.used, &lowered.layers) {
                if let std::collections::btree_map::Entry::Vacant(e) = ext_gstates.entry(key) {
                    let gs_ref = alloc.alloc()?;
                    e.insert(gs_ref);
                    new_ext_gstates.insert(key, gs_ref);
                }
            }
            lowered_by_idx.insert(idx, lowered);
        }

        // Validate removal/insertion indices and update BalancedPageTree.
        let mut removed_sorted = diff.removed_pages.clone();
        removed_sorted.sort_unstable();
        removed_sorted.dedup();
        if removed_sorted.len() != diff.removed_pages.len() {
            return Err(PdfError::DiffMismatch {
                reason: "duplicate index in diff.removed_pages".to_string(),
            });
        }
        let mut inserted_sorted = diff.inserted_pages.clone();
        inserted_sorted.sort_unstable();
        inserted_sorted.dedup();
        if inserted_sorted.len() != diff.inserted_pages.len() {
            return Err(PdfError::DiffMismatch {
                reason: "duplicate index in diff.inserted_pages".to_string(),
            });
        }

        let mut superseded_objs: Vec<i32> = replaced_images.iter().map(|r| r.get()).collect();
        let mut newly_allocated_content_refs: BTreeMap<u32, Ref> = BTreeMap::new();

        // When all old pages are removed, temporarily insert the first new page so the tree never
        // drops to 0 pages (ISO 32000-2 §7.7.3).
        let mut insert_iter_start = 0usize;
        if removed_sorted.len() == old_page_count {
            let first_new_idx = inserted_sorted[0];
            let ins = tree.insert_page(old_page_count, &mut alloc)?;
            newly_allocated_content_refs.insert(first_new_idx, ins.leaf.content_ref);
            insert_iter_start = 1;
        }

        for &old_idx in removed_sorted.iter().rev() {
            let rem = tree.remove_page(old_idx as usize)?;
            let dead_leaf = rem.removed_leaf;
            superseded_objs.push(dead_leaf.obj_ref.get());
            superseded_objs.push(dead_leaf.content_ref.get());
            if let Some(meta) = page_meta.remove(&dead_leaf.obj_ref) {
                superseded_objs.extend(meta.extra_objects());
            }
            font_registry.remove_page_usage(dead_leaf.obj_ref);
            image_registry.remove_page_usage(dead_leaf.obj_ref);
        }

        for &new_idx in &inserted_sorted[insert_iter_start..] {
            let ins = tree.insert_page(new_idx as usize, &mut alloc)?;
            newly_allocated_content_refs.insert(new_idx, ins.leaf.content_ref);
        }

        for &mod_idx in &pdf_modified_indices {
            if let Some(old_leaf) = tree.page(mod_idx as usize) {
                superseded_objs.push(old_leaf.content_ref.get());
                if let Some(meta) = page_meta.get(&old_leaf.obj_ref) {
                    superseded_objs.extend(meta.extra_objects());
                }
            }
            let new_content_ref = alloc.alloc()?;
            tree.replace_page_content(mod_idx as usize, new_content_ref)?;
            newly_allocated_content_refs.insert(mod_idx, new_content_ref);
        }

        // Allocate link annotations for all dirty pages now that final target leaf Refs exist.
        let mut new_annot_refs_by_idx: BTreeMap<u32, Vec<Ref>> = BTreeMap::new();
        for (&idx, lowered) in &lowered_by_idx {
            let mut refs = Vec::with_capacity(lowered.links.len());
            for _ in &lowered.links {
                refs.push(alloc.alloc()?);
            }
            new_annot_refs_by_idx.insert(idx, refs);
        }

        // Collect AcroForm fields for dirty pages and allocate widget + appearance refs.
        let mut collected_forms_by_idx: BTreeMap<u32, Vec<CollectedFormField>> = BTreeMap::new();
        let mut has_new_forms = false;
        for &idx in &dirty_page_indices {
            let page = &doc.pages[idx as usize];
            let fields = collect_form_fields(&page.form_fields, page.size.height)?;
            if !fields.is_empty() {
                has_new_forms = true;
            }
            collected_forms_by_idx.insert(idx, fields);
        }
        let mut form_helv_font_ref = self.form_helv_font_ref;
        let mut emit_helv_font = false;
        if has_new_forms && form_helv_font_ref.is_none() {
            form_helv_font_ref = Some(alloc.alloc()?);
            emit_helv_font = true;
        }
        let mut new_widget_refs_by_idx: BTreeMap<u32, Vec<WidgetRefs>> = BTreeMap::new();
        for (&idx, fields) in &collected_forms_by_idx {
            let mut wrefs = Vec::with_capacity(fields.len());
            for cf in fields {
                wrefs.push(WidgetRefs::alloc_for(&cf.field, &mut alloc)?);
            }
            new_widget_refs_by_idx.insert(idx, wrefs);
        }

        // Compute the full ordered list of live AcroForm widget refs across all pages.
        let mut all_acroform_fields: Vec<Ref> = Vec::new();
        for leaf in tree.leaves() {
            if let Some(wrefs) = new_widget_refs_by_idx.get(&leaf.page_index) {
                for wr in wrefs {
                    all_acroform_fields.push(wr.annot_ref);
                }
            } else if let Some(meta) = page_meta.get(&leaf.obj_ref) {
                all_acroform_fields.extend(meta.widget_refs.iter().copied());
            }
        }

        // Page references are final, so bookmarks and destinations can be written.
        let mut property_refs = self.property_refs.clone();
        let properties = PropertyObjects::build(doc, &tree, &info, &mut property_refs, &mut alloc)?;
        let written_properties = WrittenProperties::of(&properties);
        let known_objects = &self.written_properties.objects;
        superseded_objs.extend(
            known_objects
                .keys()
                .filter(|id| !written_properties.objects.contains_key(id)),
        );

        // Allocate fresh xref stream object ID.
        let xref_ref = alloc.alloc()?;

        // Serialize incremental patch appended strictly after previous `%%EOF\n`.
        let base_byte_offset = self.buffer.len() as u64;
        let next_revision = self.revision_count + 1;
        let mut writer = RevisionWriter::new(base_byte_offset);

        // Rewrite /Catalog only if something that it refers to is new or gone.
        if tree.root_changed()
            || properties.catalog != self.written_properties.catalog
            || all_acroform_fields != self.written_acroform_fields
        {
            let acroform = form_helv_font_ref
                .filter(|_| !all_acroform_fields.is_empty())
                .map(|font_ref| (all_acroform_fields.as_slice(), font_ref));
            writer.write_catalog(catalog_ref, tree.root_ref(), properties.catalog, acroform);
        }
        if emit_helv_font && let Some(helv_ref) = form_helv_font_ref {
            writer.write_helv_font(helv_ref);
        }
        for (id, object) in &properties.objects {
            if known_objects.get(&id.get()) != written_properties.objects.get(&id.get()) {
                writer.write_object(*id, object);
            }
        }

        // Emit only newly registered fonts (never re-embed previously emitted fonts).
        let pending_font_hashes: Vec<ContentHash> = font_registry
            .pending_fonts()
            .into_iter()
            .map(|e| e.content_hash)
            .collect();
        for hash in pending_font_hashes {
            if let Some(entry) = font_registry.get_by_hash(hash) {
                let raw = self.font_bytes.get(&hash).ok_or(PdfError::InvalidFont {
                    font_id: None,
                    reason: format!("missing font bytes for hash {hash}"),
                })?;
                writer.write_live_font(entry, raw);
            }
            font_registry.mark_emitted(hash)?;
        }

        // Fonts stay in the file, so texts of glyphs that this revision shows first are added.
        let fonts_with_new_texts: Vec<ContentHash> = font_registry
            .fonts_with_new_texts()
            .into_iter()
            .map(|entry| entry.content_hash)
            .collect();
        for hash in fonts_with_new_texts {
            if let Some(entry) = font_registry.get_by_hash(hash) {
                writer.write_tounicode(entry);
            }
            font_registry.mark_emitted(hash)?;
        }

        // Emit only newly registered images.
        let pending_image_hashes: Vec<ContentHash> = image_registry
            .pending_images()
            .into_iter()
            .map(|e| e.content_hash)
            .collect();
        for hash in pending_image_hashes {
            if let Some(entry) = image_registry.get_by_hash(hash) {
                let decoded = decoded_new_images
                    .get(&hash)
                    .ok_or(PdfError::InvalidImage {
                        image_id: None,
                        reason: format!("missing decoded image for hash {hash}"),
                    })?;
                let dependency_refs = alloc.alloc_n(decoded.dependency_count())?;
                writer.write_live_image(entry, decoded, &dependency_refs);
            }
            image_registry.mark_emitted(hash)?;
        }

        // Emit only newly introduced ExtGStates.
        for (&key, &gs_ref) in &new_ext_gstates {
            writer.write_ext_gstate(gs_ref, key);
        }

        // Emit new content streams, new link annotations, and update cached page metadata.
        for (&idx, lowered) in &lowered_by_idx {
            let leaf = tree
                .page(idx as usize)
                .ok_or(PdfError::PageIndexOutOfBounds {
                    page_index: idx as usize,
                    page_count: tree.page_count(),
                })?;
            let page_ref = leaf.obj_ref;
            let content_ref = newly_allocated_content_refs
                .get(&idx)
                .copied()
                .unwrap_or(leaf.content_ref);
            writer.write_compressed_stream(content_ref, &lowered.compressed_stream);
            let layer_refs = writer.write_layers(
                lowered,
                &mut alloc,
                &font_registry,
                &image_registry,
                &ext_gstates,
            )?;

            let annot_refs = new_annot_refs_by_idx
                .get(&idx)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            for (&annot_ref, link) in annot_refs.iter().zip(lowered.links.iter()) {
                writer.write_link_annot(annot_ref, page_ref, link, &tree, doc)?;
            }

            let mut widget_refs = Vec::new();
            let mut widget_object_ids = Vec::new();
            if let (Some(helv_ref), Some(wrefs), Some(fields)) = (
                form_helv_font_ref,
                new_widget_refs_by_idx.get(&idx),
                collected_forms_by_idx.get(&idx),
            ) {
                for (wr, cf) in wrefs.iter().zip(fields.iter()) {
                    writer.write_widget_annot(wr, page_ref, helv_ref, cf);
                    widget_refs.push(wr.annot_ref);
                    widget_object_ids.extend(wr.all_object_ids());
                }
            }

            font_registry.record_page_usage(page_ref, &doc.pages[idx as usize])?;
            image_registry.record_page_usage(page_ref, &doc.pages[idx as usize])?;
            page_meta.insert(
                page_ref,
                PageEmitMeta {
                    media_box: doc.pages[idx as usize].size,
                    images: all_images(lowered),
                    used: lowered.used.clone(),
                    annot_refs: annot_refs.to_vec(),
                    widget_refs,
                    widget_object_ids,
                    layer_refs,
                },
            );
        }

        // Emit ONLY dirty /Pages branches and dirty /Page leaves.
        write_all_tree_nodes(
            &mut writer,
            tree.root(),
            &page_meta,
            &font_registry,
            &image_registry,
            &ext_gstates,
            false,
        )?;
        tree.clear_dirty();

        let (mut patch_buf, entries, obj_sizes) = writer.finish();

        let xref_res = append_xref_stream_and_trailer(
            &mut patch_buf,
            XrefEmitParams {
                base_offset: base_byte_offset,
                xref_ref,
                size: alloc.next_id(),
                catalog_ref,
                info_ref: properties.info,
                prev_xref_offset: self.prev_xref_offset,
                doc_seed: self.doc_seed,
                revision: next_revision,
                entries: entries
                    .into_iter()
                    .map(|(id, offset)| {
                        (
                            id,
                            XrefEntry::InUse {
                                offset,
                                generation: 0,
                            },
                        )
                    })
                    .collect(),
            },
        )?;

        // Update dead-byte estimate: superseded objects, overwritten objects, and prior xref stream.
        for dead_id in superseded_objs {
            if let Some(old_size) = self.live_obj_sizes.remove(&dead_id) {
                self.dead_bytes = self.dead_bytes.saturating_add(old_size);
            }
        }
        if let Some(prev_xref_id) = self.prev_xref_obj_id
            && let Some(old_xref_size) = self.live_obj_sizes.remove(&prev_xref_id)
        {
            self.dead_bytes = self.dead_bytes.saturating_add(old_xref_size);
        }
        for (obj_id, new_size) in obj_sizes {
            if let Some(old_size) = self.live_obj_sizes.insert(obj_id, new_size) {
                self.dead_bytes = self.dead_bytes.saturating_add(old_size);
            }
        }
        self.live_obj_sizes
            .insert(xref_ref.get(), xref_res.xref_obj_bytes_len);

        // Commit updated session state and append bytes strictly after previous %%EOF.
        self.buffer.extend_from_slice(&patch_buf);
        self.allocator = alloc;
        self.page_tree = Some(tree);
        self.font_registry = font_registry;
        self.image_registry = image_registry;
        self.image_problems = image_problems;
        self.ext_gstates = ext_gstates;
        self.page_meta = page_meta;
        self.form_helv_font_ref = form_helv_font_ref;
        self.written_acroform_fields = all_acroform_fields;
        self.property_refs = property_refs;
        self.written_properties = written_properties;
        self.prev_xref_offset = Some(xref_res.xref_abs_offset);
        self.prev_xref_obj_id = Some(xref_ref.get());
        self.revision_count = next_revision;

        Ok(Some(RevisionPatch {
            revision: next_revision,
            base_byte_offset,
            appended_bytes: patch_buf,
            dirty_pages: dirty_page_indices.into_iter().collect(),
        }))
    }

    /// Rewrites `doc` into a clean, single-xref (exactly 1 `%%EOF`), garbage-collected,
    /// font-subsetted PDF 2.0 conforming to `config.profile` without mutating this live session.
    pub fn compact_export(
        &self,
        doc: &DocumentScene,
        resources: &ResourceRegistry,
        config: &ExportConfig,
    ) -> Result<Vec<u8>, PdfError> {
        crate::compactor::compact_export(
            doc,
            resources,
            &self.font_bytes,
            &self.image_bytes,
            config,
        )
    }

    /// Replaces the accumulated multi-revision live buffer with a fresh single-revision live PDF
    /// (keeping live-mode fonts ready for subsequent instant incremental updates) and resets
    /// `revision_count = 0` and `dead_byte_estimate = 0`.
    ///
    /// On error, `self` is left completely untouched.
    pub fn compact_in_place(
        &mut self,
        doc: &DocumentScene,
        resources: &ResourceRegistry,
    ) -> Result<Vec<u8>, PdfError> {
        if !self.initialized {
            return Err(PdfError::SessionNotInitialized);
        }
        let mut fresh = Self::new(self.version, self.doc_seed);
        fresh.font_bytes = self.font_bytes.clone();
        fresh.image_bytes = self.image_bytes.clone();
        fresh.image_problems = self.image_problems.clone();
        fresh.initialize(doc, resources)?;
        let bytes = fresh.buffer.clone();
        *self = fresh;
        Ok(bytes)
    }

    /// Returns the complete current valid PDF bytes (Revision 0 + all appended revisions).
    #[must_use]
    pub fn full_bytes(&self) -> &[u8] {
        &self.buffer
    }

    /// Returns the number of incremental revisions applied after Revision 0.
    ///
    /// The number of `%%EOF` markers in [`Self::full_bytes`] equals `1 + revision_count()` once
    /// initialized.
    #[must_use]
    pub const fn revision_count(&self) -> u64 {
        self.revision_count
    }

    /// Returns an estimate of dead (superseded/removed) object bytes eligible for compaction.
    #[must_use]
    pub const fn dead_byte_estimate(&self) -> usize {
        self.dead_bytes
    }

    /// Returns the configured [`PdfVersion`].
    #[must_use]
    pub const fn version(&self) -> PdfVersion {
        self.version
    }

    /// Returns the deterministic 16-byte document creation seed used in `/ID`.
    #[must_use]
    pub const fn doc_seed(&self) -> [u8; 16] {
        self.doc_seed
    }

    /// Returns `true` after [`Self::initialize`] has succeeded.
    #[must_use]
    pub const fn is_initialized(&self) -> bool {
        self.initialized
    }

    /// Returns the current page count in the session's balanced page tree (`0` before init).
    #[must_use]
    pub fn page_count(&self) -> usize {
        self.page_tree
            .as_ref()
            .map_or(0, BalancedPageTree::page_count)
    }

    /// Returns the stable document Catalog [`Ref`], once initialized.
    #[must_use]
    pub const fn catalog_ref(&self) -> Option<Ref> {
        self.catalog_ref
    }

    /// Returns a read-only view of the session's [`BalancedPageTree`].
    #[must_use]
    pub const fn page_tree(&self) -> Option<&BalancedPageTree> {
        self.page_tree.as_ref()
    }

    /// Returns a read-only view of the session's [`LiveFontRegistry`].
    #[must_use]
    pub const fn font_registry(&self) -> &LiveFontRegistry {
        &self.font_registry
    }

    /// Returns a read-only view of the session's [`LiveImageRegistry`].
    #[must_use]
    pub const fn image_registry(&self) -> &LiveImageRegistry {
        &self.image_registry
    }

    /// Returns a read-only view of the session's [`ObjIdAllocator`].
    #[must_use]
    pub const fn allocator(&self) -> &ObjIdAllocator {
        &self.allocator
    }
}

/// Decodes the image of `resource`, or returns a placeholder and records why in `problems`.
fn decode_or_placeholder(
    resource: &ImageResource,
    image_bytes: &BTreeMap<ContentHash, Vec<u8>>,
    problems: &mut BTreeMap<ContentHash, ImageProblem>,
) -> DecodedImage {
    let hash = resource.content_hash;
    let Some(bytes) = image_bytes.get(&hash) else {
        problems.insert(hash, ImageProblem::Missing);
        return DecodedImage::placeholder();
    };
    if matches!(problems.get(&hash), Some(ImageProblem::Unreadable(_))) {
        return DecodedImage::placeholder();
    }
    match decode_image_for_pdf(resource, bytes) {
        Ok(decoded) => {
            problems.remove(&hash);
            decoded
        }
        Err(err) => {
            problems.insert(hash, ImageProblem::Unreadable(image_error_reason(err)));
            DecodedImage::placeholder()
        }
    }
}

/// Thin wrapper around `pdf_writer::Chunk` that records exact absolute byte offsets from byte `0`
/// of the full PDF as well as serialized byte lengths for dead-byte accounting.
struct RevisionWriter {
    chunk: Chunk,
    chunk_base_offset: u64,
    recorded: Vec<(i32, usize)>,
}

impl RevisionWriter {
    fn new(chunk_base_offset: u64) -> Self {
        Self {
            chunk: Chunk::with_settings(Settings { pretty: false }),
            chunk_base_offset,
            recorded: Vec::new(),
        }
    }

    fn mark(&mut self, obj_ref: Ref) {
        self.recorded.push((obj_ref.get(), self.chunk.len()));
    }

    fn write_object(&mut self, id: Ref, object: &Chunk) {
        self.mark(id);
        self.chunk.extend(object);
    }

    fn write_catalog(
        &mut self,
        catalog_ref: Ref,
        pages_root_ref: Ref,
        links: CatalogLinks,
        acroform: Option<(&[Ref], Ref)>,
    ) {
        self.mark(catalog_ref);
        let mut catalog = self.chunk.indirect(catalog_ref).dict();
        catalog.pair(Name(b"Type"), Name(b"Catalog"));
        catalog.pair(Name(b"Pages"), pages_root_ref);
        links.write_into(&mut catalog);
        if let Some((field_refs, helv_ref)) = acroform {
            write_catalog_acroform(&mut catalog, field_refs, helv_ref);
        }
        catalog.finish();
    }

    fn write_helv_font(&mut self, font_ref: Ref) {
        self.mark(font_ref);
        write_helv_font(&mut self.chunk, font_ref);
    }

    fn write_ext_gstate(&mut self, gs_ref: Ref, key: AlphaStateKey) {
        self.mark(gs_ref);
        let mut gs = self.chunk.ext_graphics(gs_ref);
        key.write_into(&mut gs);
        gs.finish();
    }

    /// Writes the layers of a page as new objects.
    fn write_layers(
        &mut self,
        lowered: &LoweredPageContent,
        alloc: &mut ObjIdAllocator,
        font_registry: &LiveFontRegistry,
        image_registry: &LiveImageRegistry,
        ext_gstates: &BTreeMap<AlphaStateKey, Ref>,
    ) -> Result<Vec<Ref>, PdfError> {
        let layer_refs = alloc.alloc_n(lowered.layers.len())?;
        for (layer, &id) in lowered.layers.iter().zip(&layer_refs) {
            let resources = resource_refs(
                &layer.used,
                font_registry,
                image_registry,
                ext_gstates,
                &layer_refs,
            )?;
            self.mark(id);
            layer.write(&mut self.chunk, id, &resources);
        }
        Ok(layer_refs)
    }

    fn write_compressed_stream(&mut self, stream_ref: Ref, compressed: &[u8]) {
        self.mark(stream_ref);
        let mut stream = self.chunk.stream(stream_ref, compressed);
        stream.filter(Filter::FlateDecode);
        stream.finish();
    }

    fn write_live_font(&mut self, entry: &LiveFontEntry, raw_font_bytes: &[u8]) {
        let m = &entry.metrics;
        let refs = entry.refs;
        let ps_name = Name(m.postscript_name.as_bytes());

        // 1. Type 0 composite font dictionary (/Encoding /Identity-H).
        self.mark(refs.font_ref);
        let mut type0 = self.chunk.type0_font(refs.font_ref);
        type0.base_font(ps_name);
        type0.encoding_predefined(Name(b"Identity-H"));
        type0.descendant_font(refs.cid_font_ref);
        type0.to_unicode(refs.tounicode_ref);
        type0.finish();

        // 2. Descendant CIDFont dictionary.
        self.mark(refs.cid_font_ref);
        let mut cid = self.chunk.cid_font(refs.cid_font_ref);
        match m.format {
            FontProgramFormat::TrueType => {
                cid.subtype(CidFontType::Type2);
            }
            FontProgramFormat::OpenTypeCff => {
                cid.subtype(CidFontType::Type0);
            }
        }
        cid.base_font(ps_name);
        cid.system_info(SystemInfo {
            registry: Str(b"Adobe"),
            ordering: Str(b"Identity"),
            supplement: 0,
        });
        cid.font_descriptor(refs.descriptor_ref);
        cid.default_width(f32::from(m.default_width));
        let w_entries = m.compact_w_array();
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
        if m.format == FontProgramFormat::TrueType {
            cid.cid_to_gid_map_predefined(Name(b"Identity"));
        }
        cid.finish();

        // 3. /FontDescriptor dictionary.
        self.mark(refs.descriptor_ref);
        let mut desc = self.chunk.font_descriptor(refs.descriptor_ref);
        desc.name(ps_name);
        desc.flags(FontFlags::from_bits_truncate(m.flags));
        desc.bbox(PdfRect::new(
            m.font_bbox[0] as f32,
            m.font_bbox[1] as f32,
            m.font_bbox[2] as f32,
            m.font_bbox[3] as f32,
        ));
        desc.italic_angle(m.italic_angle);
        desc.ascent(m.ascent as f32);
        desc.descent(m.descent as f32);
        desc.cap_height(m.cap_height as f32);
        desc.stem_v(m.stem_v as f32);
        match m.format {
            FontProgramFormat::TrueType => {
                desc.font_file2(refs.font_file_ref);
            }
            FontProgramFormat::OpenTypeCff => {
                desc.font_file3(refs.font_file_ref);
            }
        }
        desc.finish();

        // 4. Embedded full Flate-compressed font program stream.
        let compressed_font = compress_to_vec_zlib(raw_font_bytes, ZLIB_LEVEL);
        self.mark(refs.font_file_ref);
        let mut ff = self.chunk.stream(refs.font_file_ref, &compressed_font);
        ff.filter(Filter::FlateDecode);
        match m.format {
            FontProgramFormat::TrueType => {
                ff.pair(Name(b"Length1"), raw_font_bytes.len() as i32);
            }
            FontProgramFormat::OpenTypeCff => {
                ff.pair(Name(b"Subtype"), Name(b"OpenType"));
            }
        }
        ff.finish();

        // 5. Full Unicode /ToUnicode CMap stream.
        self.write_tounicode(entry);
    }

    fn write_tounicode(&mut self, entry: &LiveFontEntry) {
        let refs = entry.refs;
        let cmap_str = entry.build_tounicode_cmap();
        let compressed_cmap = compress_to_vec_zlib(cmap_str.as_bytes(), ZLIB_LEVEL);
        self.mark(refs.tounicode_ref);
        let mut cmap = self.chunk.cmap(refs.tounicode_ref, &compressed_cmap);
        cmap.filter(Filter::FlateDecode);
        cmap.finish();
    }

    fn write_live_image(
        &mut self,
        entry: &LiveImageEntry,
        decoded: &DecodedImage,
        dependency_refs: &[Ref],
    ) {
        match decoded {
            DecodedImage::Jpeg {
                width,
                height,
                bits_per_component,
                color_space,
                raw_bytes,
            } => {
                self.mark(entry.xobject_ref);
                let mut img = self.chunk.image_xobject(entry.xobject_ref, raw_bytes);
                img.width(*width as i32);
                img.height(*height as i32);
                img.color_space_name(color_space_name(*color_space));
                img.bits_per_component(i32::from(*bits_per_component));
                img.filter(Filter::DctDecode);
                img.finish();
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
                    self.mark(smask_ref);
                    let mut smask = self.chunk.image_xobject(smask_ref, smask_data);
                    smask.width(*width as i32);
                    smask.height(*height as i32);
                    smask.color_space_name(Name(b"DeviceGray"));
                    smask.bits_per_component(i32::from(*bits_per_component));
                    smask.filter(Filter::FlateDecode);
                    smask.finish();
                }

                self.mark(entry.xobject_ref);
                let mut img = self
                    .chunk
                    .image_xobject(entry.xobject_ref, compressed_samples);
                img.width(*width as i32);
                img.height(*height as i32);
                img.color_space_name(color_space_name(*color_space));
                img.bits_per_component(i32::from(*bits_per_component));
                img.filter(Filter::FlateDecode);
                if let Some(smask_ref) = entry.smask_ref {
                    img.s_mask(smask_ref);
                }
                img.finish();
            }
            DecodedImage::FormXObject {
                width,
                height,
                compressed_content,
            } => {
                self.mark(entry.xobject_ref);
                let mut form = self
                    .chunk
                    .form_xobject(entry.xobject_ref, compressed_content);
                form.bbox(PdfRect::new(0.0, 0.0, *width, *height));
                // `Do` paints images on the unit square, so scale the form to match.
                form.matrix([1.0 / *width, 0.0, 0.0, 1.0 / *height, 0.0, 0.0]);
                form.filter(Filter::FlateDecode);
                form.finish();
            }
            DecodedImage::ImportedPdf(form) => {
                for (obj_ref, chunk) in form.renumbered(entry.xobject_ref, dependency_refs) {
                    self.mark(obj_ref);
                    self.chunk.extend(&chunk);
                }
            }
        }
    }

    fn write_link_annot(
        &mut self,
        annot_ref: Ref,
        page_ref: Ref,
        link: &CollectedLink,
        tree: &BalancedPageTree,
        doc: &DocumentScene,
    ) -> Result<(), PdfError> {
        self.mark(annot_ref);
        let mut annot = self.chunk.annotation(annot_ref);
        annot.subtype(AnnotationType::Link);
        annot.rect(PdfRect::new(
            link.pdf_bbox[0],
            link.pdf_bbox[1],
            link.pdf_bbox[2],
            link.pdf_bbox[3],
        ));
        write_link_border(&mut annot, link.border.as_ref());
        annot.page(page_ref);

        match &link.target {
            LinkTarget::InternalPage { page, y_pt } => {
                let target_idx = *page as usize;
                let target_ref =
                    tree.page_ref(target_idx)
                        .ok_or(PdfError::PageIndexOutOfBounds {
                            page_index: target_idx,
                            page_count: tree.page_count(),
                        })?;
                let top_pdf = doc
                    .pages
                    .get(target_idx)
                    .map_or(0.0f32, |p| canon_f32((p.size.height - *y_pt).max(0.0)));
                let mut dest = annot.insert(Name(b"Dest")).array();
                dest.item(target_ref);
                dest.item(Name(b"XYZ"));
                dest.item(Null);
                dest.item(top_pdf);
                dest.item(Null);
            }
            LinkTarget::NamedDest(name) => {
                annot.pair(Name(b"Dest"), Str(name.as_bytes()));
            }
            LinkTarget::ExternalUri(uri) => {
                let mut action = annot.action();
                action.action_type(pdf_writer::types::ActionType::Uri);
                action.uri(Str(uri.as_bytes()));
            }
        }

        annot.finish();
        Ok(())
    }

    fn write_widget_annot(
        &mut self,
        refs: &WidgetRefs,
        page_ref: Ref,
        helv_font_ref: Ref,
        collected: &CollectedFormField,
    ) {
        let recorded = &mut self.recorded;
        write_widget_and_appearances(
            &mut self.chunk,
            refs,
            page_ref,
            helv_font_ref,
            collected,
            |obj_ref, offset| recorded.push((obj_ref.get(), offset)),
        );
    }

    fn write_pages_branch(&mut self, branch: &PagesBranch) {
        self.mark(branch.obj_ref);
        let mut pages = self.chunk.pages(branch.obj_ref);
        if let Some(parent_ref) = branch.parent {
            pages.parent(parent_ref);
        }
        pages.kids(branch.child_refs());
        pages.count(branch.total_page_count as i32);
        pages.finish();
    }

    fn write_page_leaf(
        &mut self,
        leaf: &PageLeaf,
        meta: &PageEmitMeta,
        font_registry: &LiveFontRegistry,
        image_registry: &LiveImageRegistry,
        ext_gstates: &BTreeMap<AlphaStateKey, Ref>,
    ) -> Result<(), PdfError> {
        self.mark(leaf.obj_ref);
        let mut page = self.chunk.page(leaf.obj_ref);
        page.parent(leaf.parent);
        // Always emit /MediaBox and /Resources directly on leaf /Page dicts per §7.7.3 invariants.
        page.media_box(PdfRect::new(
            0.0,
            0.0,
            canon_f32(meta.media_box.width),
            canon_f32(meta.media_box.height),
        ));
        page.contents(leaf.content_ref);

        let refs = resource_refs(
            &meta.used,
            font_registry,
            image_registry,
            ext_gstates,
            &meta.layer_refs,
        )?;
        let mut resources = page.resources();
        refs.write_into(&mut resources);
        resources.finish();

        if !meta.annot_refs.is_empty() || !meta.widget_refs.is_empty() {
            page.annotations(meta.annot_refs.iter().chain(&meta.widget_refs).copied());
        }
        page.finish();
        Ok(())
    }

    fn finish(self) -> (Vec<u8>, BTreeMap<i32, u64>, BTreeMap<i32, usize>) {
        let total_len = self.chunk.len();
        let mut entries = BTreeMap::new();
        let mut sizes = BTreeMap::new();
        for i in 0..self.recorded.len() {
            let (id, start) = self.recorded[i];
            let end = self
                .recorded
                .get(i + 1)
                .map_or(total_len, |&(_, next_start)| next_start);
            entries.insert(id, self.chunk_base_offset + start as u64);
            sizes.insert(id, end.saturating_sub(start));
        }
        (self.chunk.as_bytes().to_vec(), entries, sizes)
    }
}

fn write_all_tree_nodes(
    writer: &mut RevisionWriter,
    branch: &PagesBranch,
    page_meta: &BTreeMap<Ref, PageEmitMeta>,
    font_registry: &LiveFontRegistry,
    image_registry: &LiveImageRegistry,
    ext_gstates: &BTreeMap<AlphaStateKey, Ref>,
    force_all: bool,
) -> Result<(), PdfError> {
    if force_all || branch.dirty {
        writer.write_pages_branch(branch);
    }
    for child in &branch.children {
        match child {
            PageTreeNode::Branch(sub) => {
                write_all_tree_nodes(
                    writer,
                    sub,
                    page_meta,
                    font_registry,
                    image_registry,
                    ext_gstates,
                    force_all,
                )?;
            }
            PageTreeNode::Leaf(leaf) => {
                if force_all || leaf.dirty {
                    let meta = page_meta.get(&leaf.obj_ref).ok_or_else(|| {
                        PdfError::TreeInvariantViolation {
                            reason: format!(
                                "missing cached emit metadata for leaf page ref {}",
                                leaf.obj_ref.get()
                            ),
                        }
                    })?;
                    writer.write_page_leaf(
                        leaf,
                        meta,
                        font_registry,
                        image_registry,
                        ext_gstates,
                    )?;
                }
            }
        }
    }
    Ok(())
}

fn collect_scene_resources(
    items: &[SceneItem],
    fonts: &mut BTreeSet<FontId>,
    images: &mut BTreeSet<ImageId>,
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
                    fonts.insert(run.font);
                }
            }
            SceneKind::Image(image) => {
                images.insert(image.image_id);
            }
            SceneKind::Group(group) => {
                collect_scene_resources(&group.children, fonts, images, depth + 1)?;
            }
            SceneKind::Path(_) | SceneKind::LinkAnnotation(_) => {}
        }
    }
    Ok(())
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
