use std::cmp::Ordering;

use hlx_scene::{
    ItemId, MAX_GROUP_DEPTH, PageScene, Point, Rect, SceneItem, SceneKind, StructTag, Transform2D,
    path_bounds,
};
use hlx_span::SpanId;
use rstar::{
    AABB, Envelope, PointDistance, RStarInsertionStrategy, RTree, RTreeObject, RTreeParams,
};
use serde::{Deserialize, Serialize};

use crate::error::SpatialError;

/// Kind priority for container [`SceneKind::Group`] entries.
pub const PRIORITY_GROUP: u8 = 1;

/// Kind priority for vector [`SceneKind::Path`] entries.
pub const PRIORITY_PATH: u8 = 2;

/// Kind priority for raster/vector [`SceneKind::Image`] entries.
pub const PRIORITY_IMAGE: u8 = 2;

/// Kind priority for [`SceneKind::GlyphRun`] entries (highest, beating boxes and groups).
pub const PRIORITY_GLYPH_RUN: u8 = 3;

/// Minimum half-extent expansion applied to degenerate zero-width or zero-height bounding boxes
/// so `rstar` AABB containment and nearest-neighbor queries behave predictably.
pub const DEGENERATE_RECT_EPSILON: f64 = 1e-3;

/// Relative distance-squared tolerance when breaking ties among nearest-neighbor candidates.
const NEAREST_TIE_EPSILON: f64 = 1e-9;

/// Configuration controlling which [`SceneItem`]s are indexed in a [`PageSpatialIndex`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct IndexOptions {
    /// When `false` (default), all [`SpanId::DETACHED`] items are omitted from the index.
    ///
    /// When `true`, detached items carrying a non-[`StructTag::Artifact`] semantic tag are
    /// included in the R\*-tree (though they are still excluded from span-based reverse lookups).
    pub include_detached_tagged: bool,
}

/// Indicates how tightly a forward or backward spatial match corresponds to the query target.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MatchConfidence {
    /// Query hit the exact enclosing span or item geometry.
    Exact,
    /// Forward query target had no visual output, so lookup walked up to an enclosing ancestor.
    Enclosing,
    /// Forward query fell back to the nearest preceding or following visual sibling in the file.
    NearestSibling,
    /// Backward query landed in whitespace/margin and matched the nearest entry within radius.
    Nearest,
}

/// Single flattened page-space visual entry stored in a [`PageSpatialIndex`]'s R\*-tree.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SpatialEntry {
    /// Exact axis-aligned bounding box of this item in page-space coordinates.
    pub bbox: Rect,
    /// Expanded query bounding box ensuring degenerate zero-thickness rules remain queryable.
    pub(crate) query_bbox: Rect,
    /// Source syntax span associated with this item.
    pub span: SpanId,
    /// Stable item identifier from `hlx-scene`.
    pub item_id: ItemId,
    /// Group nesting depth (`0` for top-level page items).
    pub depth: u16,
    /// Hit-testing priority (`GlyphRun` > `Path`/`Image` > `Group`).
    pub kind_priority: u8,
}

impl RTreeObject for SpatialEntry {
    type Envelope = AABB<[f64; 2]>;

    fn envelope(&self) -> Self::Envelope {
        AABB::from_corners(
            [self.query_bbox.min_x(), self.query_bbox.min_y()],
            [self.query_bbox.max_x(), self.query_bbox.max_y()],
        )
    }
}

impl PointDistance for SpatialEntry {
    fn distance_2(&self, point: &[f64; 2]) -> f64 {
        self.envelope().distance_2(point)
    }

    fn contains_point(&self, point: &[f64; 2]) -> bool {
        self.envelope().contains_point(point)
    }
}

/// Result of a point hit-test against a single [`PageSpatialIndex`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PageSpatialHit {
    /// Winning spatial entry from the R\*-tree.
    pub entry: SpatialEntry,
    /// [`MatchConfidence::Exact`] for containment or [`MatchConfidence::Nearest`] within radius.
    pub confidence: MatchConfidence,
}

/// Tuned R\*-tree node parameters reducing depth on typical 2,000-item pages from 5 to 3 levels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct PageTreeParams;

impl RTreeParams for PageTreeParams {
    const MIN_SIZE: usize = 16;
    const MAX_SIZE: usize = 32;
    const REINSERTION_COUNT: usize = 8;
    type DefaultInsertionStrategy = RStarInsertionStrategy;
}

/// Compact 40-byte leaf stored inside the R\*-tree to minimize partitioning swaps and eliminate
/// repeated `AABB::from_corners` computation.
#[derive(Debug, Clone, Copy)]
struct TreeEntry {
    aabb: AABB<[f64; 2]>,
    entry_index: u32,
}

impl RTreeObject for TreeEntry {
    type Envelope = AABB<[f64; 2]>;

    #[inline]
    fn envelope(&self) -> Self::Envelope {
        self.aabb
    }
}

impl PointDistance for TreeEntry {
    #[inline]
    fn distance_2(&self, point: &[f64; 2]) -> f64 {
        self.aabb.distance_2(point)
    }

    #[inline]
    fn contains_point(&self, point: &[f64; 2]) -> bool {
        self.aabb.contains_point(point)
    }
}

/// Per-page 2D R\*-tree spatial index and sorted reverse `SpanId -> Rect` lookup table.
#[derive(Debug, Clone)]
pub struct PageSpatialIndex {
    page_index: u32,
    entries: Vec<SpatialEntry>,
    tree: RTree<TreeEntry, PageTreeParams>,
    span_rects: Vec<(SpanId, Rect)>,
}

impl PageSpatialIndex {
    /// Constructs an empty spatial index for `page_index`.
    #[must_use]
    pub fn empty(page_index: u32) -> Self {
        Self {
            page_index,
            entries: Vec::new(),
            tree: RTree::new_with_params(),
            span_rects: Vec::new(),
        }
    }

    /// Builds a [`PageSpatialIndex`] from `page` using default [`IndexOptions`].
    pub fn from_page(page: &PageScene) -> Result<Self, SpatialError> {
        Self::from_page_with_options(page, IndexOptions::default())
    }

    /// Builds a [`PageSpatialIndex`] from `page` overriding the stored `page_index`.
    pub fn from_page_at_index(
        page_index: u32,
        page: &PageScene,
        options: IndexOptions,
    ) -> Result<Self, SpatialError> {
        page.size.validate()?;

        let mut entries = Vec::with_capacity(page.items.len());
        let mut tree_entries = Vec::with_capacity(page.items.len());
        let mut span_rects = Vec::with_capacity(page.items.len());

        for item in &page.items {
            collect_item_entries(
                item,
                Transform2D::IDENTITY,
                None,
                None,
                0,
                options,
                &mut entries,
                &mut tree_entries,
                &mut span_rects,
            )?;
        }

        let tree = RTree::bulk_load_with_params(tree_entries);

        let is_sorted = span_rects.windows(2).all(|w| {
            w[0].0 < w[1].0
                || (w[0].0 == w[1].0 && cmp_rect_order(&w[0].1, &w[1].1) != Ordering::Greater)
        });
        if !is_sorted {
            span_rects.sort_unstable_by(|(span_a, rect_a), (span_b, rect_b)| {
                span_a
                    .cmp(span_b)
                    .then_with(|| cmp_rect_order(rect_a, rect_b))
            });
        }

        Ok(Self {
            page_index,
            entries,
            tree,
            span_rects,
        })
    }

    /// Builds a [`PageSpatialIndex`] from `page` using explicit [`IndexOptions`].
    pub fn from_page_with_options(
        page: &PageScene,
        options: IndexOptions,
    ) -> Result<Self, SpatialError> {
        Self::from_page_at_index(page.page_index, page, options)
    }

    /// Returns the 0-based page index represented by this spatial index.
    #[must_use]
    pub const fn page_index(&self) -> u32 {
        self.page_index
    }

    /// Updates the stored 0-based page index (used when inserting or removing pages).
    pub(crate) fn set_page_index(&mut self, page_index: u32) {
        self.page_index = page_index;
    }

    /// Returns the number of entries stored in the R\*-tree.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` if the R\*-tree contains no entries.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Iterates over all indexed [`SpatialEntry`] items on this page.
    pub fn entries(&self) -> impl Iterator<Item = &SpatialEntry> {
        self.entries.iter()
    }

    /// Returns all page-space bounding boxes associated with `span` in deterministic reading order.
    #[must_use]
    pub fn rects_for_span(&self, span: SpanId) -> Vec<Rect> {
        if span.is_detached() {
            return Vec::new();
        }
        let start = self.span_rects.partition_point(|(s, _)| *s < span);
        let mut rects = Vec::new();
        for (s, rect) in &self.span_rects[start..] {
            if *s != span {
                break;
            }
            rects.push(*rect);
        }
        rects
    }

    /// Iterates over all unique non-detached [`SpanId`]s present on this page in ascending order.
    pub fn unique_spans(&self) -> impl Iterator<Item = SpanId> + '_ {
        let mut prev: Option<SpanId> = None;
        self.span_rects.iter().filter_map(move |(span, _)| {
            if prev == Some(*span) {
                None
            } else {
                prev = Some(*span);
                Some(*span)
            }
        })
    }

    /// Returns all entries whose query bounding box intersects `rect`.
    pub fn query_rect(&self, rect: Rect) -> Result<Vec<&SpatialEntry>, SpatialError> {
        rect.validate()?;
        let envelope =
            AABB::from_corners([rect.min_x(), rect.min_y()], [rect.max_x(), rect.max_y()]);
        Ok(self
            .tree
            .locate_in_envelope_intersecting(envelope)
            .filter_map(|te| self.entries.get(te.entry_index as usize))
            .collect())
    }

    /// Finds the best entry containing `point`, or the nearest entry within `search_radius_pt`.
    ///
    /// Returns `Ok(None)` when the page is empty or no entry falls within `search_radius_pt`.
    pub fn query_point(
        &self,
        point: Point,
        search_radius_pt: f64,
    ) -> Result<Option<PageSpatialHit>, SpatialError> {
        point.validate()?;
        validate_non_negative_finite(search_radius_pt, "query_point.search_radius_pt")?;

        if self.entries.is_empty() {
            return Ok(None);
        }

        let query = [point.x, point.y];

        // 1. Exact containment pass with deterministic priority/area/depth tie-breaking.
        let mut best_exact: Option<&SpatialEntry> = None;
        for te in self.tree.locate_all_at_point(query) {
            let Some(entry) = self.entries.get(te.entry_index as usize) else {
                continue;
            };
            best_exact = Some(match best_exact {
                None => entry,
                Some(prev) => {
                    if compare_entry_preference(entry, prev) == Ordering::Less {
                        entry
                    } else {
                        prev
                    }
                }
            });
        }

        if let Some(entry) = best_exact {
            return Ok(Some(PageSpatialHit {
                entry: *entry,
                confidence: MatchConfidence::Exact,
            }));
        }

        // 2. Whitespace / margin nearest-neighbor pass within `search_radius_pt`.
        if search_radius_pt == 0.0 {
            return Ok(None);
        }

        let max_dist_2 = search_radius_pt * search_radius_pt;
        let mut iter = self.tree.nearest_neighbor_iter_with_distance_2(query);
        let Some((first_te, first_dist_2)) = iter.next() else {
            return Ok(None);
        };
        if first_dist_2 > max_dist_2 {
            return Ok(None);
        }
        let Some(mut best_nearest) = self.entries.get(first_te.entry_index as usize) else {
            return Ok(None);
        };

        let tie_limit = first_dist_2 + NEAREST_TIE_EPSILON;
        for (candidate_te, dist_2) in iter {
            if dist_2 > tie_limit || dist_2 > max_dist_2 {
                break;
            }
            let Some(candidate) = self.entries.get(candidate_te.entry_index as usize) else {
                continue;
            };
            if compare_entry_preference(candidate, best_nearest) == Ordering::Less {
                best_nearest = candidate;
            }
        }

        Ok(Some(PageSpatialHit {
            entry: *best_nearest,
            confidence: MatchConfidence::Nearest,
        }))
    }
}

#[inline]
fn apply_transform_rect(transform: &Transform2D, rect: Rect) -> Rect {
    if transform.is_identity() {
        rect
    } else {
        transform.transform_rect(rect)
    }
}

fn push_spatial_entry(
    entry: SpatialEntry,
    entries: &mut Vec<SpatialEntry>,
    tree_entries: &mut Vec<TreeEntry>,
    span_rects: &mut Vec<(SpanId, Rect)>,
) -> Result<(), SpatialError> {
    let entry_index = u32::try_from(entries.len()).map_err(|_| SpatialError::InvalidGeometry {
        context: "PageSpatialIndex",
        reason: "page entry count exceeds u32::MAX",
    })?;
    let q = entry.query_bbox;
    let aabb = AABB::from_bounds([q.min_x(), q.min_y()], [q.max_x(), q.max_y()]);
    if !entry.span.is_detached() {
        span_rects.push((entry.span, entry.bbox));
    }
    entries.push(entry);
    tree_entries.push(TreeEntry { aabb, entry_index });
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn collect_item_entries(
    item: &SceneItem,
    cum_transform: Transform2D,
    parent_local_clip: Option<Rect>,
    active_page_clip: Option<Rect>,
    depth: usize,
    options: IndexOptions,
    entries: &mut Vec<SpatialEntry>,
    tree_entries: &mut Vec<TreeEntry>,
    span_rects: &mut Vec<(SpanId, Rect)>,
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

    let depth_u16 = u16::try_from(depth).map_err(|_| SpatialError::NestingTooDeep {
        max_depth: MAX_GROUP_DEPTH,
    })?;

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
                    let transformed_clip = apply_transform_rect(&child_transform, local_clip);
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

            if !group.children.is_empty() && should_index(item, options) {
                let page_bbox = apply_transform_rect(&cum_transform, effective_local_bbox);
                page_bbox.validate()?;
                if let Some(clipped_page_bbox) = clip_to_opt(page_bbox, active_page_clip) {
                    let query_bbox = expand_degenerate_rect(clipped_page_bbox, 0.0)?;
                    push_spatial_entry(
                        SpatialEntry {
                            bbox: clipped_page_bbox,
                            query_bbox,
                            span: item.span,
                            item_id: item.id,
                            depth: depth_u16,
                            kind_priority: PRIORITY_GROUP,
                        },
                        entries,
                        tree_entries,
                        span_rects,
                    )?;
                }
            }

            for child in &group.children {
                collect_item_entries(
                    child,
                    child_transform,
                    group_local_clip,
                    child_page_clip,
                    depth + 1,
                    options,
                    entries,
                    tree_entries,
                    span_rects,
                )?;
            }
            Ok(())
        }
        SceneKind::GlyphRun(_) | SceneKind::Path(_) | SceneKind::Image(_) => {
            if !should_index(item, options) {
                return Ok(());
            }

            let page_bbox = apply_transform_rect(&cum_transform, effective_local_bbox);
            page_bbox.validate()?;
            let Some(clipped_page_bbox) = clip_to_opt(page_bbox, active_page_clip) else {
                return Ok(());
            };

            let (kind_priority, stroke_half) = match &item.kind {
                SceneKind::GlyphRun(_) => (PRIORITY_GLYPH_RUN, 0.0),
                SceneKind::Path(path) => {
                    let half = path
                        .stroke
                        .as_ref()
                        .map_or(0.0, |s| 0.5 * s.width * transform_max_scale(&cum_transform));
                    (PRIORITY_PATH, half)
                }
                SceneKind::Image(_) => (PRIORITY_IMAGE, 0.0),
                SceneKind::LinkAnnotation(_) | SceneKind::Group(_) => (PRIORITY_GROUP, 0.0),
            };

            let query_bbox = expand_degenerate_rect(clipped_page_bbox, stroke_half)?;
            push_spatial_entry(
                SpatialEntry {
                    bbox: clipped_page_bbox,
                    query_bbox,
                    span: item.span,
                    item_id: item.id,
                    depth: depth_u16,
                    kind_priority,
                },
                entries,
                tree_entries,
                span_rects,
            )
        }
    }
}

#[inline]
pub(crate) fn should_index(item: &SceneItem, options: IndexOptions) -> bool {
    if !item.span.is_detached() {
        return true;
    }
    options.include_detached_tagged
        && matches!(&item.struct_tag, Some(tag) if *tag != StructTag::Artifact)
}

#[inline]
pub(crate) fn clip_to_opt(rect: Rect, clip: Option<Rect>) -> Option<Rect> {
    match clip {
        Some(c) => rect.intersection(&c),
        None => Some(rect),
    }
}

#[inline]
pub(crate) fn transform_max_scale(t: &Transform2D) -> f64 {
    let sx = (t.a() * t.a() + t.b() * t.b()).sqrt();
    let sy = (t.c() * t.c() + t.d() * t.d()).sqrt();
    sx.max(sy)
}

pub(crate) fn expand_degenerate_rect(rect: Rect, stroke_half: f64) -> Result<Rect, SpatialError> {
    let pad = stroke_half.max(DEGENERATE_RECT_EPSILON);
    let dx = if rect.width <= 0.0 { pad } else { 0.0 };
    let dy = if rect.height <= 0.0 { pad } else { 0.0 };
    if dx == 0.0 && dy == 0.0 {
        Ok(rect)
    } else {
        Ok(rect.inflate_xy(dx, dy)?)
    }
}

pub(crate) fn validate_non_negative_finite(
    value: f64,
    context: &'static str,
) -> Result<(), SpatialError> {
    if !value.is_finite() || value < 0.0 {
        return Err(SpatialError::InvalidGeometry {
            context,
            reason: "value must be finite and non-negative",
        });
    }
    Ok(())
}

/// Deterministic ordering returning `Ordering::Less` when `a` is preferred over `b`.
///
/// Order: higher `kind_priority`, then smaller `bbox.area()`, then deeper `depth`, then smaller
/// `item_id`, then smaller `span`.
fn compare_entry_preference(a: &SpatialEntry, b: &SpatialEntry) -> Ordering {
    b.kind_priority
        .cmp(&a.kind_priority)
        .then_with(|| a.bbox.area().total_cmp(&b.bbox.area()))
        .then_with(|| b.depth.cmp(&a.depth))
        .then_with(|| a.item_id.cmp(&b.item_id))
        .then_with(|| a.span.cmp(&b.span))
}

pub(crate) fn cmp_rect_order(a: &Rect, b: &Rect) -> Ordering {
    a.y.total_cmp(&b.y)
        .then_with(|| a.x.total_cmp(&b.x))
        .then_with(|| a.width.total_cmp(&b.width))
        .then_with(|| a.height.total_cmp(&b.height))
}
