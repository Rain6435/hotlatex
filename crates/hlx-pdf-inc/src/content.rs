use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU16;

use hlx_scene::{
    BlendMode, Color, FillRule, FontId, GlyphRun, GroupItem, ImageId, ImageItem, LineCap, LineJoin,
    LinkAnnotation, LinkBorder, LinkTarget, MAX_GROUP_DEPTH, PageScene, PathCmd, PathItem, Point,
    PositionedGlyph, SceneItem, SceneKind, StrokeStyle, StructTag, Transform2D,
};
use miniz_oxide::deflate::compress_to_vec_zlib;
use pdf_writer::types::{BorderType, LineCapStyle, LineJoinStyle, StructRole2};
use pdf_writer::writers::{Annotation, ExtGraphicsState, Resources};
use pdf_writer::{
    Chunk, Content, Filter, Finish, Name, Rect as PdfRect, Ref, Settings, Str, TextStr,
};
use subsetter::GlyphRemapper;

use crate::error::PdfError;
use crate::font_registry::{LiveFontRegistry, ParsedFontMetrics};
use crate::image_registry::LiveImageRegistry;

/// Default zlib compression level for PDF content streams.
const ZLIB_LEVEL: u8 = 6;

/// Threshold (in thousandths of an em) below which glyph positioning adjustments are omitted.
const KERNING_EPSILON: f32 = 0.01;

/// Space around the items of a layer, as glyphs may reach beyond their boxes.
const LAYER_MARGIN: f64 = 36.0;

/// Deduplicated graphics state key with a blend mode, and opacities quantized in thousandths (`0..=1000`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct AlphaStateKey {
    /// Non-stroking alpha (`/ca`) in `0..=1000`.
    pub(crate) fill_milli: u16,
    /// Stroking alpha (`/CA`) in `0..=1000`.
    pub(crate) stroke_milli: u16,
    pub(crate) blend_mode: BlendMode,
}

impl AlphaStateKey {
    /// State in which a layer is put onto the page, where `/ca == /CA`.
    pub(crate) fn uniform(opacity: f32, blend_mode: BlendMode) -> Self {
        let milli = alpha_f32_to_milli(opacity);
        Self {
            fill_milli: milli,
            stroke_milli: milli,
            blend_mode,
        }
    }

    /// Deterministic PDF `/Resources /ExtGState` resource name (e.g., `GS500` or `GS500_800`).
    pub(crate) fn pdf_resource_name(self) -> String {
        let mut name = format!("GS{}", self.fill_milli);
        if self.fill_milli != self.stroke_milli {
            name.push_str(&format!("_{}", self.stroke_milli));
        }
        if self.blend_mode != BlendMode::Normal {
            name.push_str(self.blend_mode.pdf_name());
        }
        name
    }

    /// Writes the entries of the `/ExtGState` dictionary.
    pub(crate) fn write_into(self, gs: &mut ExtGraphicsState<'_>) {
        gs.non_stroking_alpha(self.fill_alpha());
        gs.stroking_alpha(self.stroke_alpha());
        if self.blend_mode != BlendMode::Normal {
            gs.pair(Name(b"BM"), Name(self.blend_mode.pdf_name().as_bytes()));
        }
    }

    /// Non-stroking opacity `/ca` as an `f32` in `[0.0, 1.0]`.
    fn fill_alpha(self) -> f32 {
        f32::from(self.fill_milli) / 1000.0
    }

    /// Stroking opacity `/CA` as an `f32` in `[0.0, 1.0]`.
    fn stroke_alpha(self) -> f32 {
        f32::from(self.stroke_milli) / 1000.0
    }
}

/// Interactive link annotation collected while lowering a [`PageScene`].
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct CollectedLink {
    /// PDF user-space bounding box `[llx, lly, urx, ury]` (bottom-left Y-up).
    pub(crate) pdf_bbox: [f32; 4],
    /// Link destination target.
    pub(crate) target: LinkTarget,
    /// Frame drawn around the link on screen.
    pub(crate) border: Option<LinkBorder>,
}

/// Writes `/Border`, `/C` and `/BS` of a link annotation.
pub(crate) fn write_link_border(annot: &mut Annotation<'_>, border: Option<&LinkBorder>) {
    let Some(border) = border else {
        annot.border(0.0, 0.0, 0.0, None);
        return;
    };
    let width = canon_f32(f64::from(border.width_pt));
    let dash = (!border.dash.is_empty()).then_some(border.dash.as_slice());
    annot.border(0.0, 0.0, width, dash);
    match border.color {
        Color::Gray(level) => annot.color_gray(level),
        Color::Cmyk { c, m, y, k } => annot.color_cmyk(c, m, y, k),
        Color::Rgba8 { r, g, b, .. } => {
            let [r, g, b] = [r, g, b].map(|v| f32::from(v) / 255.0);
            annot.color_rgb(r, g, b)
        }
    };
    if border.underline {
        annot
            .border_style()
            .width(width)
            .style(BorderType::Underline);
    }
}

/// Resources that a content stream names, in deterministic order.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct UsedResources {
    pub(crate) fonts: BTreeSet<FontId>,
    pub(crate) images: BTreeSet<ImageId>,
    pub(crate) font_names: BTreeSet<String>,
    pub(crate) image_names: BTreeSet<String>,
    /// Extended graphics states (opacity and blend mode).
    pub(crate) ext_gstates: BTreeSet<AlphaStateKey>,
    /// Indices of [`LoweredLayer`]s of the same page.
    pub(crate) layers: BTreeSet<usize>,
}

/// Layer of a page that has to be a form XObject with a transparency group.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct LoweredLayer {
    compressed_stream: Vec<u8>,
    /// PDF user-space box `[llx, lly, urx, ury]`.
    bbox: [f32; 4],
    isolated: bool,
    knockout: bool,
    pub(crate) used: UsedResources,
}

impl LoweredLayer {
    /// Resource name of the layer at `index`.
    pub(crate) fn pdf_resource_name(index: usize) -> String {
        format!("Gr{index}")
    }

    /// Writes the layer as the object `id`.
    pub(crate) fn write(&self, chunk: &mut Chunk, id: Ref, resources: &ResourceRefs) {
        let mut form = chunk.form_xobject(id, &self.compressed_stream);
        form.filter(Filter::FlateDecode);
        let [x1, y1, x2, y2] = self.bbox;
        form.bbox(PdfRect::new(x1, y1, x2, y2));
        let mut group = form.group();
        let transparency = group.transparency();
        transparency.isolated(self.isolated);
        transparency.knockout(self.knockout);
        transparency.finish();
        group.finish();
        resources.write_into(&mut form.resources());
        form.finish();
    }
}

/// All graphics states on a page, also those in its layers.
pub(crate) fn all_ext_gstates<'a>(
    used: &'a UsedResources,
    layers: &'a [LoweredLayer],
) -> impl Iterator<Item = AlphaStateKey> + 'a {
    let inner = layers.iter().flat_map(|layer| &layer.used.ext_gstates);
    used.ext_gstates.iter().chain(inner).copied()
}

/// Names and objects for the `/Resources` of a page or layer.
#[derive(Debug, Default)]
pub(crate) struct ResourceRefs {
    pub(crate) fonts: Vec<(String, Ref)>,
    pub(crate) x_objects: Vec<(String, Ref)>,
    pub(crate) ext_gstates: Vec<(String, Ref)>,
}

impl ResourceRefs {
    /// Adds the graphics states and layers of `used`. `layer_refs` are those of all layers of the
    /// page.
    pub(crate) fn add_common(
        &mut self,
        used: &UsedResources,
        ext_gstates: &BTreeMap<AlphaStateKey, Ref>,
        layer_refs: &[Ref],
    ) {
        for key in &used.ext_gstates {
            if let Some(&id) = ext_gstates.get(key) {
                self.ext_gstates.push((key.pdf_resource_name(), id));
            }
        }
        for &index in &used.layers {
            if let Some(&id) = layer_refs.get(index) {
                let name = LoweredLayer::pdf_resource_name(index);
                self.x_objects.push((name, id));
            }
        }
    }

    pub(crate) fn write_into(&self, resources: &mut Resources<'_>) {
        for (key, entries) in [
            (&b"Font"[..], &self.fonts),
            (b"XObject", &self.x_objects),
            (b"ExtGState", &self.ext_gstates),
        ] {
            if !entries.is_empty() {
                let mut table = resources.insert(Name(key)).dict();
                for (name, id) in entries {
                    table.pair(Name(name.as_bytes()), *id);
                }
            }
        }
    }
}

/// Output of lowering a single [`PageScene`] into a Flate-compressed PDF content stream.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct LoweredPageContent {
    /// Flate-compressed PDF content stream bytes.
    pub(crate) compressed_stream: Vec<u8>,
    pub(crate) used: UsedResources,
    /// Layers of the page, with inner ones before those around them.
    pub(crate) layers: Vec<LoweredLayer>,
    /// Interactive link annotations extracted from this page in document order.
    pub(crate) links: Vec<CollectedLink>,
}

/// Subsetted font lookup entry used during clean compacted export.
#[derive(Debug, Clone, Copy)]
pub(crate) struct CompactFontInfo<'a> {
    pub(crate) pdf_resource_name: &'a str,
    pub(crate) metrics: &'a ParsedFontMetrics,
    pub(crate) remapper: &'a GlyphRemapper,
    /// Texts of glyphs in the `/ToUnicode` stream.
    pub(crate) texts: &'a BTreeMap<u16, String>,
}

/// Maps scene [`FontId`] handles to deduplicated subsetted font entries.
pub(crate) type CompactFontLookup<'a> = BTreeMap<FontId, CompactFontInfo<'a>>;

/// Maps scene [`ImageId`] handles to deduplicated PDF `/XObject` resource names.
pub(crate) type CompactImageLookup = BTreeMap<ImageId, String>;

/// Child node inside a captured PDF/UA-2 logical structure element.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StructChildNode {
    /// Nested structure element index inside [`PageStructCapture::elements`].
    Elem(usize),
    /// Marked content identifier (`/MCID`) on this page.
    Mcid(i32),
    /// Index of a link annotation inside [`CompactedPageContent::links`].
    LinkAnnot(usize),
}

/// Captured PDF 2.0 structure element emitted while lowering a tagged page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CapturedStructElem {
    pub(crate) role: StructRole2,
    pub(crate) alt: Option<String>,
    pub(crate) children: Vec<StructChildNode>,
}

/// Per-page logical structure tree capture used to build `/StructTreeRoot` and `/ParentTree`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PageStructCapture {
    pub(crate) root_children: Vec<usize>,
    pub(crate) elements: Vec<CapturedStructElem>,
    pub(crate) mcid_to_elem: Vec<usize>,
}

/// Output of lowering a [`PageScene`] for clean compacted (and optionally tagged) export.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct CompactedPageContent {
    pub(crate) compressed_stream: Vec<u8>,
    pub(crate) used: UsedResources,
    /// Layers of the page, with inner ones before those around them.
    pub(crate) layers: Vec<LoweredLayer>,
    pub(crate) links: Vec<CollectedLink>,
    pub(crate) struct_capture: Option<PageStructCapture>,
}

/// Lowers a [`PageScene`] from top-left Y-down coordinates into a deterministic Flate-compressed
/// PDF content stream (bottom-left Y-up).
pub(crate) fn lower_page_scene(
    page: &PageScene,
    font_registry: &LiveFontRegistry,
    image_registry: &LiveImageRegistry,
) -> Result<LoweredPageContent, PdfError> {
    let mut ctx = LowerContext {
        content: Content::with_settings(Settings { pretty: false }),
        page_height: page.size.height,
        fonts: FontResolver::Live(font_registry),
        images: ImageResolver::Live(image_registry),
        used: UsedResources::default(),
        layers: Vec::new(),
        links: Vec::new(),
        tagging: None,
    };

    ctx.lower_items(&page.items, Transform2D::IDENTITY, 0)?;

    let raw_stream = ctx.content.finish();
    let compressed_stream = compress_to_vec_zlib(raw_stream.as_slice(), ZLIB_LEVEL);

    Ok(LoweredPageContent {
        compressed_stream,
        used: ctx.used,
        layers: ctx.layers,
        links: ctx.links,
    })
}

/// Lowers a [`PageScene`] using deduplicated subsetted fonts, deduplicated images, and optional
/// PDF/UA-2 marked content sequences (`BDC`/`EMC` + `/Artifact BMC ... EMC`).
pub(crate) fn lower_page_scene_compacted(
    page: &PageScene,
    font_lookup: &CompactFontLookup<'_>,
    image_lookup: &CompactImageLookup,
    tagged: bool,
) -> Result<CompactedPageContent, PdfError> {
    let tagging = if tagged {
        Some(TaggingState::new())
    } else {
        None
    };

    let mut ctx = LowerContext {
        content: Content::with_settings(Settings { pretty: false }),
        page_height: page.size.height,
        fonts: FontResolver::Compact(font_lookup),
        images: ImageResolver::Compact(image_lookup),
        used: UsedResources::default(),
        layers: Vec::new(),
        links: Vec::new(),
        tagging,
    };

    ctx.lower_items(&page.items, Transform2D::IDENTITY, 0)?;

    let raw_stream = ctx.content.finish();
    let compressed_stream = compress_to_vec_zlib(raw_stream.as_slice(), ZLIB_LEVEL);
    let struct_capture = ctx.tagging.map(TaggingState::finish);

    Ok(CompactedPageContent {
        compressed_stream,
        used: ctx.used,
        layers: ctx.layers,
        links: ctx.links,
        struct_capture,
    })
}

enum FontResolver<'a> {
    Live(&'a LiveFontRegistry),
    Compact(&'a CompactFontLookup<'a>),
}

enum ImageResolver<'a> {
    Live(&'a LiveImageRegistry),
    Compact(&'a CompactImageLookup),
}

struct TaggingState {
    root_children: Vec<usize>,
    elements: Vec<CapturedStructElem>,
    mcid_to_elem: Vec<usize>,
    active_stack: Vec<(usize, String)>,
    inside_artifact: bool,
}

impl TaggingState {
    fn new() -> Self {
        Self {
            root_children: Vec::new(),
            elements: Vec::new(),
            mcid_to_elem: Vec::new(),
            active_stack: Vec::new(),
            inside_artifact: false,
        }
    }

    fn push_elem(&mut self, role: StructRole2, alt: Option<String>) -> usize {
        let idx = self.elements.len();
        self.elements.push(CapturedStructElem {
            role,
            alt,
            children: Vec::new(),
        });
        if let Some(&(parent_idx, _)) = self.active_stack.last() {
            self.elements[parent_idx]
                .children
                .push(StructChildNode::Elem(idx));
        } else {
            self.root_children.push(idx);
        }
        idx
    }

    fn alloc_mcid(&mut self, elem_idx: usize) -> i32 {
        let mcid = self.mcid_to_elem.len() as i32;
        self.mcid_to_elem.push(elem_idx);
        self.elements[elem_idx]
            .children
            .push(StructChildNode::Mcid(mcid));
        mcid
    }

    fn attach_link_annot(&mut self, link_idx: usize) {
        if self.inside_artifact {
            return;
        }
        let elem_idx = self.push_elem(StructRole2::Link, None);
        self.elements[elem_idx]
            .children
            .push(StructChildNode::LinkAnnot(link_idx));
    }

    fn finish(self) -> PageStructCapture {
        PageStructCapture {
            root_children: self.root_children,
            elements: self.elements,
            mcid_to_elem: self.mcid_to_elem,
        }
    }
}

fn map_struct_tag(tag: &StructTag) -> Option<(StructRole2, String, Option<String>)> {
    match tag {
        StructTag::Heading(level) => {
            let clamped = (*level).max(1);
            let nz = NonZeroU16::new(u16::from(clamped))?;
            Some((StructRole2::Heading(nz), format!("H{clamped}"), None))
        }
        StructTag::Paragraph => Some((StructRole2::P, "P".to_string(), None)),
        StructTag::Formula { alt_latex } => Some((
            StructRole2::Formula,
            "Formula".to_string(),
            Some(alt_latex.clone()),
        )),
        StructTag::Figure { alt_text } => Some((
            StructRole2::Figure,
            "Figure".to_string(),
            Some(alt_text.clone()),
        )),
        StructTag::Table => Some((StructRole2::Table, "Table".to_string(), None)),
        StructTag::List => Some((StructRole2::L, "L".to_string(), None)),
        StructTag::ListItem => Some((StructRole2::LI, "LI".to_string(), None)),
        StructTag::Artifact => None,
    }
}

struct LowerContext<'a> {
    content: Content,
    page_height: f64,
    fonts: FontResolver<'a>,
    images: ImageResolver<'a>,
    used: UsedResources,
    layers: Vec<LoweredLayer>,
    links: Vec<CollectedLink>,
    tagging: Option<TaggingState>,
}

impl LowerContext<'_> {
    fn lower_items(
        &mut self,
        items: &[SceneItem],
        acc_transform: Transform2D,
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
                    let mc_close = self.begin_leaf_marking(item.struct_tag.as_ref());
                    let res = self.lower_glyph_run(run);
                    if mc_close {
                        self.content.end_marked_content();
                    }
                    res?;
                }
                SceneKind::Path(path) => {
                    if path.commands.is_empty() || (path.fill.is_none() && path.stroke.is_none()) {
                        continue;
                    }
                    let mc_close = self.begin_leaf_marking(item.struct_tag.as_ref());
                    let res = self.lower_path(path);
                    if mc_close {
                        self.content.end_marked_content();
                    }
                    res?;
                }
                SceneKind::Image(image) => {
                    if image.dest_rect.width <= 0.0 || image.dest_rect.height <= 0.0 {
                        continue;
                    }
                    let mc_close = self.begin_leaf_marking(item.struct_tag.as_ref());
                    let res = self.lower_image(image);
                    if mc_close {
                        self.content.end_marked_content();
                    }
                    res?;
                }
                SceneKind::Group(group) => {
                    self.lower_group(group, item.struct_tag.as_ref(), acc_transform, depth)?;
                }
                SceneKind::LinkAnnotation(link) => {
                    self.collect_link(link, acc_transform)?;
                }
            }
        }
        Ok(())
    }

    /// Begins a marked-content sequence (`/<Tag> << /MCID <n> >> BDC` or `/Artifact BMC`) for a
    /// visible leaf item when tagging is active. Returns `true` if `EMC` must be emitted after
    /// drawing the leaf.
    fn begin_leaf_marking(&mut self, tag: Option<&StructTag>) -> bool {
        let Some(tagging) = self.tagging.as_mut() else {
            return false;
        };
        if tagging.inside_artifact {
            return false;
        }
        match tag {
            Some(StructTag::Artifact) => {
                self.content.begin_marked_content(Name(b"Artifact"));
                true
            }
            Some(semantic) => {
                let Some((role, tag_name, alt)) = map_struct_tag(semantic) else {
                    self.content.begin_marked_content(Name(b"Artifact"));
                    return true;
                };
                let elem_idx = tagging.push_elem(role, alt);
                let mcid = tagging.alloc_mcid(elem_idx);
                self.content
                    .begin_marked_content_with_properties(Name(tag_name.as_bytes()))
                    .properties()
                    .identify(mcid);
                true
            }
            None => {
                if let Some((parent_idx, parent_tag)) = tagging.active_stack.last().cloned() {
                    let mcid = tagging.alloc_mcid(parent_idx);
                    self.content
                        .begin_marked_content_with_properties(Name(parent_tag.as_bytes()))
                        .properties()
                        .identify(mcid);
                } else {
                    self.content.begin_marked_content(Name(b"Artifact"));
                }
                true
            }
        }
    }

    fn lower_glyph_run(&mut self, run: &GlyphRun) -> Result<(), PdfError> {
        if run.glyphs.is_empty() {
            return Ok(());
        }
        run.validate(None)?;

        type Font<'a> = (
            String,
            &'a ParsedFontMetrics,
            Option<&'a GlyphRemapper>,
            &'a BTreeMap<u16, String>,
        );
        let (font_name, metrics, remapper, texts): Font<'_> = match self.fonts {
            FontResolver::Live(reg) => {
                let entry = reg
                    .get(run.font)
                    .ok_or(PdfError::UnknownFont { font_id: run.font })?;
                (
                    LiveFontRegistry::pdf_resource_name(run.font),
                    &entry.metrics,
                    None,
                    &entry.shown_texts,
                )
            }
            FontResolver::Compact(lookup) => {
                let info = lookup
                    .get(&run.font)
                    .ok_or(PdfError::UnknownFont { font_id: run.font })?;
                (
                    info.pdf_resource_name.to_string(),
                    info.metrics,
                    Some(info.remapper),
                    info.texts,
                )
            }
        };
        self.used.fonts.insert(run.font);
        self.used.font_names.insert(font_name.clone());

        let font_size = canon_f32_raw(run.font_size_pt);
        let origin_pdf = run.origin.to_pdf_coords(self.page_height)?;
        let ox = origin_pdf.x;
        let oy = origin_pdf.y;

        let alpha_key = color_fill_alpha_key(run.color);
        if let Some(key) = alpha_key {
            self.content.save_state();
            self.emit_ext_gstate(key);
        }

        self.content.begin_text();
        self.content.set_font(Name(font_name.as_bytes()), font_size);
        emit_fill_color(&mut self.content, run.color);
        self.content
            .set_text_matrix([1.0, 0.0, 0.0, 1.0, canon_f32(ox), canon_f32(oy)]);

        let mut cursor_x = 0.0f64;
        let mut tj_open = false;
        let mut gid_run: Vec<u8> = Vec::new();
        let mut pending_adj: Vec<TjToken> = Vec::new();

        let mut in_span = false;

        for (index, glyph) in run.glyphs.iter().enumerate() {
            if glyph.glyph_id > u32::from(u16::MAX) {
                return Err(PdfError::InvalidGlyphId {
                    font_id: run.font,
                    glyph_id: glyph.glyph_id,
                });
            }
            if !glyph.unicode_cluster.is_empty() {
                let is_own_text = needs_actual_text(&run.glyphs[index..], texts);
                if in_span || is_own_text {
                    flush_tj(
                        &mut self.content,
                        &mut gid_run,
                        &mut pending_adj,
                        &mut tj_open,
                    );
                }
                if in_span {
                    self.content.end_marked_content();
                }
                if is_own_text {
                    self.content
                        .begin_marked_content_with_properties(Name(b"Span"))
                        .properties()
                        .actual_text(TextStr(&glyph.unicode_cluster));
                }
                in_span = is_own_text;
            }
            let old_gid = glyph.glyph_id as u16;
            let emit_gid = match remapper {
                Some(map) => map.get(old_gid).ok_or(PdfError::InvalidGlyphId {
                    font_id: run.font,
                    glyph_id: glyph.glyph_id,
                })?,
                None => old_gid,
            };
            let pdf_width = metrics
                .glyph_widths
                .get(usize::from(old_gid))
                .copied()
                .unwrap_or(metrics.default_width);
            let expected_advance = (f32::from(pdf_width) / 1000.0) * font_size;

            if glyph.y_offset != 0.0 {
                // Flush any accumulated TJ sequence before shifting baseline vertically via Tm.
                flush_tj(
                    &mut self.content,
                    &mut gid_run,
                    &mut pending_adj,
                    &mut tj_open,
                );
                let gx = ox + cursor_x + f64::from(glyph.x_offset);
                let gy = oy - f64::from(glyph.y_offset);
                self.content
                    .set_text_matrix([1.0, 0.0, 0.0, 1.0, canon_f32(gx), canon_f32(gy)]);
                self.content.show(Str(&emit_gid.to_be_bytes()));
                cursor_x += f64::from(glyph.x_advance);
                self.content.set_text_matrix([
                    1.0,
                    0.0,
                    0.0,
                    1.0,
                    canon_f32(ox + cursor_x),
                    canon_f32(oy),
                ]);
                continue;
            }

            if glyph.x_offset != 0.0 {
                let pre_adj = canon_f32_raw(-(glyph.x_offset / font_size) * 1000.0);
                if pre_adj.abs() > KERNING_EPSILON {
                    if !gid_run.is_empty() {
                        pending_adj.push(TjToken::Bytes(std::mem::take(&mut gid_run)));
                    }
                    pending_adj.push(TjToken::Adjust(pre_adj));
                }
            }

            gid_run.extend_from_slice(&emit_gid.to_be_bytes());
            tj_open = true;

            let delta_x = (glyph.x_advance - glyph.x_offset) - expected_advance;
            let post_adj = canon_f32_raw(-(delta_x / font_size) * 1000.0);
            if post_adj.abs() > KERNING_EPSILON {
                pending_adj.push(TjToken::Bytes(std::mem::take(&mut gid_run)));
                pending_adj.push(TjToken::Adjust(post_adj));
            }

            cursor_x += f64::from(glyph.x_advance);
        }

        flush_tj(
            &mut self.content,
            &mut gid_run,
            &mut pending_adj,
            &mut tj_open,
        );
        if in_span {
            self.content.end_marked_content();
        }

        self.content.end_text();

        if alpha_key.is_some() {
            self.content.restore_state();
        }
        Ok(())
    }

    fn lower_path(&mut self, path: &PathItem) -> Result<(), PdfError> {
        if path.commands.is_empty() || (path.fill.is_none() && path.stroke.is_none()) {
            return Ok(());
        }
        path.validate()?;

        self.content.save_state();

        let fill_alpha = path.fill.and_then(|f| alpha_u8_opt(f.color));
        let stroke_alpha = path.stroke.as_ref().and_then(|s| alpha_u8_opt(s.color));
        if fill_alpha.is_some() || stroke_alpha.is_some() {
            let key = AlphaStateKey {
                fill_milli: fill_alpha.map_or(1000, alpha_u8_to_milli),
                stroke_milli: stroke_alpha.map_or(1000, alpha_u8_to_milli),
                blend_mode: BlendMode::Normal,
            };
            self.emit_ext_gstate(key);
        }

        if let Some(fill) = path.fill {
            emit_fill_color(&mut self.content, fill.color);
        }
        if let Some(stroke) = &path.stroke {
            emit_stroke_style(&mut self.content, stroke);
        }

        emit_path_commands(&mut self.content, &path.commands, self.page_height)?;

        match (path.fill, path.stroke.is_some()) {
            (Some(fill), true) => match fill.rule {
                FillRule::NonZero => {
                    self.content.fill_nonzero_and_stroke();
                }
                FillRule::EvenOdd => {
                    self.content.fill_even_odd_and_stroke();
                }
            },
            (Some(fill), false) => match fill.rule {
                FillRule::NonZero => {
                    self.content.fill_nonzero();
                }
                FillRule::EvenOdd => {
                    self.content.fill_even_odd();
                }
            },
            (None, true) => {
                self.content.stroke();
            }
            (None, false) => {}
        }

        self.content.restore_state();
        Ok(())
    }

    fn lower_image(&mut self, image: &ImageItem) -> Result<(), PdfError> {
        image.validate(None)?;
        let image_name = match self.images {
            ImageResolver::Live(reg) => {
                if reg.get(image.image_id).is_none() {
                    return Err(PdfError::UnknownImage {
                        image_id: image.image_id,
                    });
                }
                LiveImageRegistry::pdf_resource_name(image.image_id)
            }
            ImageResolver::Compact(lookup) => {
                lookup
                    .get(&image.image_id)
                    .cloned()
                    .ok_or(PdfError::UnknownImage {
                        image_id: image.image_id,
                    })?
            }
        };
        self.used.images.insert(image.image_id);
        self.used.image_names.insert(image_name.clone());

        if image.dest_rect.width <= 0.0 || image.dest_rect.height <= 0.0 {
            return Ok(());
        }

        let pdf_rect = image.dest_rect.to_pdf_coords(self.page_height)?;
        let m_rect = Transform2D([
            pdf_rect.width,
            0.0,
            0.0,
            pdf_rect.height,
            pdf_rect.x,
            pdf_rect.y,
        ]);
        let matrix = if image.transform.is_identity() {
            m_rect
        } else {
            image
                .transform
                .to_pdf_coords(self.page_height)?
                .multiply(&m_rect)
        };

        self.content.save_state();
        self.content.transform(transform_to_f32(&matrix));
        self.content.x_object(Name(image_name.as_bytes()));
        self.content.restore_state();
        Ok(())
    }

    fn lower_group(
        &mut self,
        group: &GroupItem,
        struct_tag: Option<&StructTag>,
        acc_transform: Transform2D,
        depth: usize,
    ) -> Result<(), PdfError> {
        group.transform.validate()?;
        if !group.opacity.is_finite() || !(0.0..=1.0).contains(&group.opacity) {
            return Err(PdfError::Scene(hlx_scene::SceneError::InvalidGeometry {
                context: "Group.opacity",
                reason: "opacity must be finite and within [0.0, 1.0]",
            }));
        }

        let mut entered_artifact = false;
        let mut pushed_elem = false;
        if let Some(tagging) = self.tagging.as_mut()
            && !tagging.inside_artifact
        {
            match struct_tag {
                Some(StructTag::Artifact) => {
                    tagging.inside_artifact = true;
                    entered_artifact = true;
                    self.content.begin_marked_content(Name(b"Artifact"));
                }
                Some(semantic) => {
                    if let Some((role, tag_name, alt)) = map_struct_tag(semantic) {
                        let elem_idx = tagging.push_elem(role, alt);
                        tagging.active_stack.push((elem_idx, tag_name));
                        pushed_elem = true;
                    } else {
                        tagging.inside_artifact = true;
                        entered_artifact = true;
                        self.content.begin_marked_content(Name(b"Artifact"));
                    }
                }
                None => {}
            }
        }

        self.content.save_state();

        if !group.transform.is_identity() {
            let pdf_tx = group.transform.to_pdf_coords(self.page_height)?;
            self.content.transform(transform_to_f32(&pdf_tx));
        }

        if let Some(clip) = &group.clip
            && !clip.is_empty()
        {
            emit_path_commands(&mut self.content, clip, self.page_height)?;
            match group.clip_rule {
                FillRule::NonZero => self.content.clip_nonzero(),
                FillRule::EvenOdd => self.content.clip_even_odd(),
            };
            self.content.end_path();
        }

        let key = AlphaStateKey::uniform(group.opacity, group.compositing.blend_mode);
        if key != AlphaStateKey::uniform(1.0, BlendMode::Normal) {
            self.emit_ext_gstate(key);
        }

        let child_transform = acc_transform.multiply(&group.transform);
        let res = if !group.is_layer() || is_single_mark(group) {
            self.lower_items(&group.children, child_transform, depth + 1)
        } else {
            self.lower_layer(group, child_transform, depth)
        };

        self.content.restore_state();

        if let Some(tagging) = self.tagging.as_mut() {
            if pushed_elem {
                tagging.active_stack.pop();
            }
            if entered_artifact {
                tagging.inside_artifact = false;
                self.content.end_marked_content();
            }
        }
        res
    }

    /// Draws the children of `group` in a form with a transparency group.
    fn lower_layer(
        &mut self,
        group: &GroupItem,
        child_transform: Transform2D,
        depth: usize,
    ) -> Result<(), PdfError> {
        let has_mark = self.begin_leaf_marking(None);
        let inside_artifact = self
            .tagging
            .as_mut()
            // Marks inside the form would need a structure tree of their own.
            .map(|tagging| std::mem::replace(&mut tagging.inside_artifact, true));

        let content = Content::with_settings(Settings { pretty: false });
        let outer_content = std::mem::replace(&mut self.content, content);
        let outer_used = std::mem::take(&mut self.used);
        let result = self.lower_items(&group.children, child_transform, depth + 1);
        let content = std::mem::replace(&mut self.content, outer_content);
        let used = std::mem::replace(&mut self.used, outer_used);
        if let (Some(tagging), Some(was_inside)) = (self.tagging.as_mut(), inside_artifact) {
            tagging.inside_artifact = was_inside;
        }
        result?;

        let boxes = group.children.iter().map(|child| child.bbox);
        if let Some(area) = boxes.reduce(|all, next| all.union(&next)) {
            let area = area.inflate(LAYER_MARGIN)?;
            let index = self.layers.len();
            self.layers.push(LoweredLayer {
                compressed_stream: compress_to_vec_zlib(content.finish().as_slice(), ZLIB_LEVEL),
                bbox: area.to_pdf_bbox(self.page_height)?.map(canon_f32),
                isolated: group.compositing.isolated,
                knockout: group.compositing.knockout,
                used,
            });
            self.used.layers.insert(index);
            let name = LoweredLayer::pdf_resource_name(index);
            self.content.x_object(Name(name.as_bytes()));
        }
        if has_mark {
            self.content.end_marked_content();
        }
        Ok(())
    }

    fn collect_link(
        &mut self,
        link: &LinkAnnotation,
        acc_transform: Transform2D,
    ) -> Result<(), PdfError> {
        link.validate()?;
        let world_rect = acc_transform.transform_rect(link.rect);
        let bbox = world_rect.to_pdf_bbox(self.page_height)?;
        let link_idx = self.links.len();
        self.links.push(CollectedLink {
            pdf_bbox: [
                canon_f32(bbox[0]),
                canon_f32(bbox[1]),
                canon_f32(bbox[2]),
                canon_f32(bbox[3]),
            ],
            target: link.target.clone(),
            border: link.border.clone(),
        });
        if let Some(tagging) = self.tagging.as_mut() {
            tagging.attach_link_annot(link_idx);
        }
        Ok(())
    }

    fn emit_ext_gstate(&mut self, key: AlphaStateKey) {
        self.used.ext_gstates.insert(key);
        let name = key.pdf_resource_name();
        self.content.set_parameters(Name(name.as_bytes()));
    }
}

/// Whether the opacity and blend mode of the layer `group` can be set in the page itself, as there
/// is nothing in it that could overlap.
fn is_single_mark(group: &GroupItem) -> bool {
    let mut marks = group
        .children
        .iter()
        .filter(|child| !matches!(child.kind, SceneKind::LinkAnnotation(_)));
    let mark = marks.next();
    let is_opaque = |color: Color| alpha_u8_opt(color).is_none();
    marks.next().is_none()
        && mark.is_none_or(|mark| match &mark.kind {
            SceneKind::GlyphRun(run) => is_opaque(run.color),
            // Viewers put a path that is both filled and stroked onto the page as one object.
            SceneKind::Path(path) => {
                path.fill.is_none_or(|fill| is_opaque(fill.color))
                    && path.stroke.as_ref().is_none_or(|s| is_opaque(s.color))
            }
            // It may be a PDF figure with many parts.
            SceneKind::Image(_) => !group.compositing.grouped,
            SceneKind::LinkAnnotation(_) => true,
            SceneKind::Group(_) => false,
        })
}

/// Whether copying the first of `glyphs` by its `/ToUnicode` entry would give another text than the
/// scene has. The glyphs without a text behind it belong to it.
fn needs_actual_text(glyphs: &[PositionedGlyph], texts: &BTreeMap<u16, String>) -> bool {
    let [first, rest @ ..] = glyphs else {
        return false;
    };
    let known = u16::try_from(first.glyph_id)
        .ok()
        .and_then(|gid| texts.get(&gid));
    known != Some(&first.unicode_cluster)
        || rest
            .first()
            .is_some_and(|next| next.unicode_cluster.is_empty())
}

enum TjToken {
    Bytes(Vec<u8>),
    Adjust(f32),
}

fn flush_tj(
    content: &mut Content,
    gid_run: &mut Vec<u8>,
    pending: &mut Vec<TjToken>,
    tj_open: &mut bool,
) {
    if !*tj_open {
        return;
    }
    if !gid_run.is_empty() {
        pending.push(TjToken::Bytes(std::mem::take(gid_run)));
    }
    if !pending.is_empty() {
        let mut tj = content.show_positioned();
        let mut items = tj.items();
        for token in pending.drain(..) {
            match token {
                TjToken::Bytes(bytes) => {
                    items.show(Str(&bytes));
                }
                TjToken::Adjust(amount) => {
                    items.adjust(amount);
                }
            }
        }
    }
    *tj_open = false;
}

fn emit_path_commands(
    content: &mut Content,
    commands: &[PathCmd],
    page_height: f64,
) -> Result<(), PdfError> {
    for cmd in commands {
        match *cmd {
            PathCmd::MoveTo(p) => {
                let pt = convert_point(p, page_height)?;
                content.move_to(pt.0, pt.1);
            }
            PathCmd::LineTo(p) => {
                let pt = convert_point(p, page_height)?;
                content.line_to(pt.0, pt.1);
            }
            PathCmd::CubicTo { ctrl1, ctrl2, to } => {
                let c1 = convert_point(ctrl1, page_height)?;
                let c2 = convert_point(ctrl2, page_height)?;
                let end = convert_point(to, page_height)?;
                content.cubic_to(c1.0, c1.1, c2.0, c2.1, end.0, end.1);
            }
            PathCmd::Close => {
                content.close_path();
            }
        }
    }
    Ok(())
}

fn convert_point(p: Point, page_height: f64) -> Result<(f32, f32), PdfError> {
    let pdf = p.to_pdf_coords(page_height)?;
    Ok((canon_f32(pdf.x), canon_f32(pdf.y)))
}

fn emit_fill_color(content: &mut Content, color: Color) {
    match color {
        Color::Rgba8 { r, g, b, .. } => {
            content.set_fill_rgb(
                canon_f32_raw(f32::from(r) / 255.0),
                canon_f32_raw(f32::from(g) / 255.0),
                canon_f32_raw(f32::from(b) / 255.0),
            );
        }
        Color::Cmyk { c, m, y, k } => {
            content.set_fill_cmyk(
                canon_f32_raw(c),
                canon_f32_raw(m),
                canon_f32_raw(y),
                canon_f32_raw(k),
            );
        }
        Color::Gray(level) => {
            content.set_fill_gray(canon_f32_raw(level));
        }
    }
}

fn emit_stroke_style(content: &mut Content, stroke: &StrokeStyle) {
    match stroke.color {
        Color::Rgba8 { r, g, b, .. } => {
            content.set_stroke_rgb(
                canon_f32_raw(f32::from(r) / 255.0),
                canon_f32_raw(f32::from(g) / 255.0),
                canon_f32_raw(f32::from(b) / 255.0),
            );
        }
        Color::Cmyk { c, m, y, k } => {
            content.set_stroke_cmyk(
                canon_f32_raw(c),
                canon_f32_raw(m),
                canon_f32_raw(y),
                canon_f32_raw(k),
            );
        }
        Color::Gray(level) => {
            content.set_stroke_gray(canon_f32_raw(level));
        }
    }
    content.set_line_width(canon_f32(stroke.width));
    content.set_line_cap(match stroke.line_cap {
        LineCap::Butt => LineCapStyle::ButtCap,
        LineCap::Round => LineCapStyle::RoundCap,
        LineCap::Square => LineCapStyle::ProjectingSquareCap,
    });
    content.set_line_join(match stroke.line_join {
        LineJoin::Miter => LineJoinStyle::MiterJoin,
        LineJoin::Round => LineJoinStyle::RoundJoin,
        LineJoin::Bevel => LineJoinStyle::BevelJoin,
    });
    content.set_miter_limit(canon_f32(stroke.miter_limit));
    if !stroke.dash_array.is_empty() {
        let dashes: Vec<f32> = stroke.dash_array.iter().map(|&d| canon_f32(d)).collect();
        content.set_dash_pattern(dashes, canon_f32(stroke.dash_phase));
    }
}

fn color_fill_alpha_key(color: Color) -> Option<AlphaStateKey> {
    alpha_u8_opt(color).map(|a| AlphaStateKey {
        fill_milli: alpha_u8_to_milli(a),
        stroke_milli: 1000,
        blend_mode: BlendMode::Normal,
    })
}

fn alpha_u8_opt(color: Color) -> Option<u8> {
    match color {
        Color::Rgba8 { a, .. } if a < 255 => Some(a),
        _ => None,
    }
}

fn alpha_u8_to_milli(alpha: u8) -> u16 {
    ((u32::from(alpha) * 1000 + 127) / 255) as u16
}

fn alpha_f32_to_milli(alpha: f32) -> u16 {
    (alpha.clamp(0.0, 1.0) * 1000.0).round() as u16
}

fn transform_to_f32(transform: &Transform2D) -> [f32; 6] {
    let [a, b, c, d, e, f] = transform.as_array();
    [
        canon_f32(a),
        canon_f32(b),
        canon_f32(c),
        canon_f32(d),
        canon_f32(e),
        canon_f32(f),
    ]
}

#[inline]
fn canon_f32(value: f64) -> f32 {
    canon_f32_raw(value as f32)
}

#[inline]
fn canon_f32_raw(value: f32) -> f32 {
    if value == 0.0 { 0.0 } else { value }
}
