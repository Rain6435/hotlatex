#![forbid(unsafe_code)]
//! `CompilerBackend` trait and pure-Rust incremental LaTeX frontend for `hotlatex`.
//!
//! This crate defines the backend-agnostic [`CompilerBackend`] contract consumed by `hlx-engine`
//! and implements Track 1 ([`RustIncrementalBackend`]): an error-resilient, zero-`unsafe`,
//! `tree-sitter-latex` + `comemo` + `rustybuzz` LaTeX frontend producing `hlx-scene::PageScene`s.
//!
//! All fallible operations in this crate return typed [`BackendError`] values rather than
//! panicking on malformed LaTeX input or missing resources.

mod backend;
mod bibtex;
mod clock;
mod diagnostics;
#[cfg(test)]
mod editor_catalog_tests;
mod error;
mod eval;
mod flow;
mod font;
mod image;
mod layout;
mod macros;
mod math;
mod paginate;
mod parser;
// With tree-sitter, only the bodies of environments go through this parser.
#[cfg_attr(
    all(feature = "tree-sitter-parser", not(target_arch = "wasm32")),
    allow(dead_code)
)]
mod parser_pure;
mod rust_backend;
mod text;
mod world;

pub use crate::backend::{CancelToken, CompileMetrics, CompileOutput, CompilerBackend};
pub use crate::diagnostics::{Diagnostic, DiagnosticCode, Severity, suggest_command};
pub use crate::error::BackendError;
pub use crate::font::{
    FontBytes, FontMetricsInfo, FontSlot, FontStore, ShapedRun, builtin_font_bytes,
    extract_font_metrics, shape_text_run,
};
pub use crate::image::parse_image_header;
pub use crate::math::command_rendered_text;
pub use crate::rust_backend::{RustBackendConfig, RustIncrementalBackend};
pub use crate::world::{
    AuxState, BackendWorld, CitationTarget, EvalWorld, HashedBytes, LabelTarget, TocEntry,
};
