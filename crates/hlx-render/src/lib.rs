#![forbid(unsafe_code)]
//! Incremental tile and page rasterizer powered by `hayro` for `hotlatex`.
//!
//! Partitions PDF pages into a grid of integer-aligned RGBA8 tiles stored inside a bounded LRU
//! [`TileCache`], enabling sub-page invalidation on ISO 32000-2 incremental PDF updates without
//! flushing unchanged pages or tiles.
//!
//! All fallible operations in this crate return typed [`RenderError`] values rather than panicking
//! on corrupt PDF bytes or out-of-range page/tile requests.

mod error;
mod geometry;
mod renderer;
mod tile;

pub use crate::error::RenderError;
pub use crate::geometry::{
    DEFAULT_DPI, POINTS_PER_INCH, PixelRect, Rotation, ZOOM_BUCKET_UNITS_PER_DPI, dpi_to_scale,
    dpi_to_zoom_bucket, highlight_rects_to_pixels, highlight_rects_to_pixels_rotated,
    scale_to_zoom_bucket, zoom_bucket_to_dpi,
};
pub use crate::renderer::{IncrementalPdfRenderer, RenderConfig};
pub use crate::tile::{
    DEFAULT_CACHE_BUDGET_BYTES, DEFAULT_TILE_SIZE_PX, MAX_TILE_SIZE_PX, RgbaPixmap, RgbaTile,
    TileCache, TileKey, TiledPageSurface,
};
pub use hlx_scene::{Rect, Size};
