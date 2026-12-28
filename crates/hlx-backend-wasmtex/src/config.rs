use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use crate::bundle::{BundleSource, DirectoryBundle};

/// Default date for `\today`, in seconds since 1970: noon UTC on 1 January 2024.
///
/// It is fixed, so that the same document always gives the same pages.
pub const ENGINE_DATE: u64 = 1_704_110_400;

/// What a document may use. TeX is a programming language, so documents can run forever.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Limits {
    /// Linear memory of an engine in bytes, including the copy that checkpoints are based on.
    pub memory: usize,
    /// Everything that TeX writes in one run over the document, in bytes.
    pub output: usize,
    /// Pages of the document.
    pub pages: usize,
    /// Time in which TeX has to read another line or finish another page.
    pub stall: Duration,
    /// Time for one run over the document.
    pub pass: Duration,
    /// Memory that the checkpoints may take in addition, in bytes.
    pub checkpoints: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            memory: 1 << 30,
            output: 256 << 20,
            pages: 10_000,
            stall: Duration::from_secs(30),
            pass: Duration::from_secs(300),
            checkpoints: 128 << 20,
        }
    }
}

/// Where compiled engines are kept. Compiling XeTeX takes about a second, loading it much less.
///
/// Compiled engines are native code, so nobody else may be able to write to the directory.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum ModuleCache {
    /// The cache of the current user, for example `~/.cache/wasmtime` on Linux.
    User,
    /// A directory of the application, as an absolute path.
    Directory(PathBuf),
    /// Compile the engine for every backend.
    #[default]
    Off,
}

/// Configuration of a [`crate::WasmTexBackend`].
#[derive(Clone)]
pub struct WasmTexConfig {
    /// Engines, formats and packages.
    pub bundle: Arc<dyn BundleSource>,
    /// Date that TeX sees, in seconds since 1970.
    pub date: u64,
    /// What a document may use.
    pub limits: Limits,
    /// Where compiled engines are kept.
    pub module_cache: ModuleCache,
}

impl WasmTexConfig {
    /// Uses the files that `tools/xetex-wasm` put into `directory`.
    #[must_use]
    pub fn new(directory: impl Into<PathBuf>) -> Self {
        Self::with_bundle(Arc::new(DirectoryBundle::new(directory)))
    }

    /// Uses the files of `bundle`.
    #[must_use]
    pub fn with_bundle(bundle: Arc<dyn BundleSource>) -> Self {
        Self {
            bundle,
            date: ENGINE_DATE,
            limits: Limits::default(),
            module_cache: ModuleCache::default(),
        }
    }
}

impl fmt::Debug for WasmTexConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WasmTexConfig")
            .field("bundle", &self.bundle.location())
            .field("date", &self.date)
            .field("limits", &self.limits)
            .field("module_cache", &self.module_cache)
            .finish()
    }
}
