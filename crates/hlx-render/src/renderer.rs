use std::collections::{BTreeSet, HashMap};
use std::fmt;
use std::sync::Arc;

use hayro::hayro_interpret::{InterpreterSettings, TransformExt};
use hayro::hayro_syntax::Pdf as HayroPdf;
use hayro::hayro_syntax::page::Page;
use hayro::kurbo::Affine;
use hayro::vello_cpu::color::{AlphaColor, Srgb};
use hayro::vello_cpu::{Pixmap, RasterizerSettings, RenderContext, Resources, TargetInit};
use hayro::{RenderCache, RenderSettings, render_into};
use hlx_scene::{Rect, Size};

use crate::error::RenderError;
use crate::geometry::{
    DEFAULT_DPI, POINTS_PER_INCH, PixelRect, Rotation, dpi_to_zoom_bucket, pt_dim_to_px,
    validate_rect, zoom_bucket_to_dpi,
};
use crate::tile::{
    DEFAULT_CACHE_BUDGET_BYTES, DEFAULT_TILE_SIZE_PX, MAX_TILE_SIZE_PX, RgbaPixmap, RgbaTile,
    TileCache, TileKey, TiledPageSurface,
};

/// Configuration parameters for [`IncrementalPdfRenderer`].
#[derive(Debug, Clone, PartialEq)]
pub struct RenderConfig {
    /// Edge length of square tiles in pixels (default: `256`).
    pub tile_size_px: u32,
    /// Maximum byte budget for the LRU [`TileCache`] (default: `128 MiB`).
    pub cache_budget_bytes: usize,
    /// Initial active rasterization resolution in DPI (default: `72.0` = `1.0x`).
    pub default_dpi: f32,
    /// Initial clockwise page rotation (default: [`Rotation::Deg0`]).
    pub rotation: Rotation,
    /// Background clear color as straight RGBA8 bytes (default: opaque white `[255, 255, 255, 255]`).
    pub background_rgba: [u8; 4],
}

impl Default for RenderConfig {
    fn default() -> Self {
        Self {
            tile_size_px: DEFAULT_TILE_SIZE_PX,
            cache_budget_bytes: DEFAULT_CACHE_BUDGET_BYTES,
            default_dpi: DEFAULT_DPI,
            rotation: Rotation::Deg0,
            background_rgba: [255, 255, 255, 255],
        }
    }
}

impl RenderConfig {
    /// Validates all configuration invariants.
    pub fn validate(&self) -> Result<(), RenderError> {
        if self.tile_size_px == 0 || self.tile_size_px > MAX_TILE_SIZE_PX {
            return Err(RenderError::InvalidTileSize {
                tile_size_px: self.tile_size_px,
            });
        }
        let _ = dpi_to_zoom_bucket(self.default_dpi)?;
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct EncodedPageKey {
    page_index: u32,
    dpi_bits: u32,
    rotation: Rotation,
}

/// Pure-Rust incremental PDF tile and region rasterizer backed by `hayro`.
///
/// Maintains a parsed `hayro_syntax::Pdf`, per-page revision counters, and a bounded LRU
/// [`TileCache`] so incremental PDF updates only re-rasterize tiles intersecting the dirty
/// rectangles reported by `hlx-spatial`.
pub struct IncrementalPdfRenderer {
    pdf: Option<HayroPdf>,
    page_dimensions: Vec<(f32, f32)>,
    page_revisions: HashMap<u32, u64>,
    cache: TileCache,
    tile_size_px: u32,
    active_zoom_bucket: u16,
    rotation: Rotation,
    background_rgba: [u8; 4],
    encoded_scene: Option<EncodedPageKey>,
    render_ctx: RenderContext,
    vello_resources: Resources,
    scratch_pixmap: Pixmap,
}

impl fmt::Debug for IncrementalPdfRenderer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IncrementalPdfRenderer")
            .field("has_pdf", &self.pdf.is_some())
            .field("page_count", &self.page_dimensions.len())
            .field("page_revisions", &self.page_revisions)
            .field("cache", &self.cache)
            .field("tile_size_px", &self.tile_size_px)
            .field("active_zoom_bucket", &self.active_zoom_bucket)
            .field("rotation", &self.rotation)
            .field("background_rgba", &self.background_rgba)
            .field("encoded_scene", &self.encoded_scene)
            .finish_non_exhaustive()
    }
}

impl Default for IncrementalPdfRenderer {
    fn default() -> Self {
        Self::with_defaults()
    }
}

impl IncrementalPdfRenderer {
    /// Constructs a new [`IncrementalPdfRenderer`] from a validated [`RenderConfig`].
    pub fn new(config: RenderConfig) -> Result<Self, RenderError> {
        config.validate()?;
        let active_zoom_bucket = dpi_to_zoom_bucket(config.default_dpi)?;
        Ok(Self {
            pdf: None,
            page_dimensions: Vec::new(),
            page_revisions: HashMap::new(),
            cache: TileCache::new(config.cache_budget_bytes),
            tile_size_px: config.tile_size_px,
            active_zoom_bucket,
            rotation: config.rotation,
            background_rgba: config.background_rgba,
            encoded_scene: None,
            render_ctx: RenderContext::new(0, 0),
            vello_resources: Resources::default(),
            scratch_pixmap: Pixmap::new(0, 0),
        })
    }

    /// Constructs a new [`IncrementalPdfRenderer`] with default settings (`256 px` tiles,
    /// `128 MiB` LRU cache, `72 DPI`, opaque white background).
    #[must_use]
    pub fn with_defaults() -> Self {
        Self {
            pdf: None,
            page_dimensions: Vec::new(),
            page_revisions: HashMap::new(),
            cache: TileCache::with_default_budget(),
            tile_size_px: DEFAULT_TILE_SIZE_PX,
            active_zoom_bucket: (DEFAULT_DPI * 10.0) as u16,
            rotation: Rotation::Deg0,
            background_rgba: [255, 255, 255, 255],
            encoded_scene: None,
            render_ctx: RenderContext::new(0, 0),
            vello_resources: Resources::default(),
            scratch_pixmap: Pixmap::new(0, 0),
        }
    }

    /// Parses and loads a PDF document from `pdf_bytes`, clearing any previously cached tiles.
    ///
    /// Supports ISO 32000-2 `/Prev` incremental update chains and `/Type /XRef` streams.
    /// On parse failure, the previously loaded document and cache remain untouched.
    pub fn load_pdf(&mut self, pdf_bytes: Arc<[u8]>) -> Result<(), RenderError> {
        let pdf = parse_pdf(pdf_bytes)?;
        let dims = collect_page_dimensions(&pdf);
        let page_count = dims.len() as u32;

        self.cache.clear();
        self.page_revisions.clear();
        for page_index in 0..page_count {
            self.page_revisions.insert(page_index, 0);
        }
        self.page_dimensions = dims;
        self.encoded_scene = None;
        self.pdf = Some(pdf);
        Ok(())
    }

    /// Reloads the underlying `hayro` PDF handle after an incremental update **without** flushing
    /// the entire tile cache.
    ///
    /// Only tiles intersecting `dirty_pages` (across both the active zoom bucket and any inactive
    /// zoom buckets currently present in the cache) are evicted, along with tiles belonging to
    /// pages removed by document shrinkage or pages whose dimensions changed.
    ///
    /// Returns the sorted list of invalidated [`TileKey`]s.
    pub fn apply_invalidation(
        &mut self,
        pdf_bytes: Arc<[u8]>,
        dirty_pages: &[(u32, Vec<Rect>)],
    ) -> Result<Vec<TileKey>, RenderError> {
        for (_, rects) in dirty_pages {
            for &rect in rects {
                validate_rect(rect)?;
            }
        }

        let new_pdf = parse_pdf(pdf_bytes)?;
        let new_dims = collect_page_dimensions(&new_pdf);
        let new_page_count = new_dims.len() as u32;
        let old_dims = std::mem::replace(&mut self.page_dimensions, new_dims);
        self.encoded_scene = None;
        self.pdf = Some(new_pdf);

        let mut invalidated = BTreeSet::new();

        // 1. Evict cached tiles and revision entries for pages removed by shrinkage.
        let shrunk_keys = self
            .cache
            .evict_where(|key| key.page_index >= new_page_count);
        invalidated.extend(shrunk_keys);
        self.page_revisions
            .retain(|&page_index, _| page_index < new_page_count);

        // 2. Evict all tiles for pages whose media/crop dimensions changed.
        let shared_pages = old_dims.len().min(self.page_dimensions.len());
        let mut resized_pages = BTreeSet::new();
        for page_index in 0..shared_pages {
            let old_dim = old_dims[page_index];
            let new_dim = self.page_dimensions[page_index];
            if (old_dim.0 - new_dim.0).abs() > f32::EPSILON
                || (old_dim.1 - new_dim.1).abs() > f32::EPSILON
            {
                let idx = page_index as u32;
                resized_pages.insert(idx);
                let evicted = self.cache.evict_where(|key| key.page_index == idx);
                invalidated.extend(evicted);
                let rev = self.page_revisions.entry(idx).or_insert(0);
                *rev = rev.saturating_add(1);
            }
        }

        // 3. Ensure newly added pages have an initial revision entry.
        for page_index in 0..new_page_count {
            self.page_revisions.entry(page_index).or_insert(0);
        }

        // 4. Selectively invalidate only tiles intersecting dirty rects on modified pages.
        let active_zoom = self.active_zoom_bucket;
        for (page_index, dirty_rects) in dirty_pages {
            let page_index = *page_index;
            if page_index >= new_page_count || dirty_rects.is_empty() {
                continue;
            }
            if resized_pages.contains(&page_index) {
                continue;
            }

            let rev = self.page_revisions.entry(page_index).or_insert(0);
            *rev = rev.saturating_add(1);

            let (w_pt, h_pt) = self.page_dimensions[page_index as usize];
            let page_size = Size {
                width: f64::from(w_pt),
                height: f64::from(h_pt),
            };

            let mut zoom_buckets: BTreeSet<u16> = self
                .cache
                .cached_zoom_buckets_for_page(page_index)
                .into_iter()
                .collect();
            zoom_buckets.insert(active_zoom);

            for zoom_bucket in zoom_buckets {
                let dpi = zoom_bucket_to_dpi(zoom_bucket)?;
                let surface = TiledPageSurface::new(
                    page_index,
                    page_size,
                    dpi,
                    self.rotation,
                    self.tile_size_px,
                )?;
                for &dirty_rect in dirty_rects {
                    for key in surface.intersecting_tiles(dirty_rect)? {
                        let removed = self.cache.remove(&key).is_some();
                        if zoom_bucket == active_zoom || removed {
                            invalidated.insert(key);
                        }
                    }
                }
            }
        }

        Ok(invalidated.into_iter().collect())
    }

    /// Returns the tile identified by `key`, serving cache hits in `O(1)` and rasterizing only
    /// the clipped tile viewport on a miss.
    pub fn render_tile(&mut self, key: TileKey) -> Result<Arc<RgbaTile>, RenderError> {
        if let Some(cached) = self.cache.get(&key) {
            return Ok(cached);
        }

        let pdf = self.pdf.as_ref().ok_or(RenderError::NoDocumentLoaded)?;
        let render_cache = RenderCache::new();
        let tile = rasterize_tile_uncached(
            pdf,
            &self.page_dimensions,
            &self.page_revisions,
            self.tile_size_px,
            self.rotation,
            self.background_rgba,
            &render_cache,
            &mut self.encoded_scene,
            &mut self.render_ctx,
            &mut self.vello_resources,
            &mut self.scratch_pixmap,
            key,
        )?;
        let tile_arc = Arc::new(tile);
        let _ = self.cache.insert(Arc::clone(&tile_arc));
        Ok(tile_arc)
    }

    /// Batch-renders multiple tiles, sharing a single `hayro::RenderCache` and encoded page scene
    /// across all misses on the same page.
    pub fn render_tiles(&mut self, keys: &[TileKey]) -> Result<Vec<Arc<RgbaTile>>, RenderError> {
        if keys.is_empty() {
            return Ok(Vec::new());
        }
        let mut results = Vec::with_capacity(keys.len());
        let render_cache = RenderCache::new();

        for &key in keys {
            if let Some(cached) = self.cache.get(&key) {
                results.push(cached);
                continue;
            }
            let pdf = self.pdf.as_ref().ok_or(RenderError::NoDocumentLoaded)?;
            let tile = rasterize_tile_uncached(
                pdf,
                &self.page_dimensions,
                &self.page_revisions,
                self.tile_size_px,
                self.rotation,
                self.background_rgba,
                &render_cache,
                &mut self.encoded_scene,
                &mut self.render_ctx,
                &mut self.vello_resources,
                &mut self.scratch_pixmap,
                key,
            )?;
            let tile_arc = Arc::new(tile);
            let _ = self.cache.insert(Arc::clone(&tile_arc));
            results.push(tile_arc);
        }
        Ok(results)
    }

    /// Rasterizes an entire page directly into a straight RGBA8 [`RgbaPixmap`] at `dpi`.
    pub fn render_page(&mut self, page_index: u32, dpi: f32) -> Result<RgbaPixmap, RenderError> {
        let surface = self.page_surface_at(page_index, dpi)?;
        let rect = PixelRect::new(0, 0, surface.pixel_width, surface.pixel_height);
        let pdf = self.pdf.as_ref().ok_or(RenderError::NoDocumentLoaded)?;
        let render_cache = RenderCache::new();
        let pixels = rasterize_page_pixel_rect(
            pdf,
            &self.page_dimensions,
            page_index,
            rect,
            dpi,
            self.rotation,
            self.background_rgba,
            &render_cache,
            &mut self.encoded_scene,
            &mut self.render_ctx,
            &mut self.vello_resources,
            &mut self.scratch_pixmap,
        )?;
        Ok(RgbaPixmap {
            origin_x: rect.x,
            origin_y: rect.y,
            width: rect.width,
            height: rect.height,
            pixels,
        })
    }

    /// Rasterizes an arbitrary page region `clip_rect_pt` (in unrotated top-left Y-down `pt`)
    /// directly to a straight RGBA8 [`RgbaPixmap`] at `dpi`.
    ///
    /// Returns an empty [`RgbaPixmap`] if the clipped region lies outside the page bounds or has
    /// zero area.
    pub fn render_page_region(
        &mut self,
        page_index: u32,
        clip_rect_pt: Rect,
        dpi: f32,
    ) -> Result<RgbaPixmap, RenderError> {
        let surface = self.page_surface_at(page_index, dpi)?;
        let pixel_rect = surface.rect_pt_to_pixel_rect(clip_rect_pt)?;
        if pixel_rect.is_empty() {
            return Ok(RgbaPixmap::empty(pixel_rect.x, pixel_rect.y));
        }
        let pdf = self.pdf.as_ref().ok_or(RenderError::NoDocumentLoaded)?;
        let render_cache = RenderCache::new();
        let pixels = rasterize_page_pixel_rect(
            pdf,
            &self.page_dimensions,
            page_index,
            pixel_rect,
            dpi,
            self.rotation,
            self.background_rgba,
            &render_cache,
            &mut self.encoded_scene,
            &mut self.render_ctx,
            &mut self.vello_resources,
            &mut self.scratch_pixmap,
        )?;
        Ok(RgbaPixmap {
            origin_x: pixel_rect.x,
            origin_y: pixel_rect.y,
            width: pixel_rect.width,
            height: pixel_rect.height,
            pixels,
        })
    }

    /// Fetches or renders every tile of `page_index` at the active DPI and stitches them into a
    /// full-page straight RGBA8 [`RgbaPixmap`].
    pub fn stitch_page(&mut self, page_index: u32) -> Result<RgbaPixmap, RenderError> {
        let surface = self.page_surface(page_index)?;
        let keys = surface.all_tile_keys();
        let tiles = self.render_tiles(&keys)?;

        let row_bytes = (surface.pixel_width as usize) * 4;
        let total_bytes = row_bytes.checked_mul(surface.pixel_height as usize).ok_or(
            RenderError::SurfaceTooLarge {
                width: surface.pixel_width,
                height: surface.pixel_height,
                max_dimension: u16::MAX,
            },
        )?;
        let mut out = vec![0u8; total_bytes];

        for tile in tiles {
            let tile_row_bytes = (tile.width as usize) * 4;
            for row in 0..(tile.height as usize) {
                let src_start = row * tile_row_bytes;
                let dst_y = (tile.origin_y as usize) + row;
                let dst_start = dst_y * row_bytes + (tile.origin_x as usize) * 4;
                if let (Some(src), Some(dst)) = (
                    tile.pixels.get(src_start..src_start + tile_row_bytes),
                    out.get_mut(dst_start..dst_start + tile_row_bytes),
                ) {
                    dst.copy_from_slice(src);
                }
            }
        }

        Ok(RgbaPixmap {
            origin_x: 0,
            origin_y: 0,
            width: surface.pixel_width,
            height: surface.pixel_height,
            pixels: out,
        })
    }

    /// Returns the [`TiledPageSurface`] for `page_index` at the renderer's active DPI and rotation.
    pub fn page_surface(&self, page_index: u32) -> Result<TiledPageSurface, RenderError> {
        let dpi = zoom_bucket_to_dpi(self.active_zoom_bucket)?;
        self.page_surface_at(page_index, dpi)
    }

    /// Returns the [`TiledPageSurface`] for `page_index` at an explicit `dpi` and the active
    /// rotation.
    pub fn page_surface_at(
        &self,
        page_index: u32,
        dpi: f32,
    ) -> Result<TiledPageSurface, RenderError> {
        let page_size = self.page_size_pt(page_index)?;
        TiledPageSurface::new(page_index, page_size, dpi, self.rotation, self.tile_size_px)
    }

    /// Sets the active zoom level in DPI without flushing cached tiles or re-parsing the PDF.
    pub fn set_dpi(&mut self, dpi: f32) -> Result<u16, RenderError> {
        let bucket = dpi_to_zoom_bucket(dpi)?;
        self.active_zoom_bucket = bucket;
        Ok(bucket)
    }

    /// Sets the active zoom level from a device scale factor (`1.0` = `72 DPI`).
    pub fn set_scale(&mut self, scale: f32) -> Result<u16, RenderError> {
        self.set_dpi(scale * DEFAULT_DPI)
    }

    /// Returns the active rasterization DPI.
    #[must_use]
    pub fn active_dpi(&self) -> f32 {
        f32::from(self.active_zoom_bucket) / 10.0
    }

    /// Returns the active quantized zoom bucket.
    #[must_use]
    pub const fn active_zoom_bucket(&self) -> u16 {
        self.active_zoom_bucket
    }

    /// Updates the page view rotation, clearing cached tiles only if the rotation changed.
    pub fn set_rotation(&mut self, rotation: Rotation) {
        if self.rotation != rotation {
            self.rotation = rotation;
            self.encoded_scene = None;
            self.cache.clear();
        }
    }

    /// Returns the active page view rotation.
    #[must_use]
    pub const fn rotation(&self) -> Rotation {
        self.rotation
    }

    /// Returns the configured tile edge length in pixels.
    #[must_use]
    pub const fn tile_size_px(&self) -> u32 {
        self.tile_size_px
    }

    /// Returns the page count of the currently loaded PDF (`0` if none is loaded).
    #[must_use]
    pub fn page_count(&self) -> u32 {
        self.page_dimensions.len() as u32
    }

    /// Returns the unrotated page dimensions in PDF points (`pt`) for `page_index`.
    pub fn page_size_pt(&self, page_index: u32) -> Result<Size, RenderError> {
        if self.pdf.is_none() {
            return Err(RenderError::NoDocumentLoaded);
        }
        let page_count = self.page_dimensions.len() as u32;
        let &(w, h) =
            self.page_dimensions
                .get(page_index as usize)
                .ok_or(RenderError::PageOutOfRange {
                    page_index,
                    page_count,
                })?;
        Ok(Size {
            width: f64::from(w),
            height: f64::from(h),
        })
    }

    /// Returns the current revision counter for `page_index` (`0` if unseen).
    #[must_use]
    pub fn page_revision(&self, page_index: u32) -> u64 {
        self.page_revisions.get(&page_index).copied().unwrap_or(0)
    }

    /// Returns the per-page revision map.
    #[must_use]
    pub const fn page_revisions(&self) -> &HashMap<u32, u64> {
        &self.page_revisions
    }

    /// Returns a shared reference to the underlying LRU [`TileCache`].
    #[must_use]
    pub const fn cache(&self) -> &TileCache {
        &self.cache
    }

    /// Returns a mutable reference to the underlying LRU [`TileCache`].
    pub fn cache_mut(&mut self) -> &mut TileCache {
        &mut self.cache
    }

    /// Evicts cached tiles whose `zoom_bucket` does not match the active zoom bucket.
    pub fn evict_other_zoom_buckets(&mut self) -> Vec<TileKey> {
        let active = self.active_zoom_bucket;
        self.cache.evict_where(|key| key.zoom_bucket != active)
    }
}

#[allow(clippy::too_many_arguments)]
fn rasterize_page_pixel_rect<'a>(
    pdf: &'a HayroPdf,
    page_dimensions: &[(f32, f32)],
    page_index: u32,
    pixel_rect: PixelRect,
    dpi: f32,
    rotation: Rotation,
    background_rgba: [u8; 4],
    render_cache: &RenderCache<'a>,
    encoded_scene: &mut Option<EncodedPageKey>,
    render_ctx: &mut RenderContext,
    vello_resources: &mut Resources,
    scratch_pixmap: &mut Pixmap,
) -> Result<Vec<u8>, RenderError> {
    if pixel_rect.is_empty() {
        return Ok(Vec::new());
    }
    let page_count = page_dimensions.len() as u32;
    let &(w_pt, h_pt) =
        page_dimensions
            .get(page_index as usize)
            .ok_or(RenderError::PageOutOfRange {
                page_index,
                page_count,
            })?;
    let page = pdf
        .pages()
        .get(page_index as usize)
        .ok_or(RenderError::PageOutOfRange {
            page_index,
            page_count,
        })?;
    let page_size = Size {
        width: f64::from(w_pt),
        height: f64::from(h_pt),
    };
    ensure_encoded_page(
        page,
        page_index,
        page_size,
        dpi,
        rotation,
        render_cache,
        encoded_scene,
        render_ctx,
    )?;
    rasterize_encoded_region(
        pixel_rect,
        background_rgba,
        render_ctx,
        vello_resources,
        scratch_pixmap,
    )
}

#[allow(clippy::too_many_arguments)]
fn rasterize_tile_uncached<'a>(
    pdf: &'a HayroPdf,
    page_dimensions: &[(f32, f32)],
    page_revisions: &HashMap<u32, u64>,
    tile_size_px: u32,
    rotation: Rotation,
    background_rgba: [u8; 4],
    render_cache: &RenderCache<'a>,
    encoded_scene: &mut Option<EncodedPageKey>,
    render_ctx: &mut RenderContext,
    vello_resources: &mut Resources,
    scratch_pixmap: &mut Pixmap,
    key: TileKey,
) -> Result<RgbaTile, RenderError> {
    let page_count = page_dimensions.len() as u32;
    let &(w_pt, h_pt) =
        page_dimensions
            .get(key.page_index as usize)
            .ok_or(RenderError::PageOutOfRange {
                page_index: key.page_index,
                page_count,
            })?;
    let dpi = zoom_bucket_to_dpi(key.zoom_bucket)?;
    let page_size = Size {
        width: f64::from(w_pt),
        height: f64::from(h_pt),
    };
    let surface = TiledPageSurface::new(key.page_index, page_size, dpi, rotation, tile_size_px)?;
    let tile_rect = surface.tile_pixel_rect(key.tile_x, key.tile_y)?;
    let page = pdf
        .pages()
        .get(key.page_index as usize)
        .ok_or(RenderError::PageOutOfRange {
            page_index: key.page_index,
            page_count,
        })?;
    ensure_encoded_page(
        page,
        key.page_index,
        page_size,
        dpi,
        rotation,
        render_cache,
        encoded_scene,
        render_ctx,
    )?;
    let pixels = rasterize_encoded_region(
        tile_rect,
        background_rgba,
        render_ctx,
        vello_resources,
        scratch_pixmap,
    )?;
    let page_revision = page_revisions.get(&key.page_index).copied().unwrap_or(0);
    Ok(RgbaTile {
        key,
        origin_x: tile_rect.x,
        origin_y: tile_rect.y,
        width: tile_rect.width,
        height: tile_rect.height,
        page_revision,
        pixels,
    })
}

fn parse_pdf(pdf_bytes: Arc<[u8]>) -> Result<HayroPdf, RenderError> {
    HayroPdf::new(Arc::new(pdf_bytes)).map_err(|err| RenderError::PdfParseFailed {
        reason: format!("{err:?}"),
    })
}

fn collect_page_dimensions(pdf: &HayroPdf) -> Vec<(f32, f32)> {
    pdf.pages().iter().map(Page::render_dimensions).collect()
}

/// Encodes `page` into `render_ctx` in canonical un-translated page pixel coordinates so every
/// subsequent tile or region rasterization evaluates identical flattened strips and coverages.
#[allow(clippy::too_many_arguments)]
fn ensure_encoded_page<'a>(
    page: &'a Page<'a>,
    page_index: u32,
    page_size_pt: Size,
    dpi: f32,
    rotation: Rotation,
    render_cache: &RenderCache<'a>,
    encoded_scene: &mut Option<EncodedPageKey>,
    render_ctx: &mut RenderContext,
) -> Result<(), RenderError> {
    let key = EncodedPageKey {
        page_index,
        dpi_bits: dpi.to_bits(),
        rotation,
    };
    if *encoded_scene == Some(key) {
        return Ok(());
    }

    let rotated = rotation.rotated_size(page_size_pt);
    let page_px_w = pt_dim_to_px(rotated.width, dpi)?;
    let page_px_h = pt_dim_to_px(rotated.height, dpi)?;
    let width = u16::try_from(page_px_w).map_err(|_| RenderError::SurfaceTooLarge {
        width: page_px_w,
        height: page_px_h,
        max_dimension: u16::MAX,
    })?;
    let height = u16::try_from(page_px_h).map_err(|_| RenderError::SurfaceTooLarge {
        width: page_px_w,
        height: page_px_h,
        max_dimension: u16::MAX,
    })?;

    let (base_w_pt, base_h_pt) = page.render_dimensions();
    let base_transform = page.initial_transform(true).to_kurbo();
    let rot_transform = rotation.to_affine(f64::from(base_w_pt), f64::from(base_h_pt));
    let scale = f64::from(dpi) / POINTS_PER_INCH;
    let page_transform = Affine::scale(scale) * rot_transform * base_transform;

    render_ctx.reset_and_resize(width, height);
    render_into(
        page,
        render_cache,
        &InterpreterSettings::default(),
        &RenderSettings::default(),
        render_ctx,
        page_transform,
    );
    render_ctx.flush();
    *encoded_scene = Some(key);
    Ok(())
}

/// Rasterizes `pixel_rect` out of the currently encoded page scene using `vello_cpu`'s native
/// integer [`RasterizerSettings::offset`] so tiles match full-page output bit-for-bit.
fn rasterize_encoded_region(
    pixel_rect: PixelRect,
    background_rgba: [u8; 4],
    render_ctx: &RenderContext,
    vello_resources: &mut Resources,
    scratch_pixmap: &mut Pixmap,
) -> Result<Vec<u8>, RenderError> {
    if pixel_rect.is_empty() {
        return Ok(Vec::new());
    }
    let width = u16::try_from(pixel_rect.width).map_err(|_| RenderError::SurfaceTooLarge {
        width: pixel_rect.width,
        height: pixel_rect.height,
        max_dimension: u16::MAX,
    })?;
    let height = u16::try_from(pixel_rect.height).map_err(|_| RenderError::SurfaceTooLarge {
        width: pixel_rect.width,
        height: pixel_rect.height,
        max_dimension: u16::MAX,
    })?;
    let offset_x = i32::try_from(pixel_rect.x).map_err(|_| RenderError::SurfaceTooLarge {
        width: pixel_rect.x,
        height: pixel_rect.y,
        max_dimension: u16::MAX,
    })?;
    let offset_y = i32::try_from(pixel_rect.y).map_err(|_| RenderError::SurfaceTooLarge {
        width: pixel_rect.x,
        height: pixel_rect.y,
        max_dimension: u16::MAX,
    })?;

    scratch_pixmap.resize(width, height);

    let bg_color = AlphaColor::<Srgb>::from_rgba8(
        background_rgba[0],
        background_rgba[1],
        background_rgba[2],
        background_rgba[3],
    );
    render_ctx.render_with(
        &mut *scratch_pixmap,
        vello_resources,
        RasterizerSettings {
            target_init: TargetInit::Clear(bg_color),
            offset: (-offset_x, -offset_y),
            ..Default::default()
        },
    );

    let raw = scratch_pixmap.data_as_u8_slice();
    if background_rgba[3] == 255 {
        Ok(raw.to_vec())
    } else {
        Ok(unpremultiply_rgba8(raw))
    }
}

fn unpremultiply_rgba8(premul: &[u8]) -> Vec<u8> {
    let mut out = vec![0u8; premul.len()];
    let (src_pixels, _) = premul.as_chunks::<4>();
    let (dst_pixels, _) = out.as_chunks_mut::<4>();
    for (src, dst) in src_pixels.iter().zip(dst_pixels.iter_mut()) {
        let a = src[3];
        if a == 0 {
            *dst = [0, 0, 0, 0];
        } else if a == 255 {
            *dst = *src;
        } else {
            let a_u16 = u16::from(a);
            dst[0] = ((u16::from(src[0]) * 255 + a_u16 / 2) / a_u16).min(255) as u8;
            dst[1] = ((u16::from(src[1]) * 255 + a_u16 / 2) / a_u16).min(255) as u8;
            dst[2] = ((u16::from(src[2]) * 255 + a_u16 / 2) / a_u16).min(255) as u8;
            dst[3] = a;
        }
    }
    out
}
