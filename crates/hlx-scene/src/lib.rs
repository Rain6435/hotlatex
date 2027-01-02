#![forbid(unsafe_code)]
//! Per-page Scene intermediate representation, canonical hashing, and structural diffing for
//! `hotlatex`.
//!
//! # Coordinate System
//!
//! All coordinates and dimensions in `hlx-scene` use **PDF User Space points** (`pt`, 1/72 inch)
//! stored as `f64` internally for layout precision:
//! - **Origin:** Top-left corner of the page `(0.0, 0.0)`.
//! - **Axes:** `+x` extends right, `+y` extends down.
//!
//! Use [`to_pdf_coords`] (or the `to_pdf_coords` methods on [`Point`], [`Rect`], and
//! [`Transform2D`]) to convert into PDF's native bottom-left Y-up coordinate space.
//!
//! # Dual Canonical Hashing
//!
//! Each [`PageScene`] carries two deterministic `blake3` hashes computed over normalized,
//! quantized coordinates (canonicalizing `-0.0` to `+0.0` and rounding to `1e-4 pt` / `1e-6`):
//! - [`PageScene::visual_hash`]: captures only pixel-rendering state (excludes `StructTag`,
//!   `LinkAnnotation`, Unicode cluster text, `SpanId`, `ItemId`, `page_index`, and item `bbox`).
//! - [`PageScene::pdf_hash`]: captures visual state **plus** accessibility `StructTag`s,
//!   `LinkAnnotation`s, and lossless Unicode cluster mappings.
//!
//! All fallible operations return typed [`SceneError`] values rather than panicking on malformed
//! geometry, unknown resources, or deeply nested groups.

mod diff;
mod error;
mod form;
mod geometry;
mod hash;
mod properties;
mod resource;
mod scene;

pub use crate::diff::{
    DocumentDiff, DocumentScene, MovedItem, PageModification, diff_documents, diff_page_lists,
};
pub use crate::error::SceneError;
pub use crate::form::{
    FF_COMBO, FF_EDIT, FF_MULTI_SELECT, FF_MULTILINE, FF_NO_EXPORT, FF_PASSWORD, FF_PUSHBUTTON,
    FF_READ_ONLY, FF_REQUIRED, FormField, FormFieldAppearance, FormFieldFlags, FormFieldKind,
};
pub use crate::geometry::{Color, Point, Rect, Size, Transform2D, to_pdf_coords};
pub use crate::hash::{
    COORD_QUANT_SCALE, PageHashes, UNIT_QUANT_SCALE, canonicalize_f64, compute_page_hash,
    compute_page_hashes,
};
pub use crate::properties::{
    AssociatedFileRelationship, AttachedFile, BookmarkAction, DocumentInfo, DocumentProperties,
    OutlineItem, PageLabel, PageLabelStyle,
};
pub use crate::resource::{
    FontDescriptor, FontId, FontResource, FontStyle, ImageDescriptor, ImageFormat, ImageId,
    ImageResource, ResourceRegistry,
};
pub use crate::scene::{
    BlendMode, Compositing, FillRule, FillStyle, GlyphRun, GroupItem, ImageItem, ItemId, LineCap,
    LineJoin, LinkAnnotation, LinkBorder, LinkTarget, MAX_GROUP_DEPTH, PageScene, PathCmd,
    PathItem, PositionedGlyph, SceneHash, SceneItem, SceneKind, StrokeStyle, StructTag,
    path_bounds,
};
pub use hlx_span::SpanId;
pub use hlx_vfs::{ContentHash, FileId};
