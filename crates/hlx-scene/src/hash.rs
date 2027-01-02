use serde::{Deserialize, Serialize};

use crate::error::SceneError;
use crate::form::{FormField, FormFieldAppearance, FormFieldKind};
use crate::geometry::{Color, Point, Rect, Size, Transform2D};
use crate::resource::{FontId, ImageId, ResourceRegistry};
use crate::scene::{
    Compositing, FillRule, FillStyle, GlyphRun, GroupItem, ImageItem, LineCap, LineJoin,
    LinkAnnotation, LinkTarget, PageScene, PathCmd, PathItem, PositionedGlyph, SceneHash,
    SceneItem, SceneKind, StrokeStyle, StructTag,
};

/// Quantization scale for coordinates and lengths in points (`1e-4 pt` precision).
pub const COORD_QUANT_SCALE: f64 = 10_000.0;

/// Quantization scale for dimensionless values such as matrix scales, opacity, and color channels
/// (`1e-6` precision).
pub const UNIT_QUANT_SCALE: f64 = 1_000_000.0;

/// Collects the input of a hash. BLAKE3 takes one long input much faster than thousands of short
/// ones, of which a page has several for every glyph.
#[derive(Default)]
struct Hasher {
    input: Vec<u8>,
}

impl Hasher {
    fn new() -> Self {
        Self::default()
    }

    fn update(&mut self, bytes: &[u8]) {
        self.input.extend_from_slice(bytes);
    }

    fn finalize(&self) -> blake3::Hash {
        blake3::hash(&self.input)
    }
}

/// Canonical hashes separating pixel-rendering changes from PDF semantic/link changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PageHashes {
    /// Hash covering only rendering-relevant visual state (excludes links, `StructTag`s, Unicode
    /// clusters, `SpanId`, `ItemId`, `page_index`, and item `bbox`).
    pub visual_hash: SceneHash,
    /// Hash covering visual state plus PDF structure tags, link annotations, and Unicode clusters.
    pub pdf_hash: SceneHash,
}

/// Validates that `value` is finite and canonicalizes `-0.0` to `+0.0`.
pub fn canonicalize_f64(value: f64) -> Result<f64, SceneError> {
    if !value.is_finite() {
        return Err(SceneError::InvalidGeometry {
            context: "canonicalize_f64",
            reason: "floating-point value must be finite",
        });
    }
    Ok(if value == 0.0 { 0.0 } else { value })
}

/// Computes both canonical [`PageHashes::visual_hash`] and [`PageHashes::pdf_hash`] for `page`.
///
/// Validates all geometry, nesting depth, and referenced font/image resources before returning.
pub fn compute_page_hashes(
    page: &PageScene,
    resources: &ResourceRegistry,
) -> Result<PageHashes, SceneError> {
    page.validate(resources)?;

    let mut visual_hasher = Hasher::new();
    visual_hasher.update(b"hlx-scene:page-visual:v1");
    hash_size(&mut visual_hasher, page.size)?;
    let visual_count = page
        .items
        .iter()
        .filter(|item| has_visual_content(item))
        .count();
    hash_usize(&mut visual_hasher, visual_count);
    for item in &page.items {
        if has_visual_content(item) {
            hash_item_visual(&mut visual_hasher, item, resources, true)?;
        }
    }
    if !page.form_fields.is_empty() {
        visual_hasher.update(b"hlx-scene:form-fields-visual:v1");
        hash_usize(&mut visual_hasher, page.form_fields.len());
        for field in &page.form_fields {
            hash_form_field_visual(&mut visual_hasher, field)?;
        }
    }

    let mut pdf_hasher = Hasher::new();
    pdf_hasher.update(b"hlx-scene:page-pdf:v1");
    hash_size(&mut pdf_hasher, page.size)?;
    hash_usize(&mut pdf_hasher, page.items.len());
    for item in &page.items {
        hash_item_pdf(&mut pdf_hasher, item, resources, true)?;
    }
    if !page.form_fields.is_empty() {
        pdf_hasher.update(b"hlx-scene:form-fields-pdf:v1");
        hash_usize(&mut pdf_hasher, page.form_fields.len());
        for field in &page.form_fields {
            hash_form_field_pdf(&mut pdf_hasher, field)?;
        }
    }

    Ok(PageHashes {
        visual_hash: SceneHash(*visual_hasher.finalize().as_bytes()),
        pdf_hash: SceneHash(*pdf_hasher.finalize().as_bytes()),
    })
}

/// Computes the canonical PDF-level [`SceneHash`] for `page`.
pub fn compute_page_hash(
    page: &PageScene,
    resources: &ResourceRegistry,
) -> Result<SceneHash, SceneError> {
    compute_page_hashes(page, resources).map(|hashes| hashes.pdf_hash)
}

/// Computes canonical hashes for a single [`SceneItem`] during diffing.
///
/// Unlike [`compute_page_hashes`], this helper falls back to hashing raw [`FontId`]/[`ImageId`]
/// values if a caller constructed a [`crate::DocumentScene`] without registering the referenced
/// resource.
pub(crate) fn compute_item_hashes(
    item: &SceneItem,
    resources: &ResourceRegistry,
) -> Result<PageHashes, SceneError> {
    let mut visual_hasher = Hasher::new();
    visual_hasher.update(b"hlx-scene:item-visual:v1");
    if has_visual_content(item) {
        visual_hasher.update(&[1u8]);
        hash_item_visual(&mut visual_hasher, item, resources, false)?;
    } else {
        visual_hasher.update(&[0u8]);
    }

    let mut pdf_hasher = Hasher::new();
    pdf_hasher.update(b"hlx-scene:item-pdf:v1");
    hash_item_pdf(&mut pdf_hasher, item, resources, false)?;

    Ok(PageHashes {
        visual_hash: SceneHash(*visual_hasher.finalize().as_bytes()),
        pdf_hash: SceneHash(*pdf_hasher.finalize().as_bytes()),
    })
}

pub(crate) fn rects_quantized_eq(lhs: &Rect, rhs: &Rect) -> bool {
    quantized_pair_eq(lhs.x, rhs.x, COORD_QUANT_SCALE)
        && quantized_pair_eq(lhs.y, rhs.y, COORD_QUANT_SCALE)
        && quantized_pair_eq(lhs.width, rhs.width, COORD_QUANT_SCALE)
        && quantized_pair_eq(lhs.height, rhs.height, COORD_QUANT_SCALE)
}

fn quantized_pair_eq(lhs: f64, rhs: f64, scale: f64) -> bool {
    if !lhs.is_finite() || !rhs.is_finite() {
        return lhs.to_bits() == rhs.to_bits();
    }
    let l = if lhs == 0.0 { 0.0 } else { lhs };
    let r = if rhs == 0.0 { 0.0 } else { rhs };
    let ls = (l * scale).round();
    let rs = (r * scale).round();
    if ls == 0.0 && rs == 0.0 {
        return true;
    }
    if (-9e18..=9e18).contains(&ls) && (-9e18..=9e18).contains(&rs) {
        (ls as i64) == (rs as i64)
    } else {
        l.to_bits() == r.to_bits()
    }
}

fn has_visual_content(item: &SceneItem) -> bool {
    match &item.kind {
        SceneKind::GlyphRun(_) | SceneKind::Path(_) | SceneKind::Image(_) => true,
        SceneKind::LinkAnnotation(_) => false,
        SceneKind::Group(group) => group.children.iter().any(has_visual_content),
    }
}

fn hash_item_visual(
    hasher: &mut Hasher,
    item: &SceneItem,
    resources: &ResourceRegistry,
    strict_resources: bool,
) -> Result<(), SceneError> {
    match &item.kind {
        SceneKind::GlyphRun(run) => {
            hasher.update(&[1u8]);
            hash_glyph_run(hasher, run, resources, false, strict_resources)
        }
        SceneKind::Path(path) => {
            hasher.update(&[2u8]);
            hash_path_item(hasher, path)
        }
        SceneKind::Image(image) => {
            hasher.update(&[3u8]);
            hash_image_item(hasher, image, resources, strict_resources)
        }
        SceneKind::LinkAnnotation(_) => Ok(()),
        SceneKind::Group(group) => {
            hasher.update(&[5u8]);
            hash_group_header(hasher, group)?;
            let visual_count = group
                .children
                .iter()
                .filter(|child| has_visual_content(child))
                .count();
            hash_usize(hasher, visual_count);
            for child in &group.children {
                if has_visual_content(child) {
                    hash_item_visual(hasher, child, resources, strict_resources)?;
                }
            }
            Ok(())
        }
    }
}

fn hash_item_pdf(
    hasher: &mut Hasher,
    item: &SceneItem,
    resources: &ResourceRegistry,
    strict_resources: bool,
) -> Result<(), SceneError> {
    hash_struct_tag(hasher, item.struct_tag.as_ref());
    match &item.kind {
        SceneKind::GlyphRun(run) => {
            hasher.update(&[1u8]);
            hash_glyph_run(hasher, run, resources, true, strict_resources)
        }
        SceneKind::Path(path) => {
            hasher.update(&[2u8]);
            hash_path_item(hasher, path)
        }
        SceneKind::Image(image) => {
            hasher.update(&[3u8]);
            hash_image_item(hasher, image, resources, strict_resources)
        }
        SceneKind::LinkAnnotation(link) => {
            hasher.update(&[4u8]);
            hash_link_annotation(hasher, link)
        }
        SceneKind::Group(group) => {
            hasher.update(&[5u8]);
            hash_group_header(hasher, group)?;
            hash_usize(hasher, group.children.len());
            for child in &group.children {
                hash_item_pdf(hasher, child, resources, strict_resources)?;
            }
            Ok(())
        }
    }
}

fn hash_struct_tag(hasher: &mut Hasher, tag: Option<&StructTag>) {
    match tag {
        None => {
            hasher.update(&[0u8]);
        }
        Some(StructTag::Heading(level)) => {
            hasher.update(&[1u8, *level]);
        }
        Some(StructTag::Paragraph) => {
            hasher.update(&[2u8]);
        }
        Some(StructTag::Formula { alt_latex }) => {
            hasher.update(&[3u8]);
            hash_str(hasher, alt_latex);
        }
        Some(StructTag::Figure { alt_text }) => {
            hasher.update(&[4u8]);
            hash_str(hasher, alt_text);
        }
        Some(StructTag::Table) => {
            hasher.update(&[5u8]);
        }
        Some(StructTag::List) => {
            hasher.update(&[6u8]);
        }
        Some(StructTag::ListItem) => {
            hasher.update(&[7u8]);
        }
        Some(StructTag::Artifact) => {
            hasher.update(&[8u8]);
        }
    }
}

fn hash_glyph_run(
    hasher: &mut Hasher,
    run: &GlyphRun,
    resources: &ResourceRegistry,
    include_unicode: bool,
    strict_resources: bool,
) -> Result<(), SceneError> {
    hash_font_ref(hasher, run.font, resources, strict_resources)?;
    hash_quantized(hasher, f64::from(run.font_size_pt), COORD_QUANT_SCALE)?;
    hash_color(hasher, run.color)?;
    hash_point(hasher, run.origin)?;
    hash_usize(hasher, run.glyphs.len());
    for glyph in &run.glyphs {
        hash_glyph(hasher, glyph, include_unicode)?;
    }
    Ok(())
}

fn hash_glyph(
    hasher: &mut Hasher,
    glyph: &PositionedGlyph,
    include_unicode: bool,
) -> Result<(), SceneError> {
    hasher.update(&glyph.glyph_id.to_le_bytes());
    hash_quantized(hasher, f64::from(glyph.x_advance), COORD_QUANT_SCALE)?;
    hash_quantized(hasher, f64::from(glyph.x_offset), COORD_QUANT_SCALE)?;
    hash_quantized(hasher, f64::from(glyph.y_offset), COORD_QUANT_SCALE)?;
    if include_unicode {
        hash_str(hasher, &glyph.unicode_cluster);
    }
    Ok(())
}

fn hash_path_item(hasher: &mut Hasher, path: &PathItem) -> Result<(), SceneError> {
    hash_path_commands(hasher, &path.commands)?;
    hash_fill_style(hasher, path.fill.as_ref())?;
    hash_stroke_style(hasher, path.stroke.as_ref())
}

fn hash_path_commands(hasher: &mut Hasher, commands: &[PathCmd]) -> Result<(), SceneError> {
    hash_usize(hasher, commands.len());
    for cmd in commands {
        match *cmd {
            PathCmd::MoveTo(p) => {
                hasher.update(&[0u8]);
                hash_point(hasher, p)?;
            }
            PathCmd::LineTo(p) => {
                hasher.update(&[1u8]);
                hash_point(hasher, p)?;
            }
            PathCmd::CubicTo { ctrl1, ctrl2, to } => {
                hasher.update(&[2u8]);
                hash_point(hasher, ctrl1)?;
                hash_point(hasher, ctrl2)?;
                hash_point(hasher, to)?;
            }
            PathCmd::Close => {
                hasher.update(&[3u8]);
            }
        }
    }
    Ok(())
}

fn hash_fill_style(hasher: &mut Hasher, fill: Option<&FillStyle>) -> Result<(), SceneError> {
    match fill {
        None => {
            hasher.update(&[0u8]);
            Ok(())
        }
        Some(style) => {
            hasher.update(&[1u8]);
            hash_color(hasher, style.color)?;
            let rule_byte = match style.rule {
                FillRule::NonZero => 0u8,
                FillRule::EvenOdd => 1u8,
            };
            hasher.update(&[rule_byte]);
            Ok(())
        }
    }
}

fn hash_stroke_style(hasher: &mut Hasher, stroke: Option<&StrokeStyle>) -> Result<(), SceneError> {
    match stroke {
        None => {
            hasher.update(&[0u8]);
            Ok(())
        }
        Some(style) => {
            hasher.update(&[1u8]);
            hash_color(hasher, style.color)?;
            hash_quantized(hasher, style.width, COORD_QUANT_SCALE)?;
            let cap_byte = match style.line_cap {
                LineCap::Butt => 0u8,
                LineCap::Round => 1u8,
                LineCap::Square => 2u8,
            };
            let join_byte = match style.line_join {
                LineJoin::Miter => 0u8,
                LineJoin::Round => 1u8,
                LineJoin::Bevel => 2u8,
            };
            hasher.update(&[cap_byte, join_byte]);
            hash_quantized(hasher, style.miter_limit, UNIT_QUANT_SCALE)?;
            hash_usize(hasher, style.dash_array.len());
            for &dash in &style.dash_array {
                hash_quantized(hasher, dash, COORD_QUANT_SCALE)?;
            }
            hash_quantized(hasher, style.dash_phase, COORD_QUANT_SCALE)
        }
    }
}

fn hash_image_item(
    hasher: &mut Hasher,
    image: &ImageItem,
    resources: &ResourceRegistry,
    strict_resources: bool,
) -> Result<(), SceneError> {
    hash_image_ref(hasher, image.image_id, resources, strict_resources)?;
    hash_rect(hasher, image.dest_rect)?;
    hash_transform(hasher, image.transform)
}

fn hash_link_annotation(hasher: &mut Hasher, link: &LinkAnnotation) -> Result<(), SceneError> {
    hash_rect(hasher, link.rect)?;
    match &link.target {
        LinkTarget::InternalPage { page, y_pt } => {
            hasher.update(&[0u8]);
            hasher.update(&page.to_le_bytes());
            hash_quantized(hasher, *y_pt, COORD_QUANT_SCALE)?;
        }
        LinkTarget::NamedDest(name) => {
            hasher.update(&[1u8]);
            hash_str(hasher, name);
        }
        LinkTarget::ExternalUri(uri) => {
            hasher.update(&[2u8]);
            hash_str(hasher, uri);
        }
    }
    // Links without a frame hash as they did before frames existed.
    if let Some(border) = &link.border {
        hasher.update(&[0xB0, u8::from(border.underline)]);
        hash_color(hasher, border.color)?;
        hash_quantized(hasher, f64::from(border.width_pt), COORD_QUANT_SCALE)?;
        hash_usize(hasher, border.dash.len());
        for length in &border.dash {
            hash_quantized(hasher, f64::from(*length), COORD_QUANT_SCALE)?;
        }
    }
    Ok(())
}

fn hash_form_field_visual(hasher: &mut Hasher, field: &FormField) -> Result<(), SceneError> {
    hash_rect(hasher, field.rect)?;
    hash_form_appearance(hasher, &field.appearance)?;
    match &field.kind {
        FormFieldKind::Text {
            multiline,
            password,
            default_value,
            ..
        } => {
            hasher.update(&[0u8, u8::from(*multiline), u8::from(*password)]);
            match default_value {
                None => hasher.update(&[0u8]),
                Some(v) => {
                    hasher.update(&[1u8]);
                    hash_str(hasher, v);
                }
            }
        }
        FormFieldKind::CheckBox { checked, .. } => {
            hasher.update(&[1u8, u8::from(*checked)]);
        }
        FormFieldKind::Choice {
            options,
            selected,
            combo,
            ..
        } => {
            hasher.update(&[2u8, u8::from(*combo)]);
            hash_usize(hasher, options.len());
            for opt in options {
                hash_str(hasher, opt);
            }
            match selected {
                None => hasher.update(&[0u8]),
                Some(s) => {
                    hasher.update(&[1u8]);
                    hash_str(hasher, s);
                }
            }
        }
        FormFieldKind::PushButton { caption } => {
            hasher.update(&[3u8]);
            match caption {
                None => hasher.update(&[0u8]),
                Some(c) => {
                    hasher.update(&[1u8]);
                    hash_str(hasher, c);
                }
            }
        }
    }
    Ok(())
}

fn hash_form_field_pdf(hasher: &mut Hasher, field: &FormField) -> Result<(), SceneError> {
    hash_form_field_visual(hasher, field)?;
    hash_str(hasher, &field.name);
    match &field.tooltip {
        None => hasher.update(&[0u8]),
        Some(t) => {
            hasher.update(&[1u8]);
            hash_str(hasher, t);
        }
    }
    hasher.update(&field.flags.to_pdf_ff(&field.kind).to_le_bytes());
    match &field.kind {
        FormFieldKind::Text { max_len, .. } => {
            hasher.update(&[0u8]);
            match max_len {
                None => hasher.update(&[0u8]),
                Some(n) => {
                    hasher.update(&[1u8]);
                    hasher.update(&n.to_le_bytes());
                }
            }
        }
        FormFieldKind::CheckBox { export_value, .. } => {
            hasher.update(&[1u8]);
            hash_str(hasher, export_value);
        }
        FormFieldKind::Choice {
            editable,
            multi_select,
            ..
        } => {
            hasher.update(&[2u8, u8::from(*editable), u8::from(*multi_select)]);
        }
        FormFieldKind::PushButton { .. } => {
            hasher.update(&[3u8]);
        }
    }
    Ok(())
}

fn hash_form_appearance(
    hasher: &mut Hasher,
    appearance: &FormFieldAppearance,
) -> Result<(), SceneError> {
    match appearance.border_color {
        None => hasher.update(&[0u8]),
        Some(c) => {
            hasher.update(&[1u8]);
            hash_color(hasher, c)?;
        }
    }
    hash_quantized(hasher, appearance.border_width_pt, COORD_QUANT_SCALE)?;
    match appearance.fill_color {
        None => hasher.update(&[0u8]),
        Some(c) => {
            hasher.update(&[1u8]);
            hash_color(hasher, c)?;
        }
    }
    hash_color(hasher, appearance.text_color)?;
    hash_quantized(
        hasher,
        f64::from(appearance.font_size_pt),
        COORD_QUANT_SCALE,
    )
}

fn hash_group_header(hasher: &mut Hasher, group: &GroupItem) -> Result<(), SceneError> {
    hash_transform(hasher, group.transform)?;
    match &group.clip {
        None => {
            hasher.update(&[0u8]);
        }
        Some(cmds) => {
            let tag = match group.clip_rule {
                FillRule::NonZero => 1u8,
                FillRule::EvenOdd => 2u8,
            };
            hasher.update(&[tag]);
            hash_path_commands(hasher, cmds)?;
        }
    }
    let Compositing {
        blend_mode,
        isolated,
        knockout,
        grouped,
    } = group.compositing;
    hasher.update(&[
        blend_mode as u8,
        u8::from(isolated),
        u8::from(knockout),
        u8::from(grouped),
    ]);
    hash_quantized(hasher, f64::from(group.opacity), UNIT_QUANT_SCALE)
}

fn hash_font_ref(
    hasher: &mut Hasher,
    font_id: FontId,
    resources: &ResourceRegistry,
    strict: bool,
) -> Result<(), SceneError> {
    if let Some(font) = resources.font(font_id) {
        hasher.update(&[0u8]);
        hasher.update(font.content_hash.as_bytes());
        Ok(())
    } else if strict {
        Err(SceneError::UnknownFont { font_id })
    } else {
        hasher.update(&[1u8]);
        hasher.update(&font_id.as_u32().to_le_bytes());
        Ok(())
    }
}

fn hash_image_ref(
    hasher: &mut Hasher,
    image_id: ImageId,
    resources: &ResourceRegistry,
    strict: bool,
) -> Result<(), SceneError> {
    if let Some(image) = resources.image(image_id) {
        hasher.update(&[0u8]);
        hasher.update(image.content_hash.as_bytes());
        Ok(())
    } else if strict {
        Err(SceneError::UnknownImage { image_id })
    } else {
        hasher.update(&[1u8]);
        hasher.update(&image_id.as_u32().to_le_bytes());
        Ok(())
    }
}

fn hash_color(hasher: &mut Hasher, color: Color) -> Result<(), SceneError> {
    match color {
        Color::Rgba8 { r, g, b, a } => {
            hasher.update(&[0u8, r, g, b, a]);
            Ok(())
        }
        Color::Cmyk { c, m, y, k } => {
            hasher.update(&[1u8]);
            hash_quantized(hasher, f64::from(c), UNIT_QUANT_SCALE)?;
            hash_quantized(hasher, f64::from(m), UNIT_QUANT_SCALE)?;
            hash_quantized(hasher, f64::from(y), UNIT_QUANT_SCALE)?;
            hash_quantized(hasher, f64::from(k), UNIT_QUANT_SCALE)
        }
        Color::Gray(level) => {
            hasher.update(&[2u8]);
            hash_quantized(hasher, f64::from(level), UNIT_QUANT_SCALE)
        }
    }
}

fn hash_point(hasher: &mut Hasher, point: Point) -> Result<(), SceneError> {
    hash_quantized(hasher, point.x, COORD_QUANT_SCALE)?;
    hash_quantized(hasher, point.y, COORD_QUANT_SCALE)
}

fn hash_size(hasher: &mut Hasher, size: Size) -> Result<(), SceneError> {
    hash_quantized(hasher, size.width, COORD_QUANT_SCALE)?;
    hash_quantized(hasher, size.height, COORD_QUANT_SCALE)
}

fn hash_rect(hasher: &mut Hasher, rect: Rect) -> Result<(), SceneError> {
    hash_quantized(hasher, rect.x, COORD_QUANT_SCALE)?;
    hash_quantized(hasher, rect.y, COORD_QUANT_SCALE)?;
    hash_quantized(hasher, rect.width, COORD_QUANT_SCALE)?;
    hash_quantized(hasher, rect.height, COORD_QUANT_SCALE)
}

fn hash_transform(hasher: &mut Hasher, transform: Transform2D) -> Result<(), SceneError> {
    hash_quantized(hasher, transform.a(), UNIT_QUANT_SCALE)?;
    hash_quantized(hasher, transform.b(), UNIT_QUANT_SCALE)?;
    hash_quantized(hasher, transform.c(), UNIT_QUANT_SCALE)?;
    hash_quantized(hasher, transform.d(), UNIT_QUANT_SCALE)?;
    hash_quantized(hasher, transform.e(), COORD_QUANT_SCALE)?;
    hash_quantized(hasher, transform.f(), COORD_QUANT_SCALE)
}

fn hash_quantized(hasher: &mut Hasher, value: f64, scale: f64) -> Result<(), SceneError> {
    let v = canonicalize_f64(value)?;
    let scaled = (v * scale).round();
    if scaled == 0.0 {
        hasher.update(&[0u8]);
        hasher.update(&0i64.to_le_bytes());
    } else if (-9e18..=9e18).contains(&scaled) {
        hasher.update(&[0u8]);
        hasher.update(&(scaled as i64).to_le_bytes());
    } else {
        hasher.update(&[1u8]);
        hasher.update(&v.to_bits().to_le_bytes());
    }
    Ok(())
}

fn hash_usize(hasher: &mut Hasher, value: usize) {
    hasher.update(&(value as u64).to_le_bytes());
}

fn hash_str(hasher: &mut Hasher, s: &str) {
    hash_usize(hasher, s.len());
    hasher.update(s.as_bytes());
}
