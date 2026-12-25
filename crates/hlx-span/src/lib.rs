#![forbid(unsafe_code)]
//! Stable syntax node span identifiers and incremental line/column mapping for `hotlatex`.
//!
//! All fallible operations in this crate return typed [`SpanError`] values rather than panicking
//! on out-of-bounds offsets or invalid UTF-8 boundaries.

mod error;
mod line_index;
mod span_id;
mod span_table;

pub use crate::error::SpanError;
pub use crate::line_index::LineIndex;
pub use crate::span_id::{ByteRange, LineCol, SourceLocation, SpanId};
pub use crate::span_table::{ReallocationResult, SpanEntry, SpanNodeInput, SpanTable};
pub use hlx_vfs::FileId;
