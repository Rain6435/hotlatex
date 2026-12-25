#![forbid(unsafe_code)]
//! ISO 32000-2 incremental PDF updater, balanced page tree, and compliant export compactor.
//!
//! All fallible operations in this crate return typed [`PdfError`] values rather than panicking
//! on corrupt PDFs, invalid fonts, or compliance violations.

mod allocator;
mod error;
mod font_registry;
mod image_registry;
mod page_tree;

pub use crate::allocator::{MAX_OBJECT_ID, ObjIdAllocator};
pub use crate::error::PdfError;
pub use crate::font_registry::{
    CidWidthEntry, FontProgramFormat, LiveFontEntry, LiveFontRefs, LiveFontRegistry,
    ParsedFontMetrics, REFS_PER_LIVE_FONT,
};
pub use crate::image_registry::{LiveImageEntry, LiveImageRegistry};
pub use crate::page_tree::{
    BalancedPageTree, BranchingFactor, DEFAULT_MAX_CHILDREN, DEFAULT_MIN_CHILDREN, MAX_TREE_DEPTH,
    PageInsertResult, PageLeaf, PageRemoveResult, PageTreeNode, PagesBranch, TreeUpdate,
};
pub use pdf_writer::Ref;
