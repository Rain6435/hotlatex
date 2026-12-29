#![deny(unsafe_op_in_unsafe_fn)]
//! Unix checkpointed XeTeX/Tectonic bridge backend for `hotlatex`.
//!
//! Track 2 ([`CheckpointedTexBackend`]) implements `hlx_backend::CompilerBackend` using POSIX
//! `fork()` copy-on-write snapshots over a Unix domain socketpair (`SCM_RIGHTS`), streaming XDV
//! page translation, and streaming SyncTeX-to-`SpanId` correlation.
//!
//! All POSIX process-checkpointing code is gated under `#[cfg(unix)]` so non-Unix targets compile
//! cleanly and return `BackendError::UnsupportedPlatform`. Every `unsafe` block is confined to
//! `unix_ipc` with an explicit `// SAFETY:` justification comment.

pub mod asset_resolver;
mod backend;
#[cfg(unix)]
mod bibliography;
#[cfg(unix)]
mod channel;
#[cfg(unix)]
mod coordinator;
mod document;
mod dvips;
mod error;
mod fonts;
mod graphics;
pub mod launcher;
mod line_specials;
mod log_parser;
pub mod media;
mod pdf_literal;
mod pdf_objects;
mod pdf_page;
mod postscript;
pub mod protocol;
pub mod retention;
mod specials;
mod stream;
mod synctex;
pub mod texpresso;
#[cfg(unix)]
pub mod unix_ipc;
mod unsupported;
mod xdv;
mod xdv_page;

pub use crate::asset_resolver::{AssetTier, LsRDatabase, ResolvedAsset, TexAssetResolver};
pub use crate::backend::{
    CheckpointedTexBackend, DEFAULT_HANDSHAKE_TIMEOUT, TexBridgeConfig, TexCompileStats,
};
pub use crate::error::TexBridgeError;
pub use crate::graphics::XdvWarning;
#[cfg(unix)]
pub use crate::launcher::LaunchedWorker;
pub use crate::launcher::{
    DEFAULT_WORKER_BINARY_NAME, HLX_XETEX_BIN_ENV, WorkerLaunchSpec, WorkerLauncher,
};
pub use crate::log_parser::parse_tex_log;
pub use crate::media::{
    MediaBounds, PicBoundsCache, probe_jpeg, probe_media, probe_pdf_page_bounds, probe_png,
};
pub use crate::protocol::{
    ClientMessage, HLX_TEX_MAGIC, HandshakeMode, OpenMode, ServerMessage, TEXPRESSO_CLIENT_MAGIC,
    TEXPRESSO_SERVER_MAGIC,
};
pub use crate::specials::{DestinationTable, resolve_named_links};
pub use crate::stream::{StreamedTexBackend, TexPageStream};
pub use crate::synctex::{
    SourceSpanStore, SyncTexNode, SyncTexNodeKind, SyncTexSheet, SyncTexStream,
    correlate_page_with_synctex,
};
pub use crate::xdv::{
    XDV_FLAG_COLORED, XDV_FLAG_EMBOLDEN, XDV_FLAG_EXTEND, XDV_FLAG_SLANT, XdvBuilder,
    XdvTranslator, pt_to_sp,
};

/// Returns whether the current target supports POSIX checkpointed TeX execution.
#[cfg(unix)]
#[must_use]
pub const fn is_platform_supported() -> bool {
    true
}

/// Returns whether the current target supports POSIX checkpointed TeX execution.
#[cfg(not(unix))]
#[must_use]
pub const fn is_platform_supported() -> bool {
    false
}
