use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::error::SceneError;
use crate::geometry::Rect;
use crate::hash::{compute_item_hashes, rects_quantized_eq};
use crate::properties::DocumentProperties;
use crate::resource::{FontId, ImageId, ResourceRegistry};
use crate::scene::{ItemId, PageScene, SceneHash, SceneItem, SceneKind};

/// Maximum `old_mid.len() * new_mid.len()` table size for exact DP page LCS alignment.
const MAX_LCS_CELLS: usize = 1_000_000;

/// Complete document scene graph bundling shared resources and ordered pages.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DocumentScene {
    /// Registry of fonts and images referenced across `pages`.
    pub resources: ResourceRegistry,
    /// Ordered pages (`page.page_index == index`).
    pub pages: Vec<PageScene>,
    /// Bookmarks, title, page labels and named destinations. A [`DocumentDiff`] does not cover
    /// them.
    #[serde(default)]
    pub properties: DocumentProperties,
}

impl DocumentScene {
    /// Creates an empty [`DocumentScene`] with zero pages and an empty [`ResourceRegistry`].
    #[must_use]
    pub fn empty() -> Self {
        Self::default()
    }

    /// Constructs a validated [`DocumentScene`], checking resource metadata, page geometry,
    /// item resource references, and contiguous `0..pages.len()` page ordering. Its
    /// [`Self::properties`] are empty.
    pub fn new(pages: Vec<PageScene>, resources: ResourceRegistry) -> Result<Self, SceneError> {
        resources.validate()?;
        for (idx, page) in pages.iter().enumerate() {
            let expected = u32::try_from(idx).map_err(|_| SceneError::InvalidPageOrder {
                expected: u32::MAX,
                found: page.page_index,
            })?;
            if page.page_index != expected {
                return Err(SceneError::InvalidPageOrder {
                    expected,
                    found: page.page_index,
                });
            }
            page.validate(&resources)?;
        }
        Ok(Self {
            resources,
            pages,
            properties: DocumentProperties::default(),
        })
    }

    /// Returns the page at 0-based `page_index`, if present.
    #[must_use]
    pub fn page(&self, page_index: u32) -> Option<&PageScene> {
        self.pages.get(page_index as usize)
    }

    /// Returns the total number of pages in this document.
    #[must_use]
    pub fn page_count(&self) -> usize {
        self.pages.len()
    }
}

/// Item that retained its [`ItemId`] across a page update while changing bounding box.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct MovedItem {
    /// Identifier of the moved item.
    pub id: ItemId,
    /// Bounding box on the old page.
    pub old_bbox: Rect,
    /// Bounding box on the new page.
    pub new_bbox: Rect,
}

/// Fine-grained change summary for a single modified page pair.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PageModification {
    /// 0-based page index in the new [`DocumentScene`].
    pub page_index: u32,
    /// 0-based page index in the old [`DocumentScene`].
    pub old_page_index: u32,
    /// `true` if the page's `visual_hash` changed (requiring re-rasterization).
    pub visual_changed: bool,
    /// `true` if the page's `pdf_hash` changed (requiring an incremental PDF update).
    pub pdf_changed: bool,
    /// Top-level items present only in the new page.
    pub added_items: Vec<ItemId>,
    /// Top-level items present only in the old page.
    pub removed_items: Vec<ItemId>,
    /// Top-level items whose quantized bounding boxes changed.
    pub moved_items: Vec<MovedItem>,
    /// Top-level items with unchanged bounding boxes whose visual or PDF hash changed.
    pub modified_items: Vec<ItemId>,
}

/// Structural and per-item diff between an old and a new [`DocumentScene`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DocumentDiff {
    /// Sorted 0-based indices (in `new`) of pages identical to their aligned `old` page.
    pub unchanged_pages: Vec<u32>,
    /// Modified page pairs sorted by `page_index` (in `new`).
    pub modified_pages: Vec<PageModification>,
    /// Sorted 0-based indices (in `new`) of newly inserted pages.
    pub inserted_pages: Vec<u32>,
    /// Sorted 0-based indices (in `old`) of removed pages.
    pub removed_pages: Vec<u32>,
    /// Sorted font handles newly introduced or updated with a different `ContentHash`.
    pub new_fonts: Vec<FontId>,
    /// Sorted image handles newly introduced or updated with a different `ContentHash`.
    pub new_images: Vec<ImageId>,
}

impl DocumentDiff {
    /// Returns `true` if there are no page modifications, insertions, removals, or new resources.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.modified_pages.is_empty()
            && self.inserted_pages.is_empty()
            && self.removed_pages.is_empty()
            && self.new_fonts.is_empty()
            && self.new_images.is_empty()
    }

    /// Returns `true` if any page changed visually or pages were inserted or removed.
    #[must_use]
    pub fn has_visual_changes(&self) -> bool {
        !self.inserted_pages.is_empty()
            || !self.removed_pages.is_empty()
            || self.modified_pages.iter().any(|m| m.visual_changed)
    }

    /// Returns `true` if any PDF-visible content, structure, link, or resource changed.
    #[must_use]
    pub fn has_pdf_changes(&self) -> bool {
        !self.is_empty()
    }
}

type PageMatchKey = (SceneHash, SceneHash);

/// Computes a minimal structural and per-item [`DocumentDiff`] between `old` and `new`.
#[must_use]
pub fn diff_documents(old: &DocumentScene, new: &DocumentScene) -> DocumentDiff {
    let old_pages: Vec<&PageScene> = old.pages.iter().collect();
    let new_pages: Vec<&PageScene> = new.pages.iter().collect();
    diff_page_lists(&old_pages, &old.resources, &new_pages, &new.resources)
}

/// Same as [`diff_documents`] for pages that are borrowed from different owners, so a caller can
/// compare revisions without assembling (and deep-copying) a second [`DocumentScene`].
#[must_use]
pub fn diff_page_lists(
    old: &[&PageScene],
    old_resources: &ResourceRegistry,
    new: &[&PageScene],
    new_resources: &ResourceRegistry,
) -> DocumentDiff {
    let old_keys: Vec<PageMatchKey> = old.iter().map(|p| (p.pdf_hash, p.visual_hash)).collect();
    let new_keys: Vec<PageMatchKey> = new.iter().map(|p| (p.pdf_hash, p.visual_hash)).collect();

    let mut unchanged_pages = Vec::new();
    let mut modified_pages = Vec::new();
    let mut inserted_pages = Vec::new();
    let mut removed_pages = Vec::new();

    let min_len = old_keys.len().min(new_keys.len());
    let mut prefix = 0usize;
    while prefix < min_len && old_keys[prefix] == new_keys[prefix] {
        unchanged_pages.push(prefix as u32);
        prefix += 1;
    }

    let mut suffix = 0usize;
    while suffix < (min_len - prefix)
        && old_keys[old_keys.len() - 1 - suffix] == new_keys[new_keys.len() - 1 - suffix]
    {
        let new_idx = new_keys.len() - 1 - suffix;
        unchanged_pages.push(new_idx as u32);
        suffix += 1;
    }

    let old_mid_end = old_keys.len() - suffix;
    let new_mid_end = new_keys.len() - suffix;
    let old_mid = &old_keys[prefix..old_mid_end];
    let new_mid = &new_keys[prefix..new_mid_end];

    let anchors = if !old_mid.is_empty() && !new_mid.is_empty() {
        if old_mid.len().saturating_mul(new_mid.len()) <= MAX_LCS_CELLS {
            lcs_dp(old_mid, new_mid)
        } else {
            lcs_unique_anchors(old_mid, new_mid)
        }
    } else {
        Vec::new()
    };

    let mut old_cursor = prefix;
    let mut new_cursor = prefix;

    for (oi_rel, ni_rel) in anchors {
        let oi = prefix + oi_rel;
        let ni = prefix + ni_rel;
        emit_gap(
            (old, old_resources),
            (new, new_resources),
            old_cursor..oi,
            new_cursor..ni,
            &mut modified_pages,
            &mut inserted_pages,
            &mut removed_pages,
        );
        unchanged_pages.push(ni as u32);
        old_cursor = oi + 1;
        new_cursor = ni + 1;
    }

    emit_gap(
        (old, old_resources),
        (new, new_resources),
        old_cursor..old_mid_end,
        new_cursor..new_mid_end,
        &mut modified_pages,
        &mut inserted_pages,
        &mut removed_pages,
    );

    unchanged_pages.sort_unstable();
    inserted_pages.sort_unstable();
    removed_pages.sort_unstable();
    modified_pages.sort_by_key(|m| m.page_index);

    // Unchanged pages refer to the same resources as before, all of which are registered.
    let changed_old = modified_pages
        .iter()
        .map(|m| m.old_page_index)
        .chain(removed_pages.iter().copied())
        .filter_map(|index| old.get(index as usize).copied());
    let changed_new = modified_pages
        .iter()
        .map(|m| m.page_index)
        .chain(inserted_pages.iter().copied())
        .filter_map(|index| new.get(index as usize).copied());
    let (new_fonts, new_images) =
        diff_resources((changed_old, old_resources), (changed_new, new_resources));

    DocumentDiff {
        unchanged_pages,
        modified_pages,
        inserted_pages,
        removed_pages,
        new_fonts,
        new_images,
    }
}

fn emit_gap(
    (old, old_resources): (&[&PageScene], &ResourceRegistry),
    (new, new_resources): (&[&PageScene], &ResourceRegistry),
    old_range: std::ops::Range<usize>,
    new_range: std::ops::Range<usize>,
    modified_pages: &mut Vec<PageModification>,
    inserted_pages: &mut Vec<u32>,
    removed_pages: &mut Vec<u32>,
) {
    let old_len = old_range.end - old_range.start;
    let new_len = new_range.end - new_range.start;
    let paired = old_len.min(new_len);

    for offset in 0..paired {
        let oi = old_range.start + offset;
        let ni = new_range.start + offset;
        modified_pages.push(diff_page_items(
            old[oi],
            old_resources,
            new[ni],
            new_resources,
            oi as u32,
            ni as u32,
        ));
    }

    for oi in (old_range.start + paired)..old_range.end {
        removed_pages.push(oi as u32);
    }
    for ni in (new_range.start + paired)..new_range.end {
        inserted_pages.push(ni as u32);
    }
}

/// Exact bottom-up LCS returning matching `(old_idx, new_idx)` pairs in ascending order.
fn lcs_dp(old_mid: &[PageMatchKey], new_mid: &[PageMatchKey]) -> Vec<(usize, usize)> {
    let m = old_mid.len();
    let n = new_mid.len();
    let cols = n + 1;
    let mut dp = vec![0u32; (m + 1) * cols];

    for i in (0..m).rev() {
        for j in (0..n).rev() {
            let val = if old_mid[i] == new_mid[j] {
                dp[(i + 1) * cols + (j + 1)] + 1
            } else {
                dp[(i + 1) * cols + j].max(dp[i * cols + (j + 1)])
            };
            dp[i * cols + j] = val;
        }
    }

    let mut pairs = Vec::with_capacity(dp[0] as usize);
    let mut i = 0usize;
    let mut j = 0usize;
    while i < m && j < n {
        if old_mid[i] == new_mid[j] {
            pairs.push((i, j));
            i += 1;
            j += 1;
        } else if dp[(i + 1) * cols + j] >= dp[i * cols + (j + 1)] {
            i += 1;
        } else {
            j += 1;
        }
    }
    pairs
}

/// Patience/LIS fallback for very large middle slices (`m * n > MAX_LCS_CELLS`).
fn lcs_unique_anchors(old_mid: &[PageMatchKey], new_mid: &[PageMatchKey]) -> Vec<(usize, usize)> {
    let mut old_counts: BTreeMap<PageMatchKey, (usize, usize)> = BTreeMap::new();
    for (idx, &key) in old_mid.iter().enumerate() {
        old_counts
            .entry(key)
            .and_modify(|(count, _)| *count += 1)
            .or_insert((1, idx));
    }

    let mut new_counts: BTreeMap<PageMatchKey, (usize, usize)> = BTreeMap::new();
    for (idx, &key) in new_mid.iter().enumerate() {
        new_counts
            .entry(key)
            .and_modify(|(count, _)| *count += 1)
            .or_insert((1, idx));
    }

    let mut matches: Vec<(usize, usize)> = Vec::new();
    for (key, (old_count, old_idx)) in old_counts {
        if old_count == 1
            && let Some(&(1, new_idx)) = new_counts.get(&key)
        {
            matches.push((old_idx, new_idx));
        }
    }
    matches.sort_by_key(|&(old_idx, _)| old_idx);

    if matches.is_empty() {
        return Vec::new();
    }

    // Standard O(k log k) LIS over `new_idx`.
    let mut tails: Vec<usize> = Vec::new();
    let mut tail_indices: Vec<usize> = Vec::new();
    let mut prev: Vec<Option<usize>> = vec![None; matches.len()];

    for (pos, &(_, new_idx)) in matches.iter().enumerate() {
        let idx = tails.partition_point(|&x| x < new_idx);
        if idx == tails.len() {
            tails.push(new_idx);
            tail_indices.push(pos);
        } else {
            tails[idx] = new_idx;
            tail_indices[idx] = pos;
        }
        if idx > 0 {
            prev[pos] = Some(tail_indices[idx - 1]);
        }
    }

    let mut lis = Vec::with_capacity(tail_indices.len());
    let mut cur = tail_indices.last().copied();
    while let Some(pos) = cur {
        lis.push(matches[pos]);
        cur = prev[pos];
    }
    lis.reverse();
    lis
}

fn diff_page_items(
    old_page: &PageScene,
    old_resources: &ResourceRegistry,
    new_page: &PageScene,
    new_resources: &ResourceRegistry,
    old_page_index: u32,
    page_index: u32,
) -> PageModification {
    let visual_changed = old_page.visual_hash != new_page.visual_hash;
    let pdf_changed = old_page.pdf_hash != new_page.pdf_hash;

    let old_map = index_items(&old_page.items);
    let new_map = index_items(&new_page.items);

    let mut added_items = Vec::new();
    let mut removed_items = Vec::new();
    let mut moved_items = Vec::new();
    let mut modified_items = Vec::new();

    for (&key, &old_item) in &old_map {
        match new_map.get(&key) {
            None => removed_items.push(key.0),
            Some(&new_item) => {
                if !rects_quantized_eq(&old_item.bbox, &new_item.bbox) {
                    moved_items.push(MovedItem {
                        id: key.0,
                        old_bbox: old_item.bbox,
                        new_bbox: new_item.bbox,
                    });
                } else {
                    let old_hashes = compute_item_hashes(old_item, old_resources).ok();
                    let new_hashes = compute_item_hashes(new_item, new_resources).ok();
                    let changed = match (old_hashes, new_hashes) {
                        (Some(a), Some(b)) => a != b,
                        _ => old_item != new_item,
                    };
                    if changed {
                        modified_items.push(key.0);
                    }
                }
            }
        }
    }

    for &key in new_map.keys() {
        if !old_map.contains_key(&key) {
            added_items.push(key.0);
        }
    }

    PageModification {
        page_index,
        old_page_index,
        visual_changed,
        pdf_changed,
        added_items,
        removed_items,
        moved_items,
        modified_items,
    }
}

fn index_items(items: &[SceneItem]) -> BTreeMap<(ItemId, u32), &SceneItem> {
    let mut counts: BTreeMap<ItemId, u32> = BTreeMap::new();
    let mut indexed = BTreeMap::new();
    for item in items {
        let occ = counts.entry(item.id).or_insert(0);
        indexed.insert((item.id, *occ), item);
        *occ = occ.saturating_add(1);
    }
    indexed
}

fn diff_resources<'a>(
    (old, old_resources): (impl Iterator<Item = &'a PageScene>, &ResourceRegistry),
    (new, new_resources): (impl Iterator<Item = &'a PageScene>, &ResourceRegistry),
) -> (Vec<FontId>, Vec<ImageId>) {
    let (old_fonts, old_images) = collect_doc_resource_ids(old, old_resources);
    let (new_all_fonts, new_all_images) = collect_doc_resource_ids(new, new_resources);

    let mut new_fonts = Vec::new();
    for font_id in new_all_fonts {
        let is_new_or_changed = if !old_fonts.contains(&font_id) {
            true
        } else {
            let old_hash = old_resources.font(font_id).map(|f| f.content_hash);
            let new_hash = new_resources.font(font_id).map(|f| f.content_hash);
            old_hash != new_hash
        };
        if is_new_or_changed {
            new_fonts.push(font_id);
        }
    }

    let mut new_images = Vec::new();
    for image_id in new_all_images {
        let is_new_or_changed = if !old_images.contains(&image_id) {
            true
        } else {
            let old_hash = old_resources.image(image_id).map(|i| i.content_hash);
            let new_hash = new_resources.image(image_id).map(|i| i.content_hash);
            old_hash != new_hash
        };
        if is_new_or_changed {
            new_images.push(image_id);
        }
    }

    (new_fonts, new_images)
}

fn collect_doc_resource_ids<'a>(
    pages: impl Iterator<Item = &'a PageScene>,
    resources: &ResourceRegistry,
) -> (BTreeSet<FontId>, BTreeSet<ImageId>) {
    let mut fonts: BTreeSet<FontId> = resources.font_ids().collect();
    let mut images: BTreeSet<ImageId> = resources.image_ids().collect();
    for page in pages {
        collect_item_resource_ids(&page.items, &mut fonts, &mut images);
    }
    (fonts, images)
}

fn collect_item_resource_ids(
    items: &[SceneItem],
    fonts: &mut BTreeSet<FontId>,
    images: &mut BTreeSet<ImageId>,
) {
    for item in items {
        match &item.kind {
            SceneKind::GlyphRun(run) => {
                fonts.insert(run.font);
            }
            SceneKind::Image(image) => {
                images.insert(image.image_id);
            }
            SceneKind::Group(group) => {
                collect_item_resource_ids(&group.children, fonts, images);
            }
            SceneKind::Path(_) | SceneKind::LinkAnnotation(_) => {}
        }
    }
}
