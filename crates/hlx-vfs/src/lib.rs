#![forbid(unsafe_code)]
//! Virtual filesystem, in-memory overlay tracking, and content hashing for `hotlatex`.
//!
//! All fallible operations in this crate return typed [`VfsError`] values rather than panicking
//! on malformed paths, invalid UTF-8 byte ranges, or missing files.

mod error;
mod path;
mod provider;
mod recorder;
mod types;
mod vfs;

pub use crate::error::VfsError;
pub use crate::path::normalize_virtual_path;
pub use crate::provider::{
    BundleEntry, BundleProvider, EmptyBundleProvider, EmptyFileProvider, FileProvider,
    MemoryBundleProvider, MemoryFileProvider,
};
pub use crate::recorder::DependencyRecorder;
pub use crate::types::{
    ContentHash, EditSummary, FileId, FileRevision, ResolutionTier, ResolvedFile, ResolvedPath,
};
pub use crate::vfs::{Vfs, VfsRead, VfsSnapshot};
