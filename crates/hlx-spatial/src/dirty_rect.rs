use std::collections::BTreeMap;

use blake3::Hasher;
use hlx_scene::{
    COORD_QUANT_SCALE, Color, Compositing, FillRule, FillStyle, GlyphRun, GroupItem, ImageItem,
    ItemId, LineCap, LineJoin, MAX_GROUP_DEPTH, PageScene, PathCmd, PathItem, PositionedGlyph,
    Rect, SceneItem, SceneKind, StrokeStyle, Transform2D, UNIT_QUANT_SCALE, canonicalize_f64,
    path_bounds,
};

use crate::error::SpatialError;
use crate::page_index::{
    clip_to_opt, cmp_rect_order, expand_degenerate_rect, transform_max_scale,
    validate_non_negative_finite,
};

/// Default anti-aliasing padding (in points) inflated around each dirty rectangle.
pub const DEFAULT_DIRTY_PADDING_PT: f64 = 2.0;

/// Fraction of total page area above which dirty rectangles collapse into a single full-page rect.
pub const DIRTY_COLLAPSE_AREA_RATIO: f64 = 0.65;

#[derive(Debug, Clone, Copy)]
struct LeafSnapshot {
    bbox: Rect,
    z_index: usize,
    visual_hash: [u8; 32],
}

/// Computes a minimal set of pairwise-disjoint dirty rectangles between `old_page` and `new_page`.
///
/// 1. Returns an empty `Vec` in `O(1)` when `old_page.visual_hash == new_page.visual_hash`.
/// 2. Returns the full new page rect when page dimensions changed.
/// 3. Diffs flattened leaf visual items by `(ItemId, occurrence)` and canonical visual hash,
///    collecting removed, added, and modified/moved bounding boxes.
/// 4. Inflates each dirty rect by `padding_pt`, clamps to page bounds, merges overlapping or
///    adjacent rects, and collapses to a single full-page rect if dirty area exceeds 65% of the
///    page area.
pub fn compute_dirty_rects(
    old_page: &PageScene,
    new_page: &PageScene,
    padding_pt: f64,
) -> Result<Vec<Rect>, SpatialError> {
    validate_non_negative_finite(padding_pt, "compute_dirty_rects.padding_pt")?;
    old_page.size.validate()?;
    new_page.size.validate()?;

    if old_page.visual_hash == new_page.visual_hash {
        return Ok(Vec::new());
    }

    let page_rect = new_page.size.to_rect();
    if !sizes_equal(
        old_page.size.width,
        old_page.size.height,
        new_page.size.width,
        new_page.size.height,
    )? {
        return Ok(vec![page_rect]);
    }

    let old_leaves = collect_leaf_snapshots(&old_page.items)?;
    let new_leaves = collect_leaf_snapshots(&new_page.items)?;

    let mut raw_dirty = Vec::new();
    for (key, old_leaf) in &old_leaves {
        match new_leaves.get(key) {
            None => raw_dirty.push(old_leaf.bbox),
            Some(new_leaf) => {
                if old_leaf.visual_hash != new_leaf.visual_hash
                    || !rects_quantized_eq(&old_leaf.bbox, &new_leaf.bbox)
                {
                    raw_dirty.push(old_leaf.bbox);
                    raw_dirty.push(new_leaf.bbox);
                }
            }
        }
    }

    for (key, new_leaf) in &new_leaves {
        if !old_leaves.contains_key(key) {
            raw_dirty.push(new_leaf.bbox);
        }
    }

    // Fallback: if visual hashes differed without any per-leaf content/bbox change, check z-order
    // swaps; if still empty (e.g. font/image data replaced under an unchanged ID), repaint all.
    if raw_dirty.is_empty() {
        for (key, new_leaf) in &new_leaves {
            if let Some(old_leaf) = old_leaves.get(key)
                && old_leaf.z_index != new_leaf.z_index
            {
                raw_dirty.push(new_leaf.bbox);
            }
        }
        if raw_dirty.is_empty() {
            return Ok(vec![page_rect]);
        }
    }

    let mut clamped = Vec::with_capacity(raw_dirty.len());
    for rect in raw_dirty {
        let inflated = rect.inflate(padding_pt)?;
        if let Some(clipped) = inflated.intersection(&page_rect)
            && !clipped.is_empty()
        {
            clamped.push(clipped);
        }
    }

    if clamped.is_empty() {
        return Ok(Vec::new());
    }

    let mut merged = merge_overlapping_rects(clamped);

    let page_area = page_rect.area();
    if page_area > 0.0 {
        let dirty_area: f64 = merged.iter().map(Rect::area).sum();
        if dirty_area > page_area * DIRTY_COLLAPSE_AREA_RATIO {
            return Ok(vec![page_rect]);
        }
    }

    merged.sort_by(cmp_rect_order);
    Ok(merged)
}

fn sizes_equal(w1: f64, h1: f64, w2: f64, h2: f64) -> Result<bool, SpatialError> {
    Ok(canonicalize_f64(w1)? == canonicalize_f64(w2)?
        && canonicalize_f64(h1)? == canonicalize_f64(h2)?)
}

fn collect_leaf_snapshots(
    items: &[SceneItem],
) -> Result<BTreeMap<(ItemId, u32), LeafSnapshot>, SpatialError> {
    let mut leaves = BTreeMap::new();
    let mut counts: BTreeMap<ItemId, u32> = BTreeMap::new();
    let mut z_cursor = 0usize;

    for item in items {
        flatten_item_snapshots(
            item,
            Transform2D::IDENTITY,
            None,
            None,
            [0; 32],
            0,
            &mut counts,
            &mut z_cursor,
            &mut leaves,
        )?;
    }
    Ok(leaves)
}

#[allow(clippy::too_many_arguments)]
fn flatten_item_snapshots(
    item: &SceneItem,
    cum_transform: Transform2D,
    parent_local_clip: Option<Rect>,
    active_page_clip: Option<Rect>,
    layers: LayerHash,
    depth: usize,
    counts: &mut BTreeMap<ItemId, u32>,
    z_cursor: &mut usize,
    out: &mut BTreeMap<(ItemId, u32), LeafSnapshot>,
) -> Result<(), SpatialError> {
    if depth > MAX_GROUP_DEPTH {
        return Err(SpatialError::NestingTooDeep {
            max_depth: MAX_GROUP_DEPTH,
        });
    }

    item.bbox.validate()?;

    let effective_local_bbox = match parent_local_clip {
        Some(clip) => match item.bbox.intersection(&clip) {
            Some(clipped) => clipped,
            None => return Ok(()),
        },
        None => item.bbox,
    };

    match &item.kind {
        SceneKind::LinkAnnotation(_) => Ok(()),
        SceneKind::Group(group) => {
            group.transform.validate()?;
            let group_local_clip = match &group.clip {
                Some(cmds) => match path_bounds(cmds)? {
                    Some(rect) => Some(rect),
                    None => return Ok(()),
                },
                None => None,
            };

            let child_transform = cum_transform.multiply(&group.transform);
            child_transform.validate()?;

            let child_page_clip = match group_local_clip {
                Some(local_clip) => {
                    let transformed_clip = child_transform.transform_rect(local_clip);
                    transformed_clip.validate()?;
                    match active_page_clip {
                        Some(existing) => match existing.intersection(&transformed_clip) {
                            Some(rect) => Some(rect),
                            None => return Ok(()),
                        },
                        None => Some(transformed_clip),
                    }
                }
                None => active_page_clip,
            };

            let child_layers = if group.is_layer() {
                hash_layer(layers, item, group)?
            } else {
                layers
            };
            for child in &group.children {
                flatten_item_snapshots(
                    child,
                    child_transform,
                    group_local_clip,
                    child_page_clip,
                    child_layers,
                    depth + 1,
                    counts,
                    z_cursor,
                    out,
                )?;
            }
            Ok(())
        }
        SceneKind::GlyphRun(_) | SceneKind::Path(_) | SceneKind::Image(_) => {
            let page_bbox = cum_transform.transform_rect(effective_local_bbox);
            page_bbox.validate()?;
            let Some(clipped_page_bbox) = clip_to_opt(page_bbox, active_page_clip) else {
                return Ok(());
            };

            let stroke_half = match &item.kind {
                SceneKind::Path(path) => path
                    .stroke
                    .as_ref()
                    .map_or(0.0, |s| 0.5 * s.width * transform_max_scale(&cum_transform)),
                _ => 0.0,
            };
            let visual_bbox = if stroke_half > 0.0 {
                let padded = clipped_page_bbox.inflate(stroke_half)?;
                clip_to_opt(padded, active_page_clip).unwrap_or(padded)
            } else {
                expand_degenerate_rect(clipped_page_bbox, 0.0)?
            };

            let visual_hash = hash_leaf_visual(item, cum_transform, active_page_clip, layers)?;

            let occ = counts.entry(item.id).or_insert(0);
            let key = (item.id, *occ);
            *occ = occ.saturating_add(1);

            out.insert(
                key,
                LeafSnapshot {
                    bbox: visual_bbox,
                    z_index: *z_cursor,
                    visual_hash,
                },
            );
            *z_cursor = z_cursor.saturating_add(1);
            Ok(())
        }
    }
}

fn merge_overlapping_rects(mut rects: Vec<Rect>) -> Vec<Rect> {
    loop {
        rects.sort_by(cmp_rect_order);
        let mut next: Vec<Rect> = Vec::with_capacity(rects.len());
        let mut changed = false;

        for rect in rects {
            if let Some(pos) = next.iter().position(|existing| existing.intersects(&rect)) {
                next[pos] = next[pos].union(&rect);
                changed = true;
            } else {
                next.push(rect);
            }
        }

        rects = next;
        if !changed {
            return rects;
        }
    }
}

fn rects_quantized_eq(a: &Rect, b: &Rect) -> bool {
    quant_eq(a.x, b.x)
        && quant_eq(a.y, b.y)
        && quant_eq(a.width, b.width)
        && quant_eq(a.height, b.height)
}

fn quant_eq(a: f64, b: f64) -> bool {
    let Ok(ac) = canonicalize_f64(a) else {
        return false;
    };
    let Ok(bc) = canonicalize_f64(b) else {
        return false;
    };
    let aq = (ac * COORD_QUANT_SCALE).round();
    let bq = (bc * COORD_QUANT_SCALE).round();
    if aq == 0.0 && bq == 0.0 {
        return true;
    }
    if (-9e18..=9e18).contains(&aq) && (-9e18..=9e18).contains(&bq) {
        (aq as i64) == (bq as i64)
    } else {
        ac.to_bits() == bc.to_bits()
    }
}

/// Identifies the layers around an item, from the outermost one to the innermost.
type LayerHash = [u8; 32];

/// Adds the layer `item`. A change of one affects all items in it.
fn hash_layer(
    outer: LayerHash,
    item: &SceneItem,
    group: &GroupItem,
) -> Result<LayerHash, SpatialError> {
    let Compositing {
        blend_mode,
        isolated,
        knockout,
        grouped,
    } = group.compositing;
    let mut hasher = Hasher::new();
    hasher.update(&outer);
    hasher.update(&[
        blend_mode as u8,
        u8::from(isolated),
        u8::from(knockout),
        u8::from(grouped),
    ]);
    hash_quantized(&mut hasher, f64::from(group.opacity), UNIT_QUANT_SCALE)?;
    // Tells layers apart, and one with many items from many with one.
    hash_rect(&mut hasher, item.bbox)?;
    hasher.update(&(group.children.len() as u64).to_le_bytes());
    Ok(*hasher.finalize().as_bytes())
}

fn hash_leaf_visual(
    item: &SceneItem,
    cum_transform: Transform2D,
    active_page_clip: Option<Rect>,
    layers: LayerHash,
) -> Result<[u8; 32], SpatialError> {
    let mut hasher = Hasher::new();
    hasher.update(b"hlx-spatial:leaf-visual:v1");
    hash_transform(&mut hasher, cum_transform)?;
    match active_page_clip {
        None => {
            hasher.update(&[0u8]);
        }
        Some(clip) => {
            hasher.update(&[1u8]);
            hash_rect(&mut hasher, clip)?;
        }
    }
    hasher.update(&layers);

    match &item.kind {
        SceneKind::GlyphRun(run) => {
            hasher.update(&[1u8]);
            hash_glyph_run(&mut hasher, run)?;
        }
        SceneKind::Path(path) => {
            hasher.update(&[2u8]);
            hash_path_item(&mut hasher, path)?;
        }
        SceneKind::Image(image) => {
            hasher.update(&[3u8]);
            hash_image_item(&mut hasher, image)?;
        }
        SceneKind::LinkAnnotation(_) => {
            hasher.update(&[4u8]);
        }
        SceneKind::Group(group) => {
            hasher.update(&[5u8]);
            hash_group_header(&mut hasher, group)?;
        }
    }

    Ok(*hasher.finalize().as_bytes())
}

fn hash_glyph_run(hasher: &mut Hasher, run: &GlyphRun) -> Result<(), SpatialError> {
    hasher.update(&run.font.as_u32().to_le_bytes());
    hash_quantized(hasher, f64::from(run.font_size_pt), COORD_QUANT_SCALE)?;
    hash_color(hasher, run.color)?;
    hash_quantized(hasher, run.origin.x, COORD_QUANT_SCALE)?;
    hash_quantized(hasher, run.origin.y, COORD_QUANT_SCALE)?;
    hasher.update(&(run.glyphs.len() as u64).to_le_bytes());
    for glyph in &run.glyphs {
        hash_glyph(hasher, glyph)?;
    }
    Ok(())
}

fn hash_glyph(hasher: &mut Hasher, glyph: &PositionedGlyph) -> Result<(), SpatialError> {
    hasher.update(&glyph.glyph_id.to_le_bytes());
    hash_quantized(hasher, f64::from(glyph.x_advance), COORD_QUANT_SCALE)?;
    hash_quantized(hasher, f64::from(glyph.x_offset), COORD_QUANT_SCALE)?;
    hash_quantized(hasher, f64::from(glyph.y_offset), COORD_QUANT_SCALE)
}

fn hash_path_item(hasher: &mut Hasher, path: &PathItem) -> Result<(), SpatialError> {
    hash_path_commands(hasher, &path.commands)?;
    hash_fill_style(hasher, path.fill.as_ref())?;
    hash_stroke_style(hasher, path.stroke.as_ref())
}

fn hash_path_commands(hasher: &mut Hasher, commands: &[PathCmd]) -> Result<(), SpatialError> {
    hasher.update(&(commands.len() as u64).to_le_bytes());
    for cmd in commands {
        match *cmd {
            PathCmd::MoveTo(p) => {
                hasher.update(&[0u8]);
                hash_quantized(hasher, p.x, COORD_QUANT_SCALE)?;
                hash_quantized(hasher, p.y, COORD_QUANT_SCALE)?;
            }
            PathCmd::LineTo(p) => {
                hasher.update(&[1u8]);
                hash_quantized(hasher, p.x, COORD_QUANT_SCALE)?;
                hash_quantized(hasher, p.y, COORD_QUANT_SCALE)?;
            }
            PathCmd::CubicTo { ctrl1, ctrl2, to } => {
                hasher.update(&[2u8]);
                hash_quantized(hasher, ctrl1.x, COORD_QUANT_SCALE)?;
                hash_quantized(hasher, ctrl1.y, COORD_QUANT_SCALE)?;
                hash_quantized(hasher, ctrl2.x, COORD_QUANT_SCALE)?;
                hash_quantized(hasher, ctrl2.y, COORD_QUANT_SCALE)?;
                hash_quantized(hasher, to.x, COORD_QUANT_SCALE)?;
                hash_quantized(hasher, to.y, COORD_QUANT_SCALE)?;
            }
            PathCmd::Close => {
                hasher.update(&[3u8]);
            }
        }
    }
    Ok(())
}

fn hash_fill_style(hasher: &mut Hasher, fill: Option<&FillStyle>) -> Result<(), SpatialError> {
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

fn hash_stroke_style(
    hasher: &mut Hasher,
    stroke: Option<&StrokeStyle>,
) -> Result<(), SpatialError> {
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
            hasher.update(&(style.dash_array.len() as u64).to_le_bytes());
            for &dash in &style.dash_array {
                hash_quantized(hasher, dash, COORD_QUANT_SCALE)?;
            }
            hash_quantized(hasher, style.dash_phase, COORD_QUANT_SCALE)
        }
    }
}

fn hash_image_item(hasher: &mut Hasher, image: &ImageItem) -> Result<(), SpatialError> {
    hasher.update(&image.image_id.as_u32().to_le_bytes());
    hash_rect(hasher, image.dest_rect)?;
    hash_transform(hasher, image.transform)
}

fn hash_group_header(hasher: &mut Hasher, group: &GroupItem) -> Result<(), SpatialError> {
    hash_transform(hasher, group.transform)?;
    match &group.clip {
        None => {
            hasher.update(&[0u8]);
        }
        Some(cmds) => {
            hasher.update(&[1u8]);
            hash_path_commands(hasher, cmds)?;
        }
    }
    hash_quantized(hasher, f64::from(group.opacity), UNIT_QUANT_SCALE)
}

fn hash_color(hasher: &mut Hasher, color: Color) -> Result<(), SpatialError> {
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

fn hash_rect(hasher: &mut Hasher, rect: Rect) -> Result<(), SpatialError> {
    hash_quantized(hasher, rect.x, COORD_QUANT_SCALE)?;
    hash_quantized(hasher, rect.y, COORD_QUANT_SCALE)?;
    hash_quantized(hasher, rect.width, COORD_QUANT_SCALE)?;
    hash_quantized(hasher, rect.height, COORD_QUANT_SCALE)
}

fn hash_transform(hasher: &mut Hasher, t: Transform2D) -> Result<(), SpatialError> {
    hash_quantized(hasher, t.a(), UNIT_QUANT_SCALE)?;
    hash_quantized(hasher, t.b(), UNIT_QUANT_SCALE)?;
    hash_quantized(hasher, t.c(), UNIT_QUANT_SCALE)?;
    hash_quantized(hasher, t.d(), UNIT_QUANT_SCALE)?;
    hash_quantized(hasher, t.e(), COORD_QUANT_SCALE)?;
    hash_quantized(hasher, t.f(), COORD_QUANT_SCALE)
}

fn hash_quantized(hasher: &mut Hasher, value: f64, scale: f64) -> Result<(), SpatialError> {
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
