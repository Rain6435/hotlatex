#![forbid(unsafe_code)]
//! Full LaTeX without an installed TeX: pdfTeX, LuaHBTeX and XeTeX compiled to WebAssembly, run in Wasmtime.
//!
//! [`WasmTexBackend`] implements `hlx_backend::CompilerBackend`. The engines, formats and packages
//! are built by `tools/xetex-wasm` and read at run time through a [`BundleSource`]; they have
//! licences of their own and are not part of this crate. The same files serve the web app, whose
//! host in `web/src/tex` this crate follows.
//!
//! A document only sees the project's files and the bundle: the engine has no access to the disk,
//! the network, the clock or other programs, and its memory, time and output are limited.

mod backend;
mod biber;
mod bibliography;
mod bundle;
mod checkpoint;
mod config;
mod error;
mod figures;
mod format;
mod host;
mod project;
mod runtime;
mod session;
mod wasi;

pub use crate::backend::WasmTexBackend;
pub use crate::bundle::{BundleSource, DirectoryBundle};
pub use crate::config::{ENGINE_DATE, Limits, ModuleCache, WasmTexConfig};
pub use crate::error::WasmTexError;

#[cfg(test)]
mod host_tests;
