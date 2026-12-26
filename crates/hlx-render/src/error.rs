use thiserror::Error;

use crate::tile::TileKey;

/// Error type for PDF rasterization, coordinate conversion, and tile cache operations.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum RenderError {
    /// Operation required a loaded PDF document, but none has been loaded yet.
    #[error("no PDF document is loaded in the renderer")]
    NoDocumentLoaded,

    /// `hayro-syntax` failed to parse the provided PDF bytes.
    #[error("failed to parse PDF document: {reason}")]
    PdfParseFailed {
        /// Human-readable parse failure description.
        reason: String,
    },

    /// Requested page index is outside the loaded document's page count.
    #[error("page index {page_index} is out of range (page count: {page_count})")]
    PageOutOfRange {
        /// Requested 0-based page index.
        page_index: u32,
        /// Total number of pages in the loaded PDF.
        page_count: u32,
    },

    /// Requested tile coordinates are outside the page's tile grid.
    #[error("tile {key:?} is out of range for grid {tiles_x}x{tiles_y}")]
    TileOutOfRange {
        /// Requested tile key.
        key: TileKey,
        /// Number of tile columns on the page.
        tiles_x: u16,
        /// Number of tile rows on the page.
        tiles_y: u16,
    },

    /// Provided DPI value is not finite or not strictly positive.
    #[error("invalid DPI value: {dpi} (must be finite and > 0)")]
    InvalidDpi {
        /// Rejected DPI value.
        dpi: f32,
    },

    /// Provided zoom bucket is invalid (e.g., zero).
    #[error("invalid zoom bucket: {zoom_bucket} (must be >= 1)")]
    InvalidZoomBucket {
        /// Rejected zoom bucket.
        zoom_bucket: u16,
    },

    /// Configured tile size is zero or exceeds the maximum supported size.
    #[error("invalid tile size: {tile_size_px} px")]
    InvalidTileSize {
        /// Rejected tile size in pixels.
        tile_size_px: u32,
    },

    /// A clipping or dirty rectangle contains non-finite values or negative dimensions.
    #[error("invalid clip or dirty rectangle: {reason}")]
    InvalidClipRect {
        /// Static description of the geometry violation.
        reason: &'static str,
    },

    /// Computed raster target dimensions exceed `vello_cpu`'s `u16` surface limit.
    #[error("raster surface {width}x{height} exceeds maximum dimension {max_dimension}")]
    SurfaceTooLarge {
        /// Requested surface width in pixels.
        width: u32,
        /// Requested surface height in pixels.
        height: u32,
        /// Maximum supported width or height in pixels.
        max_dimension: u16,
    },

    /// Renderer configuration failed validation.
    #[error("invalid render configuration: {reason}")]
    InvalidConfig {
        /// Static description of the invalid configuration field.
        reason: &'static str,
    },
}
