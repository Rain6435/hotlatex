use std::collections::BTreeSet;

use hlx_scene::{
    Color, FillRule, FontId, GlyphRun, GroupItem, ImageId, ImageItem, LineCap, LineJoin,
    LinkAnnotation, LinkTarget, MAX_GROUP_DEPTH, PageScene, PathCmd, PathItem, Point, SceneItem,
    SceneKind, StrokeStyle, Transform2D,
};
use miniz_oxide::deflate::compress_to_vec_zlib;
use pdf_writer::types::{LineCapStyle, LineJoinStyle};
use pdf_writer::{Content, Name, Settings, Str};

use crate::error::PdfError;
use crate::font_registry::LiveFontRegistry;
use crate::image_registry::LiveImageRegistry;

/// Default zlib compression level for PDF content streams.
const ZLIB_LEVEL: u8 = 6;

/// Threshold (in thousandths of an em) below which glyph positioning adjustments are omitted.
const KERNING_EPSILON: f32 = 0.01;

/// Deduplicated opacity graphics state key quantized in thousandths (`0..=1000`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct AlphaStateKey {
    /// Non-stroking alpha (`/ca`) in `0..=1000`.
    pub(crate) fill_milli: u16,
    /// Stroking alpha (`/CA`) in `0..=1000`.
    pub(crate) stroke_milli: u16,
}

impl AlphaStateKey {
    /// Constructs a uniform opacity state key where `/ca == /CA`.
    pub(crate) fn uniform(opacity: f32) -> Self {
        let milli = alpha_f32_to_milli(opacity);
        Self {
            fill_milli: milli,
            stroke_milli: milli,
        }
    }

    /// Deterministic PDF `/Resources /ExtGState` resource name (e.g., `GS500` or `GS500_800`).
    pub(crate) fn pdf_resource_name(self) -> String {
        if self.fill_milli == self.stroke_milli {
            format!("GS{}", self.fill_milli)
        } else {
            format!("GS{}_{}", self.fill_milli, self.stroke_milli)
        }
    }

    /// Non-stroking opacity `/ca` as an `f32` in `[0.0, 1.0]`.
    pub(crate) fn fill_alpha(self) -> f32 {
        f32::from(self.fill_milli) / 1000.0
    }

    /// Stroking opacity `/CA` as an `f32` in `[0.0, 1.0]`.
    pub(crate) fn stroke_alpha(self) -> f32 {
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
}

/// Output of lowering a single [`PageScene`] into a Flate-compressed PDF content stream.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct LoweredPageContent {
    /// Flate-compressed PDF content stream bytes.
    pub(crate) compressed_stream: Vec<u8>,
    /// Fonts referenced by this page (sorted deterministically).
    pub(crate) used_fonts: BTreeSet<FontId>,
    /// Images referenced by this page (sorted deterministically).
    pub(crate) used_images: BTreeSet<ImageId>,
    /// Extended graphics states (opacity) referenced by this page (sorted deterministically).
    pub(crate) used_ext_gstates: BTreeSet<AlphaStateKey>,
    /// Interactive link annotations extracted from this page in document order.
    pub(crate) links: Vec<CollectedLink>,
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
        font_registry,
        image_registry,
        used_fonts: BTreeSet::new(),
        used_images: BTreeSet::new(),
        used_ext_gstates: BTreeSet::new(),
        links: Vec::new(),
    };

    ctx.lower_items(&page.items, Transform2D::IDENTITY, 0)?;

    let raw_stream = ctx.content.finish();
    let compressed_stream = compress_to_vec_zlib(raw_stream.as_slice(), ZLIB_LEVEL);

    Ok(LoweredPageContent {
        compressed_stream,
        used_fonts: ctx.used_fonts,
        used_images: ctx.used_images,
        used_ext_gstates: ctx.used_ext_gstates,
        links: ctx.links,
    })
}

struct LowerContext<'a> {
    content: Content,
    page_height: f64,
    font_registry: &'a LiveFontRegistry,
    image_registry: &'a LiveImageRegistry,
    used_fonts: BTreeSet<FontId>,
    used_images: BTreeSet<ImageId>,
    used_ext_gstates: BTreeSet<AlphaStateKey>,
    links: Vec<CollectedLink>,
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
                SceneKind::GlyphRun(run) => self.lower_glyph_run(run)?,
                SceneKind::Path(path) => self.lower_path(path)?,
                SceneKind::Image(image) => self.lower_image(image)?,
                SceneKind::Group(group) => self.lower_group(group, acc_transform, depth)?,
                SceneKind::LinkAnnotation(link) => {
                    self.collect_link(link, acc_transform)?;
                }
            }
        }
        Ok(())
    }

    fn lower_glyph_run(&mut self, run: &GlyphRun) -> Result<(), PdfError> {
        if run.glyphs.is_empty() {
            return Ok(());
        }
        run.validate(None)?;

        let font_entry = self
            .font_registry
            .get(run.font)
            .ok_or(PdfError::UnknownFont { font_id: run.font })?;
        self.used_fonts.insert(run.font);

        let font_name = LiveFontRegistry::pdf_resource_name(run.font);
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

        for glyph in &run.glyphs {
            if glyph.glyph_id > u32::from(u16::MAX) {
                return Err(PdfError::InvalidGlyphId {
                    font_id: run.font,
                    glyph_id: glyph.glyph_id,
                });
            }
            let gid = glyph.glyph_id as u16;
            let pdf_width = font_entry
                .metrics
                .glyph_widths
                .get(usize::from(gid))
                .copied()
                .unwrap_or(font_entry.metrics.default_width);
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
                self.content.show(Str(&gid.to_be_bytes()));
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

            gid_run.extend_from_slice(&gid.to_be_bytes());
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
        if self.image_registry.get(image.image_id).is_none() {
            return Err(PdfError::UnknownImage {
                image_id: image.image_id,
            });
        }
        self.used_images.insert(image.image_id);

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

        let image_name = LiveImageRegistry::pdf_resource_name(image.image_id);
        self.content.save_state();
        self.content.transform(transform_to_f32(&matrix));
        self.content.x_object(Name(image_name.as_bytes()));
        self.content.restore_state();
        Ok(())
    }

    fn lower_group(
        &mut self,
        group: &GroupItem,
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

        self.content.save_state();

        if !group.transform.is_identity() {
            let pdf_tx = group.transform.to_pdf_coords(self.page_height)?;
            self.content.transform(transform_to_f32(&pdf_tx));
        }

        if let Some(clip) = &group.clip
            && !clip.is_empty()
        {
            emit_path_commands(&mut self.content, clip, self.page_height)?;
            self.content.clip_nonzero();
            self.content.end_path();
        }

        if group.opacity < 1.0 {
            let key = AlphaStateKey::uniform(group.opacity);
            self.emit_ext_gstate(key);
        }

        let child_transform = acc_transform.multiply(&group.transform);
        self.lower_items(&group.children, child_transform, depth + 1)?;

        self.content.restore_state();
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
        self.links.push(CollectedLink {
            pdf_bbox: [
                canon_f32(bbox[0]),
                canon_f32(bbox[1]),
                canon_f32(bbox[2]),
                canon_f32(bbox[3]),
            ],
            target: link.target.clone(),
        });
        Ok(())
    }

    fn emit_ext_gstate(&mut self, key: AlphaStateKey) {
        self.used_ext_gstates.insert(key);
        let name = key.pdf_resource_name();
        self.content.set_parameters(Name(name.as_bytes()));
    }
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
