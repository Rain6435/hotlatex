#![forbid(unsafe_code)]
//! Per-page R\*-tree spatial location index and sub-page dirty-rectangle invalidation for
//! `hotlatex`.
//!
//! All fallible operations in this crate return typed [`SpatialError`] values rather than panicking
//! on out-of-bounds coordinates, negative radii/padding, or invalid geometry.

mod dirty_rect;
mod document_index;
mod error;
mod page_index;

pub use crate::dirty_rect::{
    DEFAULT_DIRTY_PADDING_PT, DIRTY_COLLAPSE_AREA_RATIO, compute_dirty_rects,
};
pub use crate::document_index::{
    DEFAULT_LINE_Y_TOLERANCE_PT, DEFAULT_MAX_HORIZONTAL_GAP_PT, DocumentSpatialIndex,
    ForwardLookupOptions, PdfLocation, SourceHit, SourceResolver, coalesce_same_line_rects,
};
pub use crate::error::SpatialError;
pub use crate::page_index::{
    DEGENERATE_RECT_EPSILON, IndexOptions, MatchConfidence, PRIORITY_GLYPH_RUN, PRIORITY_GROUP,
    PRIORITY_IMAGE, PRIORITY_PATH, PageSpatialHit, PageSpatialIndex, SpatialEntry,
};
pub use hlx_scene::{ItemId, Point, Rect};
pub use hlx_span::{FileId, SourceLocation, SpanId};
