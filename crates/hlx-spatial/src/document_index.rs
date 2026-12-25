use std::collections::{BTreeMap, HashMap};
use std::ops::Bound;

use hlx_scene::{PageScene, Point, Rect};
use hlx_span::{ByteRange, FileId, LineIndex, SourceLocation, SpanId, SpanTable};
use serde::{Deserialize, Serialize};

use crate::error::SpatialError;
use crate::page_index::{
    IndexOptions, MatchConfidence, PageSpatialIndex, cmp_rect_order, validate_non_negative_finite,
};

/// Default vertical tolerance in points when coalescing same-line highlight rectangles.
pub const DEFAULT_LINE_Y_TOLERANCE_PT: f64 = 2.0;

/// Default maximum horizontal gap in points when coalescing adjacent same-line rectangles.
pub const DEFAULT_MAX_HORIZONTAL_GAP_PT: f64 = 4.0;

/// Resolved PDF coordinate returned by forward synchronization queries.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PdfLocation {
    /// 0-based page index containing `rect`.
    pub page_index: u32,
    /// Bounding rectangle in page-space points (`pt`, top-left Y-down).
    pub rect: Rect,
    /// Confidence indicating exact match vs. enclosing ancestor or sibling fallback.
    pub confidence: MatchConfidence,
}

/// Resolved LaTeX source location returned by backward synchronization queries.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SourceHit {
    /// Matched syntax span identifier.
    pub span: SpanId,
    /// Full resolved source coordinate (`file_id`, `line`, `col_utf8`, `col_utf16`, `byte_offset`).
    pub location: SourceLocation,
    /// Bounding box of the matched visual item in page-space points (`pt`, top-left Y-down).
    pub pdf_rect: Rect,
    /// Confidence indicating exact containment vs. nearest-neighbor whitespace fallback.
    pub confidence: MatchConfidence,
}

/// Options controlling forward synchronization output formatting.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ForwardLookupOptions {
    /// When `true`, merge adjacent rects on the same visual line into highlight bands.
    pub coalesce_same_line: bool,
    /// Maximum vertical baseline/top delta in points for two rects to count as the same line.
    pub line_y_tolerance_pt: f64,
    /// Maximum horizontal gap in points between adjacent rects to merge into one band.
    pub max_horizontal_gap_pt: f64,
}

impl Default for ForwardLookupOptions {
    fn default() -> Self {
        Self {
            coalesce_same_line: false,
            line_y_tolerance_pt: DEFAULT_LINE_Y_TOLERANCE_PT,
            max_horizontal_gap_pt: DEFAULT_MAX_HORIZONTAL_GAP_PT,
        }
    }
}

impl ForwardLookupOptions {
    /// Returns options with same-line rectangle coalescing enabled using default tolerances.
    #[must_use]
    pub const fn coalesced() -> Self {
        Self {
            coalesce_same_line: true,
            line_y_tolerance_pt: DEFAULT_LINE_Y_TOLERANCE_PT,
            max_horizontal_gap_pt: DEFAULT_MAX_HORIZONTAL_GAP_PT,
        }
    }
}

/// Provides access to per-file [`SpanTable`] and [`LineIndex`] snapshots for location resolution.
pub trait SourceResolver {
    /// Returns the [`SpanTable`] for `file_id`, if loaded.
    fn span_table(&self, file_id: FileId) -> Option<&SpanTable>;

    /// Returns the [`LineIndex`] for `file_id`, if loaded.
    fn line_index(&self, file_id: FileId) -> Option<&LineIndex>;
}

impl<T: SourceResolver + ?Sized> SourceResolver for &T {
    fn span_table(&self, file_id: FileId) -> Option<&SpanTable> {
        (**self).span_table(file_id)
    }

    fn line_index(&self, file_id: FileId) -> Option<&LineIndex> {
        (**self).line_index(file_id)
    }
}

impl SourceResolver for (&SpanTable, &LineIndex) {
    fn span_table(&self, file_id: FileId) -> Option<&SpanTable> {
        if self.0.file_id() == file_id {
            Some(self.0)
        } else {
            None
        }
    }

    fn line_index(&self, file_id: FileId) -> Option<&LineIndex> {
        if self.0.file_id() == file_id {
            Some(self.1)
        } else {
            None
        }
    }
}

impl SourceResolver for BTreeMap<FileId, (SpanTable, LineIndex)> {
    fn span_table(&self, file_id: FileId) -> Option<&SpanTable> {
        self.get(&file_id).map(|(table, _)| table)
    }

    fn line_index(&self, file_id: FileId) -> Option<&LineIndex> {
        self.get(&file_id).map(|(_, index)| index)
    }
}

impl SourceResolver for HashMap<FileId, (SpanTable, LineIndex)> {
    fn span_table(&self, file_id: FileId) -> Option<&SpanTable> {
        self.get(&file_id).map(|(table, _)| table)
    }

    fn line_index(&self, file_id: FileId) -> Option<&LineIndex> {
        self.get(&file_id).map(|(_, index)| index)
    }
}

impl SourceResolver for (&BTreeMap<FileId, SpanTable>, &BTreeMap<FileId, LineIndex>) {
    fn span_table(&self, file_id: FileId) -> Option<&SpanTable> {
        self.0.get(&file_id)
    }

    fn line_index(&self, file_id: FileId) -> Option<&LineIndex> {
        self.1.get(&file_id)
    }
}

impl SourceResolver for (&HashMap<FileId, SpanTable>, &HashMap<FileId, LineIndex>) {
    fn span_table(&self, file_id: FileId) -> Option<&SpanTable> {
        self.0.get(&file_id)
    }

    fn line_index(&self, file_id: FileId) -> Option<&LineIndex> {
        self.1.get(&file_id)
    }
}

/// Document-wide spatial index maintaining one [`PageSpatialIndex`] per page and a global
/// ordered `SpanId -> pages` reverse map.
#[derive(Debug, Clone, Default)]
pub struct DocumentSpatialIndex {
    pages: Vec<PageSpatialIndex>,
    span_to_pages: BTreeMap<SpanId, Vec<u32>>,
}

impl DocumentSpatialIndex {
    /// Creates an empty [`DocumentSpatialIndex`] with zero pages.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Builds a [`DocumentSpatialIndex`] from a slice of [`PageScene`]s using default options.
    pub fn from_pages(pages: &[PageScene]) -> Result<Self, SpatialError> {
        let mut index = Self::new();
        for page in pages {
            index.update_page(page)?;
        }
        Ok(index)
    }

    /// Returns the number of indexed pages.
    #[must_use]
    pub fn page_count(&self) -> usize {
        self.pages.len()
    }

    /// Returns `true` if there are no indexed pages.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.pages.is_empty()
    }

    /// Returns the [`PageSpatialIndex`] for `page_index`, if present.
    #[must_use]
    pub fn page(&self, page_index: u32) -> Option<&PageSpatialIndex> {
        self.pages.get(page_index as usize)
    }

    /// Returns the sorted slice of 0-based page indices containing visual items for `span`.
    #[must_use]
    pub fn pages_for_span(&self, span: SpanId) -> &[u32] {
        self.span_to_pages
            .get(&span)
            .map_or(&[], |pages| pages.as_slice())
    }

    /// Rebuilds only `page_scene.page_index`'s spatial index and updates only that page's entries
    /// in the global `span_to_pages` map.
    ///
    /// If `page_scene.page_index` exceeds the current page count, intermediate indices are padded
    /// with empty [`PageSpatialIndex`] entries.
    pub fn update_page(&mut self, page_scene: &PageScene) -> Result<(), SpatialError> {
        self.update_page_with_options(page_scene, IndexOptions::default())
    }

    /// Rebuilds only `page_scene.page_index`'s spatial index using explicit [`IndexOptions`].
    pub fn update_page_with_options(
        &mut self,
        page_scene: &PageScene,
        options: IndexOptions,
    ) -> Result<(), SpatialError> {
        let page_index = page_scene.page_index;
        let idx = page_index as usize;
        // Build before mutating self so errors leave the existing index intact.
        let new_page = PageSpatialIndex::from_page_at_index(page_index, page_scene, options)?;

        if idx < self.pages.len() {
            self.remove_span_mappings_for_page(idx);
            self.pages[idx] = new_page;
        } else {
            while self.pages.len() < idx {
                let pad_index = self.pages.len() as u32;
                self.pages.push(PageSpatialIndex::empty(pad_index));
            }
            self.pages.push(new_page);
        }

        self.add_span_mappings_for_page(idx);
        Ok(())
    }

    /// Inserts `page_scene` at `page_index`, shifting subsequent page indices up by 1.
    pub fn insert_page(
        &mut self,
        page_index: u32,
        page_scene: &PageScene,
    ) -> Result<(), SpatialError> {
        self.insert_page_with_options(page_index, page_scene, IndexOptions::default())
    }

    /// Inserts `page_scene` at `page_index` using explicit [`IndexOptions`].
    pub fn insert_page_with_options(
        &mut self,
        page_index: u32,
        page_scene: &PageScene,
        options: IndexOptions,
    ) -> Result<(), SpatialError> {
        let idx = page_index as usize;
        if idx > self.pages.len() {
            return Err(SpatialError::PageIndexOutOfBounds {
                page_index,
                page_count: self.pages.len(),
            });
        }

        let new_page = PageSpatialIndex::from_page_at_index(page_index, page_scene, options)?;

        for page in &mut self.pages[idx..] {
            page.set_page_index(page.page_index().saturating_add(1));
        }
        for page_list in self.span_to_pages.values_mut() {
            for p in page_list.iter_mut() {
                if *p >= page_index {
                    *p = p.saturating_add(1);
                }
            }
        }

        self.pages.insert(idx, new_page);
        self.add_span_mappings_for_page(idx);
        Ok(())
    }

    /// Removes the page at `page_index`, shifting subsequent page indices down by 1.
    pub fn remove_page(&mut self, page_index: u32) -> Result<PageSpatialIndex, SpatialError> {
        let idx = page_index as usize;
        if idx >= self.pages.len() {
            return Err(SpatialError::PageIndexOutOfBounds {
                page_index,
                page_count: self.pages.len(),
            });
        }

        let removed = self.pages.remove(idx);

        self.span_to_pages.retain(|_, page_list| {
            page_list.retain(|&p| p != page_index);
            for p in page_list.iter_mut() {
                if *p > page_index {
                    *p -= 1;
                }
            }
            !page_list.is_empty()
        });

        for page in &mut self.pages[idx..] {
            page.set_page_index(page.page_index().saturating_sub(1));
        }

        Ok(removed)
    }

    /// Truncates the index to `new_len` pages, removing global span mappings for dropped pages.
    pub fn truncate_pages(&mut self, new_len: usize) {
        if new_len >= self.pages.len() {
            return;
        }
        for idx in new_len..self.pages.len() {
            self.remove_span_mappings_for_page(idx);
        }
        self.pages.truncate(new_len);
    }

    /// Removes all indexed pages and span mappings.
    pub fn clear(&mut self) {
        self.pages.clear();
        self.span_to_pages.clear();
    }

    /// Directly looks up all PDF locations for a known [`SpanId`] with [`MatchConfidence::Exact`].
    #[must_use]
    pub fn lookup_span(&self, span: SpanId) -> Vec<PdfLocation> {
        self.lookup_span_with_options(span, ForwardLookupOptions::default())
    }

    /// Directly looks up all PDF locations for a known [`SpanId`] using explicit options.
    #[must_use]
    pub fn lookup_span_with_options(
        &self,
        span: SpanId,
        options: ForwardLookupOptions,
    ) -> Vec<PdfLocation> {
        self.emit_locations_for_span(span, MatchConfidence::Exact, options)
    }

    /// Performs forward sync from `(file_id, byte_offset)` to matching PDF bounding boxes.
    ///
    /// If the exact enclosing span has no visual output (e.g., a comment, whitespace, or `\label`),
    /// walks up to the nearest enclosing ancestor span, and finally falls back to the nearest
    /// preceding or following visual sibling in the same file.
    #[must_use]
    pub fn forward_lookup(
        &self,
        file_id: FileId,
        byte_offset: usize,
        sources: &impl SourceResolver,
    ) -> Vec<PdfLocation> {
        self.forward_lookup_with_options(
            file_id,
            byte_offset,
            sources,
            ForwardLookupOptions::default(),
        )
    }

    /// Performs forward sync from `(file_id, byte_offset)` using explicit [`ForwardLookupOptions`].
    #[must_use]
    pub fn forward_lookup_with_options(
        &self,
        file_id: FileId,
        byte_offset: usize,
        sources: &impl SourceResolver,
        options: ForwardLookupOptions,
    ) -> Vec<PdfLocation> {
        let Some(span_table) = sources.span_table(file_id) else {
            return Vec::new();
        };
        let (Ok(file_min), Ok(file_max)) = (
            SpanId::new(file_id, SpanId::MIN_NODE_NUMBER),
            SpanId::new(file_id, SpanId::MAX_NODE_NUMBER),
        ) else {
            return Vec::new();
        };

        if let Some(span) = span_table.enclosing_span(byte_offset) {
            if self.span_to_pages.contains_key(&span) {
                return self.emit_locations_for_span(span, MatchConfidence::Exact, options);
            }

            // Walk up enclosing ancestor chain looking for the nearest visual parent.
            let mut cursor = span_table.parent(span);
            while let Some(ancestor) = cursor {
                if self.span_to_pages.contains_key(&ancestor) {
                    return self.emit_locations_for_span(
                        ancestor,
                        MatchConfidence::Enclosing,
                        options,
                    );
                }
                cursor = span_table.parent(ancestor);
            }

            // Fall back to the nearest preceding or following visual span in the same file.
            let prev = self
                .span_to_pages
                .range(file_min..span)
                .next_back()
                .map(|(&s, _)| s);
            let next = self
                .span_to_pages
                .range((Bound::Excluded(span), Bound::Included(file_max)))
                .next()
                .map(|(&s, _)| s);

            if let Some(sibling) = pick_closer_span(prev, next, byte_offset, span_table) {
                return self.emit_locations_for_span(
                    sibling,
                    MatchConfidence::NearestSibling,
                    options,
                );
            }
            return Vec::new();
        }

        // Cursor is outside every span (e.g., top-level whitespace, comment, or EOF).
        let entries = span_table.entries();
        if entries.is_empty() {
            return Vec::new();
        }

        let pos = entries.partition_point(|entry| entry.range.start <= byte_offset);
        let prev = pos.checked_sub(1).and_then(|i| {
            let anchor = entries[i].span_id;
            self.span_to_pages
                .range(file_min..=anchor)
                .next_back()
                .map(|(&s, _)| s)
        });
        let next = entries.get(pos).and_then(|entry| {
            let anchor = entry.span_id;
            self.span_to_pages
                .range(anchor..=file_max)
                .next()
                .map(|(&s, _)| s)
        });

        match pick_closer_span(prev, next, byte_offset, span_table) {
            Some(sibling) => {
                self.emit_locations_for_span(sibling, MatchConfidence::NearestSibling, options)
            }
            None => Vec::new(),
        }
    }

    /// Convenience forward sync resolving 0-based `(line, col_utf8)` via the file's [`LineIndex`].
    pub fn forward_lookup_line_col(
        &self,
        file_id: FileId,
        line: u32,
        col_utf8: u32,
        sources: &impl SourceResolver,
    ) -> Result<Vec<PdfLocation>, SpatialError> {
        self.forward_lookup_line_col_with_options(
            file_id,
            line,
            col_utf8,
            sources,
            ForwardLookupOptions::default(),
        )
    }

    /// Convenience forward sync resolving 0-based `(line, col_utf8)` with explicit lookup options.
    pub fn forward_lookup_line_col_with_options(
        &self,
        file_id: FileId,
        line: u32,
        col_utf8: u32,
        sources: &impl SourceResolver,
        options: ForwardLookupOptions,
    ) -> Result<Vec<PdfLocation>, SpatialError> {
        let Some(line_index) = sources.line_index(file_id) else {
            return Ok(Vec::new());
        };
        let byte_offset = line_index.line_col_utf8_to_offset(line, col_utf8)?;
        Ok(self.forward_lookup_with_options(file_id, byte_offset, sources, options))
    }

    /// Convenience forward sync resolving 0-based `(line, col_utf16)` via the file's [`LineIndex`].
    pub fn forward_lookup_line_col_utf16(
        &self,
        file_id: FileId,
        line: u32,
        col_utf16: u32,
        sources: &impl SourceResolver,
        options: ForwardLookupOptions,
    ) -> Result<Vec<PdfLocation>, SpatialError> {
        let Some(line_index) = sources.line_index(file_id) else {
            return Ok(Vec::new());
        };
        let byte_offset = line_index.line_col_utf16_to_offset(line, col_utf16)?;
        Ok(self.forward_lookup_with_options(file_id, byte_offset, sources, options))
    }

    /// Performs backward sync from a page-space point to the best matching source location.
    ///
    /// Always validates `point` and `search_radius_pt` even if `page_index` is out of bounds or
    /// refers to an empty page.
    pub fn backward_lookup(
        &self,
        page_index: u32,
        point: Point,
        search_radius_pt: f64,
        sources: &impl SourceResolver,
    ) -> Result<Option<SourceHit>, SpatialError> {
        point.validate()?;
        validate_non_negative_finite(search_radius_pt, "backward_lookup.search_radius_pt")?;

        let Some(page) = self.pages.get(page_index as usize) else {
            return Ok(None);
        };
        if page.is_empty() {
            return Ok(None);
        }

        let Some(hit) = page.query_point(point, search_radius_pt)? else {
            return Ok(None);
        };
        let Some(file_id) = hit.entry.span.file_id() else {
            return Ok(None);
        };
        let (Some(span_table), Some(line_index)) =
            (sources.span_table(file_id), sources.line_index(file_id))
        else {
            return Ok(None);
        };

        let location = span_table.resolve_location(hit.entry.span, line_index)?;
        Ok(Some(SourceHit {
            span: hit.entry.span,
            location,
            pdf_rect: hit.entry.bbox,
            confidence: hit.confidence,
        }))
    }

    fn emit_locations_for_span(
        &self,
        span: SpanId,
        confidence: MatchConfidence,
        options: ForwardLookupOptions,
    ) -> Vec<PdfLocation> {
        let Some(page_indices) = self.span_to_pages.get(&span) else {
            return Vec::new();
        };

        let mut out = Vec::new();
        for &page_index in page_indices {
            let Some(page) = self.pages.get(page_index as usize) else {
                continue;
            };
            let rects = page.rects_for_span(span);
            let final_rects = if options.coalesce_same_line {
                coalesce_same_line_rects(
                    &rects,
                    options.line_y_tolerance_pt,
                    options.max_horizontal_gap_pt,
                )
            } else {
                rects
            };
            for rect in final_rects {
                out.push(PdfLocation {
                    page_index,
                    rect,
                    confidence,
                });
            }
        }
        out
    }

    fn remove_span_mappings_for_page(&mut self, idx: usize) {
        let page_index = self.pages[idx].page_index();
        let spans: Vec<SpanId> = self.pages[idx].unique_spans().collect();
        for span in spans {
            if let Some(page_list) = self.span_to_pages.get_mut(&span) {
                if let Ok(pos) = page_list.binary_search(&page_index) {
                    page_list.remove(pos);
                }
                if page_list.is_empty() {
                    self.span_to_pages.remove(&span);
                }
            }
        }
    }

    fn add_span_mappings_for_page(&mut self, idx: usize) {
        let page_index = self.pages[idx].page_index();
        let spans: Vec<SpanId> = self.pages[idx].unique_spans().collect();
        for span in spans {
            let page_list = self.span_to_pages.entry(span).or_default();
            if let Err(pos) = page_list.binary_search(&page_index) {
                page_list.insert(pos, page_index);
            }
        }
    }
}

/// Coalesces adjacent rectangles that lie on the same horizontal visual line into highlight bands.
#[must_use]
pub fn coalesce_same_line_rects(
    rects: &[Rect],
    line_y_tolerance_pt: f64,
    max_horizontal_gap_pt: f64,
) -> Vec<Rect> {
    if rects.len() <= 1 {
        return rects.to_vec();
    }

    let y_tol = if line_y_tolerance_pt.is_finite() && line_y_tolerance_pt >= 0.0 {
        line_y_tolerance_pt
    } else {
        DEFAULT_LINE_Y_TOLERANCE_PT
    };
    let x_gap = if max_horizontal_gap_pt.is_finite() && max_horizontal_gap_pt >= 0.0 {
        max_horizontal_gap_pt
    } else {
        DEFAULT_MAX_HORIZONTAL_GAP_PT
    };

    let mut sorted = rects.to_vec();
    sorted.sort_by(cmp_rect_order);

    // Partition into horizontal line bands so a far-right rect at the exact same `y` cannot
    // sit between two adjacent rects whose `y` differs slightly within `y_tol`.
    let mut bands: Vec<(f64, f64, Vec<Rect>)> = Vec::new();
    for rect in sorted {
        let cy = rect.y + rect.height * 0.5;
        if let Some((band_y, band_cy, band_rects)) = bands
            .iter_mut()
            .rev()
            .find(|(by, bcy, _)| (by - rect.y).abs() <= y_tol && (bcy - cy).abs() <= y_tol)
        {
            let count = band_rects.len() as f64;
            *band_y = (*band_y * count + rect.y) / (count + 1.0);
            *band_cy = (*band_cy * count + cy) / (count + 1.0);
            band_rects.push(rect);
        } else {
            bands.push((rect.y, cy, vec![rect]));
        }
    }

    let mut merged: Vec<Rect> = Vec::with_capacity(rects.len());
    for (_, _, mut band) in bands {
        band.sort_by(|a, b| a.x.total_cmp(&b.x).then_with(|| a.y.total_cmp(&b.y)));
        let band_start = merged.len();
        for rect in band {
            if merged.len() > band_start
                && let Some(last) = merged.last_mut()
                && rect.min_x() <= last.max_x() + x_gap
            {
                *last = last.union(&rect);
                continue;
            }
            merged.push(rect);
        }
    }

    merged.sort_by(cmp_rect_order);
    merged
}

fn pick_closer_span(
    prev: Option<SpanId>,
    next: Option<SpanId>,
    byte_offset: usize,
    span_table: &SpanTable,
) -> Option<SpanId> {
    match (prev, next) {
        (Some(p), None) => Some(p),
        (None, Some(n)) => Some(n),
        (None, None) => None,
        (Some(p), Some(n)) => {
            let dist_p = span_table
                .range(p)
                .map_or(usize::MAX, |r| distance_to_range(byte_offset, r));
            let dist_n = span_table
                .range(n)
                .map_or(usize::MAX, |r| distance_to_range(byte_offset, r));
            if dist_n < dist_p { Some(n) } else { Some(p) }
        }
    }
}

#[inline]
fn distance_to_range(offset: usize, range: ByteRange) -> usize {
    if offset < range.start {
        range.start - offset
    } else if offset >= range.end {
        offset.saturating_sub(range.end)
    } else {
        0
    }
}
