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

mod backend;
#[cfg(unix)]
mod coordinator;
mod error;
mod log_parser;
pub mod protocol;
pub mod retention;
mod synctex;
#[cfg(unix)]
pub mod unix_ipc;
mod xdv;

pub use crate::backend::{CheckpointedTexBackend, TexBridgeConfig, TexCompileStats};
pub use crate::error::TexBridgeError;
pub use crate::log_parser::parse_tex_log;
pub use crate::protocol::{
    ClientMessage, HLX_TEX_MAGIC, HandshakeMode, OpenMode, ServerMessage, TEXPRESSO_CLIENT_MAGIC,
    TEXPRESSO_SERVER_MAGIC,
};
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
