use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use hlx_scene::{Rect, Size};

use crate::error::RenderError;
use crate::geometry::{
    PixelRect, Rotation, dpi_to_zoom_bucket, pt_dim_to_px, rect_pt_to_pixel_rect, validate_rect,
};

/// Default square tile edge length in pixels (`256 x 256 px`).
pub const DEFAULT_TILE_SIZE_PX: u32 = 256;

/// Maximum configurable square tile edge length in pixels.
pub const MAX_TILE_SIZE_PX: u32 = 4096;

/// Default LRU tile cache memory budget (`128 MiB`).
pub const DEFAULT_CACHE_BUDGET_BYTES: usize = 128 * 1024 * 1024;

/// Unique key identifying a single rendered tile within the LRU [`TileCache`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TileKey {
    /// 0-based PDF page index.
    pub page_index: u32,
    /// Quantized zoom level (`0.1 DPI` per unit).
    pub zoom_bucket: u16,
    /// 0-based tile column index.
    pub tile_x: u16,
    /// 0-based tile row index.
    pub tile_y: u16,
}

/// CPU-resident RGBA8 raster tile aligned to integer page pixel coordinates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RgbaTile {
    /// Cache key for this tile.
    pub key: TileKey,
    /// X origin of this tile in page pixel coordinates.
    pub origin_x: u32,
    /// Y origin of this tile in page pixel coordinates.
    pub origin_y: u32,
    /// Tile width in pixels (`<= tile_size_px`; may be smaller on the right page edge).
    pub width: u32,
    /// Tile height in pixels (`<= tile_size_px`; may be smaller on the bottom page edge).
    pub height: u32,
    /// Per-page revision counter when this tile was rasterized.
    pub page_revision: u64,
    /// Tightly packed row-major straight RGBA8 pixels (`width * height * 4` bytes).
    pub pixels: Vec<u8>,
}

impl RgbaTile {
    /// Returns the memory size of the tile's pixel buffer in bytes.
    #[must_use]
    pub fn byte_len(&self) -> usize {
        self.pixels.len()
    }

    /// Returns this tile's integer bounding rectangle in page pixel space.
    #[must_use]
    pub const fn pixel_rect(&self) -> PixelRect {
        PixelRect::new(self.origin_x, self.origin_y, self.width, self.height)
    }
}

/// CPU-resident straight RGBA8 pixel buffer representing a full page or arbitrary clipped region.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RgbaPixmap {
    /// X origin of this pixmap in page pixel coordinates.
    pub origin_x: u32,
    /// Y origin of this pixmap in page pixel coordinates.
    pub origin_y: u32,
    /// Buffer width in pixels.
    pub width: u32,
    /// Buffer height in pixels.
    pub height: u32,
    /// Tightly packed row-major straight RGBA8 pixels (`width * height * 4` bytes).
    pub pixels: Vec<u8>,
}

impl RgbaPixmap {
    /// Constructs an empty zero-sized pixmap anchored at `(origin_x, origin_y)`.
    #[must_use]
    pub const fn empty(origin_x: u32, origin_y: u32) -> Self {
        Self {
            origin_x,
            origin_y,
            width: 0,
            height: 0,
            pixels: Vec::new(),
        }
    }

    /// Returns `true` if either dimension is zero.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.width == 0 || self.height == 0
    }

    /// Returns the pixel buffer size in bytes.
    #[must_use]
    pub fn byte_len(&self) -> usize {
        self.pixels.len()
    }

    /// Returns this pixmap's integer bounding rectangle in page pixel space.
    #[must_use]
    pub const fn pixel_rect(&self) -> PixelRect {
        PixelRect::new(self.origin_x, self.origin_y, self.width, self.height)
    }

    /// Returns the `[r, g, b, a]` pixel at local coordinate `(x, y)`, or `None` if out of bounds.
    #[must_use]
    pub fn pixel_at(&self, x: u32, y: u32) -> Option<[u8; 4]> {
        if x >= self.width || y >= self.height {
            return None;
        }
        let idx = (y as usize)
            .checked_mul(self.width as usize)?
            .checked_add(x as usize)?
            .checked_mul(4)?;
        let slice = self.pixels.get(idx..idx + 4)?;
        Some([slice[0], slice[1], slice[2], slice[3]])
    }
}

/// Grid geometry for a single PDF page partitioned into fixed-size RGBA8 tiles.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TiledPageSurface {
    /// 0-based page index.
    pub page_index: u32,
    /// Unrotated page size in PDF points (`pt`).
    pub page_size_pt: Size,
    /// Rasterization resolution in dots per inch (`DPI`).
    pub dpi: f32,
    /// Quantized zoom bucket matching `dpi`.
    pub zoom_bucket: u16,
    /// Clockwise page rotation.
    pub rotation: Rotation,
    /// Nominal edge length of each square tile in pixels.
    pub tile_size_px: u32,
    /// Full rotated page width in integer pixels.
    pub pixel_width: u32,
    /// Full rotated page height in integer pixels.
    pub pixel_height: u32,
    /// Number of tile columns covering the page.
    pub tiles_x: u16,
    /// Number of tile rows covering the page.
    pub tiles_y: u16,
}

impl TiledPageSurface {
    /// Constructs a validated tile grid descriptor for a page at `(dpi, rotation)`.
    pub fn new(
        page_index: u32,
        page_size_pt: Size,
        dpi: f32,
        rotation: Rotation,
        tile_size_px: u32,
    ) -> Result<Self, RenderError> {
        if tile_size_px == 0 || tile_size_px > MAX_TILE_SIZE_PX {
            return Err(RenderError::InvalidTileSize { tile_size_px });
        }
        page_size_pt
            .validate()
            .map_err(|_| RenderError::InvalidClipRect {
                reason: "page size must be finite and non-negative",
            })?;
        let zoom_bucket = dpi_to_zoom_bucket(dpi)?;
        let rotated = rotation.rotated_size(page_size_pt);
        let pixel_width = pt_dim_to_px(rotated.width, dpi)?;
        let pixel_height = pt_dim_to_px(rotated.height, dpi)?;

        let tiles_x_u32 = pixel_width.div_ceil(tile_size_px);
        let tiles_y_u32 = pixel_height.div_ceil(tile_size_px);
        let tiles_x = u16::try_from(tiles_x_u32).map_err(|_| RenderError::SurfaceTooLarge {
            width: pixel_width,
            height: pixel_height,
            max_dimension: u16::MAX,
        })?;
        let tiles_y = u16::try_from(tiles_y_u32).map_err(|_| RenderError::SurfaceTooLarge {
            width: pixel_width,
            height: pixel_height,
            max_dimension: u16::MAX,
        })?;

        Ok(Self {
            page_index,
            page_size_pt,
            dpi,
            zoom_bucket,
            rotation,
            tile_size_px,
            pixel_width,
            pixel_height,
            tiles_x,
            tiles_y,
        })
    }

    /// Returns the total number of tiles covering this page.
    #[must_use]
    pub const fn total_tiles(&self) -> usize {
        (self.tiles_x as usize) * (self.tiles_y as usize)
    }

    /// Builds a validated [`TileKey`] for grid coordinates `(tile_x, tile_y)`.
    pub fn tile_key(&self, tile_x: u16, tile_y: u16) -> Result<TileKey, RenderError> {
        let key = TileKey {
            page_index: self.page_index,
            zoom_bucket: self.zoom_bucket,
            tile_x,
            tile_y,
        };
        if tile_x >= self.tiles_x || tile_y >= self.tiles_y {
            return Err(RenderError::TileOutOfRange {
                key,
                tiles_x: self.tiles_x,
                tiles_y: self.tiles_y,
            });
        }
        Ok(key)
    }

    /// Returns the exact clipped integer pixel rectangle for tile `(tile_x, tile_y)`.
    pub fn tile_pixel_rect(&self, tile_x: u16, tile_y: u16) -> Result<PixelRect, RenderError> {
        let _ = self.tile_key(tile_x, tile_y)?;
        let origin_x = u32::from(tile_x) * self.tile_size_px;
        let origin_y = u32::from(tile_y) * self.tile_size_px;
        let width = self.tile_size_px.min(self.pixel_width - origin_x);
        let height = self.tile_size_px.min(self.pixel_height - origin_y);
        Ok(PixelRect::new(origin_x, origin_y, width, height))
    }

    /// Returns all [`TileKey`]s covering this page in row-major order.
    #[must_use]
    pub fn all_tile_keys(&self) -> Vec<TileKey> {
        let mut keys = Vec::with_capacity(self.total_tiles());
        for tile_y in 0..self.tiles_y {
            for tile_x in 0..self.tiles_x {
                keys.push(TileKey {
                    page_index: self.page_index,
                    zoom_bucket: self.zoom_bucket,
                    tile_x,
                    tile_y,
                });
            }
        }
        keys
    }

    /// Converts an unrotated top-left Y-down rectangle (in `pt`) into integer pixel coordinates
    /// clamped to `[0..pixel_width) x [0..pixel_height)`.
    pub fn rect_pt_to_pixel_rect(&self, rect_pt: Rect) -> Result<PixelRect, RenderError> {
        validate_rect(rect_pt)?;
        let rotated_rect = self.rotation.transform_rect(rect_pt, self.page_size_pt);
        let px = rect_pt_to_pixel_rect(rotated_rect, self.dpi)?;
        let bounds = PixelRect::new(0, 0, self.pixel_width, self.pixel_height);
        Ok(px
            .intersection(&bounds)
            .unwrap_or_else(|| PixelRect::new(0, 0, 0, 0)))
    }

    /// Computes all [`TileKey`]s whose pixel bounds intersect `rect_pt` (in unrotated page `pt`).
    pub fn intersecting_tiles(&self, rect_pt: Rect) -> Result<Vec<TileKey>, RenderError> {
        let px = self.rect_pt_to_pixel_rect(rect_pt)?;
        if px.is_empty() {
            return Ok(Vec::new());
        }
        let tx_start = (px.x / self.tile_size_px) as u16;
        let ty_start = (px.y / self.tile_size_px) as u16;
        let tx_end = ((px.max_x() - 1) / self.tile_size_px).min(u32::from(self.tiles_x - 1)) as u16;
        let ty_end = ((px.max_y() - 1) / self.tile_size_px).min(u32::from(self.tiles_y - 1)) as u16;

        let count = usize::from(tx_end - tx_start + 1) * usize::from(ty_end - ty_start + 1);
        let mut keys = Vec::with_capacity(count);
        for tile_y in ty_start..=ty_end {
            for tile_x in tx_start..=tx_end {
                keys.push(TileKey {
                    page_index: self.page_index,
                    zoom_bucket: self.zoom_bucket,
                    tile_x,
                    tile_y,
                });
            }
        }
        Ok(keys)
    }
}

#[derive(Debug)]
struct CacheNode {
    key: TileKey,
    tile: Arc<RgbaTile>,
    bytes: usize,
    prev: Option<usize>,
    next: Option<usize>,
}

/// Bounded O(1) Least-Recently-Used (LRU) cache of CPU-resident [`RgbaTile`] buffers.
#[derive(Debug)]
pub struct TileCache {
    nodes: Vec<Option<CacheNode>>,
    free_list: Vec<usize>,
    map: HashMap<TileKey, usize>,
    head: Option<usize>,
    tail: Option<usize>,
    budget_bytes: usize,
    used_bytes: usize,
    hits: u64,
    misses: u64,
    evictions: u64,
}

impl TileCache {
    /// Creates an empty [`TileCache`] bounded by `budget_bytes`.
    #[must_use]
    pub fn new(budget_bytes: usize) -> Self {
        Self {
            nodes: Vec::new(),
            free_list: Vec::new(),
            map: HashMap::new(),
            head: None,
            tail: None,
            budget_bytes,
            used_bytes: 0,
            hits: 0,
            misses: 0,
            evictions: 0,
        }
    }

    /// Creates an empty [`TileCache`] using [`DEFAULT_CACHE_BUDGET_BYTES`] (`128 MiB`).
    #[must_use]
    pub fn with_default_budget() -> Self {
        Self::new(DEFAULT_CACHE_BUDGET_BYTES)
    }

    /// Retrieves a cached tile in `O(1)` and promotes it to most-recently-used.
    pub fn get(&mut self, key: &TileKey) -> Option<Arc<RgbaTile>> {
        let Some(&idx) = self.map.get(key) else {
            self.misses = self.misses.saturating_add(1);
            return None;
        };
        self.hits = self.hits.saturating_add(1);
        self.move_to_head(idx);
        self.nodes
            .get(idx)
            .and_then(Option::as_ref)
            .map(|n| Arc::clone(&n.tile))
    }

    /// Returns a reference to a cached tile without updating LRU recency or hit/miss counters.
    #[must_use]
    pub fn peek(&self, key: &TileKey) -> Option<&Arc<RgbaTile>> {
        let &idx = self.map.get(key)?;
        self.nodes.get(idx)?.as_ref().map(|n| &n.tile)
    }

    /// Returns `true` if `key` is currently resident in the cache.
    #[must_use]
    pub fn contains(&self, key: &TileKey) -> bool {
        self.map.contains_key(key)
    }

    /// Inserts or replaces `tile`, marking it most-recently-used and evicting LRU tiles as needed
    /// to respect the memory budget.
    ///
    /// When a single tile is larger than a non-zero budget, all other entries are evicted so the
    /// cache holds at most that one tile (`used_bytes <= budget_bytes + 1 tile`). When
    /// `budget_bytes == 0`, the cache retains nothing.
    pub fn insert(&mut self, tile: Arc<RgbaTile>) -> Vec<TileKey> {
        let mut evicted = Vec::new();
        if self.budget_bytes == 0 {
            while let Some(key) = self.evict_tail() {
                evicted.push(key);
            }
            return evicted;
        }

        let key = tile.key;
        let new_bytes = tile.byte_len();

        if let Some(&idx) = self.map.get(&key) {
            if let Some(node) = self.nodes.get_mut(idx).and_then(Option::as_mut) {
                self.used_bytes = self.used_bytes.saturating_sub(node.bytes);
                node.bytes = new_bytes;
                node.tile = tile;
                self.used_bytes = self.used_bytes.saturating_add(new_bytes);
            }
            self.move_to_head(idx);
            while self.used_bytes > self.budget_bytes && self.map.len() > 1 {
                if let Some(evicted_key) = self.evict_tail() {
                    evicted.push(evicted_key);
                } else {
                    break;
                }
            }
            return evicted;
        }

        while self.used_bytes.saturating_add(new_bytes) > self.budget_bytes && !self.map.is_empty()
        {
            if let Some(evicted_key) = self.evict_tail() {
                evicted.push(evicted_key);
            } else {
                break;
            }
        }

        let node = CacheNode {
            key,
            tile,
            bytes: new_bytes,
            prev: None,
            next: None,
        };
        let idx = self.alloc_slot(node);
        self.push_head(idx);
        self.map.insert(key, idx);
        self.used_bytes = self.used_bytes.saturating_add(new_bytes);
        evicted
    }

    /// Removes a single tile from the cache in `O(1)`, returning it if present.
    pub fn remove(&mut self, key: &TileKey) -> Option<Arc<RgbaTile>> {
        let idx = self.map.remove(key)?;
        self.unlink(idx);
        let node = self.free_slot(idx)?;
        self.used_bytes = self.used_bytes.saturating_sub(node.bytes);
        Some(node.tile)
    }

    /// Evicts every cached tile matching `predicate` and returns the evicted keys.
    pub fn evict_where<F>(&mut self, mut predicate: F) -> Vec<TileKey>
    where
        F: FnMut(&TileKey) -> bool,
    {
        let keys_to_remove: Vec<TileKey> =
            self.map.keys().copied().filter(|k| predicate(k)).collect();
        let mut evicted = Vec::with_capacity(keys_to_remove.len());
        for key in keys_to_remove {
            if self.remove(&key).is_some() {
                self.evictions = self.evictions.saturating_add(1);
                evicted.push(key);
            }
        }
        evicted
    }

    /// Drops all cached tiles while preserving the configured memory budget.
    pub fn clear(&mut self) {
        self.nodes.clear();
        self.free_list.clear();
        self.map.clear();
        self.head = None;
        self.tail = None;
        self.used_bytes = 0;
    }

    /// Returns the number of tiles currently resident in the cache.
    #[must_use]
    pub fn len(&self) -> usize {
        self.map.len()
    }

    /// Returns `true` if no tiles are cached.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    /// Returns the total pixel buffer bytes currently held in the cache.
    #[must_use]
    pub const fn memory_bytes(&self) -> usize {
        self.used_bytes
    }

    /// Returns the configured memory budget in bytes.
    #[must_use]
    pub const fn budget_bytes(&self) -> usize {
        self.budget_bytes
    }

    /// Updates the cache memory budget and evicts least-recently-used tiles if over budget.
    pub fn set_budget_bytes(&mut self, budget_bytes: usize) -> Vec<TileKey> {
        self.budget_bytes = budget_bytes;
        let mut evicted = Vec::new();
        while self.used_bytes > self.budget_bytes && !self.map.is_empty() {
            if let Some(evicted_key) = self.evict_tail() {
                evicted.push(evicted_key);
            } else {
                break;
            }
        }
        evicted
    }

    /// Returns the cumulative number of cache hits.
    #[must_use]
    pub const fn hit_count(&self) -> u64 {
        self.hits
    }

    /// Returns the cumulative number of cache misses.
    #[must_use]
    pub const fn miss_count(&self) -> u64 {
        self.misses
    }

    /// Returns the cumulative number of LRU and predicate evictions.
    #[must_use]
    pub const fn eviction_count(&self) -> u64 {
        self.evictions
    }

    /// Counts how many tiles for `page_index` are currently cached across all zoom buckets.
    #[must_use]
    pub fn tile_count_for_page(&self, page_index: u32) -> usize {
        self.map
            .keys()
            .filter(|key| key.page_index == page_index)
            .count()
    }

    /// Returns the sorted set of zoom buckets currently caching tiles for `page_index`.
    #[must_use]
    pub fn cached_zoom_buckets_for_page(&self, page_index: u32) -> Vec<u16> {
        let buckets: BTreeSet<u16> = self
            .map
            .keys()
            .filter(|key| key.page_index == page_index)
            .map(|key| key.zoom_bucket)
            .collect();
        buckets.into_iter().collect()
    }

    fn alloc_slot(&mut self, node: CacheNode) -> usize {
        if let Some(idx) = self.free_list.pop()
            && let Some(slot) = self.nodes.get_mut(idx)
        {
            *slot = Some(node);
            return idx;
        }
        let idx = self.nodes.len();
        self.nodes.push(Some(node));
        idx
    }

    fn free_slot(&mut self, idx: usize) -> Option<CacheNode> {
        let node = self.nodes.get_mut(idx)?.take()?;
        self.free_list.push(idx);
        Some(node)
    }

    fn push_head(&mut self, idx: usize) {
        let old_head = self.head;
        if let Some(node) = self.nodes.get_mut(idx).and_then(Option::as_mut) {
            node.prev = None;
            node.next = old_head;
        }
        if let Some(head_idx) = old_head {
            if let Some(head_node) = self.nodes.get_mut(head_idx).and_then(Option::as_mut) {
                head_node.prev = Some(idx);
            }
        } else {
            self.tail = Some(idx);
        }
        self.head = Some(idx);
    }

    fn unlink(&mut self, idx: usize) {
        let (prev, next) = match self.nodes.get(idx).and_then(Option::as_ref) {
            Some(node) => (node.prev, node.next),
            None => return,
        };
        match prev {
            Some(prev_idx) => {
                if let Some(prev_node) = self.nodes.get_mut(prev_idx).and_then(Option::as_mut) {
                    prev_node.next = next;
                }
            }
            None => {
                self.head = next;
            }
        }
        match next {
            Some(next_idx) => {
                if let Some(next_node) = self.nodes.get_mut(next_idx).and_then(Option::as_mut) {
                    next_node.prev = prev;
                }
            }
            None => {
                self.tail = prev;
            }
        }
        if let Some(node) = self.nodes.get_mut(idx).and_then(Option::as_mut) {
            node.prev = None;
            node.next = None;
        }
    }

    fn move_to_head(&mut self, idx: usize) {
        if self.head == Some(idx) {
            return;
        }
        self.unlink(idx);
        self.push_head(idx);
    }

    fn evict_tail(&mut self) -> Option<TileKey> {
        let tail_idx = self.tail?;
        let key = self.nodes.get(tail_idx)?.as_ref()?.key;
        self.map.remove(&key);
        self.unlink(tail_idx);
        let node = self.free_slot(tail_idx)?;
        self.used_bytes = self.used_bytes.saturating_sub(node.bytes);
        self.evictions = self.evictions.saturating_add(1);
        Some(key)
    }
}

impl Default for TileCache {
    fn default() -> Self {
        Self::with_default_budget()
    }
}
