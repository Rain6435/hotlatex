#![forbid(unsafe_code)]
//! Two-speed hot-reload orchestrator for `hotlatex`.
//!
//! Coordinates the virtual filesystem (`hlx-vfs`), span index (`hlx-span`), pluggable
//! [`CompilerBackend`], scene IR (`hlx-scene`), spatial index (`hlx-spatial`), and incremental
//! PDF session (`hlx-pdf-inc`). All fallible operations return typed [`EngineError`] values
//! rather than panicking.

mod clock;
mod config;
mod engine;
mod error;
mod events;
mod source_target;
#[cfg(not(target_arch = "wasm32"))]
mod worker;

#[cfg(feature = "tex-bridge")]
pub use crate::config::TexWorkerConfig;
pub use crate::config::{
    BackendKind, CompactionPolicy, DEFAULT_DEBOUNCE_MS, DEFAULT_DIRTY_RECT_PADDING_PT,
    DEFAULT_MAX_DEAD_BYTE_RATIO, DEFAULT_MAX_REVISIONS, EngineConfig,
};
pub use crate::engine::HotLatexEngine;
pub use crate::error::EngineError;
pub use crate::events::{EditTicket, EngineEvent, EngineMetrics, InitialBuild};
pub use crate::source_target::SourceTarget;

pub use hlx_backend::{
    CancelToken, CompilerBackend, Diagnostic, DiagnosticCode, RustBackendConfig, Severity,
};
#[cfg(feature = "tex-bridge")]
pub use hlx_backend_tex::{StreamedTexBackend, TexPageStream};
pub use hlx_pdf_inc::{
    DocumentMetadata, ExportConfig, ExportProfile, PdfDate, PdfVersion, RevisionPatch,
};
pub use hlx_scene::{ContentHash, Rect};
pub use hlx_spatial::{ForwardLookupOptions, PdfLocation, SourceHit};
pub use hlx_vfs::{BundleProvider, EditSummary, FileId, FileRevision};
