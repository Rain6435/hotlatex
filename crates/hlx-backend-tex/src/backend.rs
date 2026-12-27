//! Configuration, telemetry, and [`CompilerBackend`] implementation for
//! [`CheckpointedTexBackend`].

use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use hlx_backend::{BackendError, CancelToken, CompileOutput, CompilerBackend};
use hlx_scene::{ResourceRegistry, Size};
use hlx_span::{LineIndex, SpanTable};
use hlx_vfs::{BundleProvider, EditSummary, FileId, Vfs};

use crate::error::TexBridgeError;
use crate::protocol::HandshakeMode;

/// Default startup handshake timeout enforced when launching external TeX workers.
///
/// The first launch of a TeXpresso worker builds the LaTeX format before the handshake, which
/// takes several seconds. A worker that fails to start closes its socket and is noticed at once.
pub const DEFAULT_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(60);

/// Configuration for [`CheckpointedTexBackend`].
#[derive(Clone)]
pub struct TexBridgeConfig {
    /// Optional explicit path to the checkpointable XeTeX/Tectonic worker executable.
    ///
    /// When `None`, [`crate::WorkerLauncher`] falls back to:
    /// 1. `HLX_XETEX_BIN` environment variable,
    /// 2. `texpresso-xetex` on `PATH`,
    /// 3. sibling `texpresso-xetex` binary next to the current executable.
    pub worker_binary: Option<PathBuf>,
    /// Additional CLI arguments passed to the worker executable.
    pub worker_args: Vec<String>,
    /// Extra environment variables passed to the worker executable.
    pub worker_env: Vec<(String, String)>,
    /// Environment variable carrying the inherited Unix IPC socket FD number. TeXpresso workers
    /// always use `TEXPRESSO_FD`.
    pub ipc_env_var: String,
    /// Wire protocol spoken by the worker.
    pub handshake_mode: HandshakeMode,
    /// Maximum duration to wait for the startup IPC handshake (`TEXPRESSOS01` / `TEXPRESSOC01`).
    pub handshake_timeout: Duration,
    /// Maximum number of live sleeping snapshot processes (including Preamble Snapshot).
    pub max_snapshots: usize,
    /// Default page dimensions used when XDV specials do not specify `papersize`.
    pub default_page_size: Size,
    /// Default DVI/XDV `(h=0, v=0)` page origin offset in PDF points.
    pub page_origin_pt: (f64, f64),
    /// Grace period after `SIGTERM` before escalating to `SIGKILL` when reaping processes.
    pub termination_grace_period: Duration,
    /// Optional `.fmt` format search paths (`TEXFORMATS`).
    pub fmt_search_paths: Vec<PathBuf>,
    /// Optional extra TeX input search directories (`TEXINPUTS`).
    pub tex_inputs: Vec<PathBuf>,
    /// Optional `texmf.cnf` directory/file override (`TEXMFCNF`).
    pub texmf_cnf: Option<PathBuf>,
    /// Whether to pass `-interaction=nonstopmode` when launching a native worker. TeXpresso
    /// workers never stop for input.
    pub non_interactive: bool,
    /// Whether to pass `-synctex=1` when launching a native worker. TeXpresso workers always
    /// write SyncTeX.
    pub synctex: bool,
    /// Optional Tier 2 content-addressed package bundle provider (`hlx-vfs::BundleProvider`).
    pub bundle_provider: Option<Arc<dyn BundleProvider>>,
    /// Whether `TexAssetResolver` may search host system TeX trees (`ls-R` / `kpsewhich`).
    ///
    /// TeXpresso workers search the host tree themselves, so for them this only matters together
    /// with `texmf_roots` or `ls_r_paths`, for fonts, and for BibTeX and Biber: the backend runs
    /// the host's programs when the document asks for a `.bbl` file that the project doesn't have.
    pub allow_system_tex_search: bool,
    /// Explicit `texmf` root directories scanned for `ls-R` databases.
    pub texmf_roots: Vec<PathBuf>,
    /// Explicit `ls-R` database files loaded by `TexAssetResolver`.
    pub ls_r_paths: Vec<PathBuf>,
}

impl fmt::Debug for TexBridgeConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TexBridgeConfig")
            .field("worker_binary", &self.worker_binary)
            .field("worker_args", &self.worker_args)
            .field("worker_env", &self.worker_env)
            .field("ipc_env_var", &self.ipc_env_var)
            .field("handshake_mode", &self.handshake_mode)
            .field("handshake_timeout", &self.handshake_timeout)
            .field("max_snapshots", &self.max_snapshots)
            .field("default_page_size", &self.default_page_size)
            .field("page_origin_pt", &self.page_origin_pt)
            .field("termination_grace_period", &self.termination_grace_period)
            .field("fmt_search_paths", &self.fmt_search_paths)
            .field("tex_inputs", &self.tex_inputs)
            .field("texmf_cnf", &self.texmf_cnf)
            .field("non_interactive", &self.non_interactive)
            .field("synctex", &self.synctex)
            .field("has_bundle_provider", &self.bundle_provider.is_some())
            .field("allow_system_tex_search", &self.allow_system_tex_search)
            .field("texmf_roots", &self.texmf_roots)
            .field("ls_r_paths", &self.ls_r_paths)
            .finish()
    }
}

impl Default for TexBridgeConfig {
    fn default() -> Self {
        Self {
            worker_binary: None,
            worker_args: Vec::new(),
            worker_env: Vec::new(),
            ipc_env_var: "HLX_TEX_IPC_FD".to_owned(),
            handshake_mode: HandshakeMode::TeXpresso,
            handshake_timeout: DEFAULT_HANDSHAKE_TIMEOUT,
            max_snapshots: 16,
            default_page_size: Size::US_LETTER,
            page_origin_pt: (72.0, 72.0),
            termination_grace_period: Duration::from_millis(500),
            fmt_search_paths: Vec::new(),
            tex_inputs: Vec::new(),
            texmf_cnf: None,
            non_interactive: true,
            synctex: true,
            bundle_provider: None,
            allow_system_tex_search: true,
            texmf_roots: Vec::new(),
            ls_r_paths: Vec::new(),
        }
    }
}

impl TexBridgeConfig {
    /// Creates a configuration targeting `worker_binary` with recommended defaults.
    #[must_use]
    pub fn new(worker_binary: impl Into<PathBuf>) -> Self {
        Self {
            worker_binary: Some(worker_binary.into()),
            ..Self::default()
        }
    }
}

/// Diagnostic telemetry reported by [`CheckpointedTexBackend::last_run_stats`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TexCompileStats {
    /// Page count of the snapshot resumed for the last compilation (`None` if started fresh).
    pub resumed_from_snapshot: Option<u32>,
    /// 0-based page indices executed during the last compilation run.
    pub pages_executed_this_run: Vec<u32>,
    /// PIDs of snapshots terminated and reaped during the last invalidation cycle.
    pub snapshots_killed_last_invalidation: Vec<u32>,
    /// Total number of times a fresh root worker has been spawned.
    pub root_restarts: u64,
    /// Cumulative `GPIC` bounding box cache hits.
    pub pic_cache_hits: u64,
    /// Cumulative `GPIC` bounding box cache misses.
    pub pic_cache_misses: u64,
}

/// Checkpointed XeTeX/Tectonic backend (Track 2) implementing [`CompilerBackend`].
///
/// On Unix targets this coordinates copy-on-write `fork()` snapshots over a Unix domain socketpair
/// and streams XDV + SyncTeX into `hlx-scene::PageScene`s. On non-Unix targets it compiles cleanly
/// as a stub returning [`BackendError::UnsupportedPlatform`].
#[cfg(unix)]
#[derive(Debug)]
pub struct CheckpointedTexBackend {
    coordinator: crate::coordinator::SnapshotCoordinator,
}

#[cfg(unix)]
impl CheckpointedTexBackend {
    /// Constructs a new [`CheckpointedTexBackend`] using `config`.
    pub fn new(config: TexBridgeConfig) -> Result<Self, TexBridgeError> {
        Ok(Self {
            coordinator: crate::coordinator::SnapshotCoordinator::new(config),
        })
    }

    /// Returns the total number of live sleeping snapshots (including Preamble Snapshot).
    #[must_use]
    pub fn snapshot_count(&self) -> usize {
        self.coordinator.snapshot_count()
    }

    /// Returns `true` if a Preamble Snapshot is currently retained.
    #[must_use]
    pub fn has_preamble_snapshot(&self) -> bool {
        self.coordinator.has_preamble_snapshot()
    }

    /// Returns the OS PIDs of all currently retained snapshot processes.
    #[must_use]
    pub fn snapshot_pids(&self) -> Vec<u32> {
        self.coordinator.snapshot_pids()
    }

    /// Returns the completed page counts of all currently retained snapshots.
    #[must_use]
    pub fn snapshot_pages(&self) -> Vec<u32> {
        self.coordinator.snapshot_pages()
    }

    /// Returns execution and invalidation telemetry from the most recent compile call.
    #[must_use]
    pub fn last_run_stats(&self) -> &TexCompileStats {
        self.coordinator.last_run_stats()
    }

    /// Returns the registered [`ResourceRegistry`] containing fonts and images discovered in XDV.
    #[must_use]
    pub fn resources(&self) -> &ResourceRegistry {
        self.coordinator.resources()
    }
}

#[cfg(unix)]
impl CompilerBackend for CheckpointedTexBackend {
    fn open_root(&mut self, root_file: FileId, vfs: &Vfs) -> Result<(), BackendError> {
        self.coordinator
            .open_root(root_file, vfs)
            .map_err(TexBridgeError::into_backend_error)
    }

    fn notify_vfs_change(&mut self, changed_files: &[FileId], vfs: &Vfs) {
        self.coordinator.notify_vfs_change(changed_files, vfs);
    }

    fn notify_edit(&mut self, summary: &EditSummary, vfs: &Vfs) {
        self.coordinator.notify_edit(summary, vfs);
    }

    fn compile_viewport(
        &mut self,
        vfs: &Vfs,
        viewport_page: u32,
        cancel: &CancelToken,
    ) -> Result<CompileOutput, BackendError> {
        self.coordinator
            .compile(vfs, Some(viewport_page), cancel)
            .map_err(TexBridgeError::into_backend_error)
    }

    fn converge_background(
        &mut self,
        vfs: &Vfs,
        cancel: &CancelToken,
    ) -> Result<CompileOutput, BackendError> {
        self.coordinator
            .compile(vfs, None, cancel)
            .map_err(TexBridgeError::into_backend_error)
    }

    fn span_table(&self, file_id: FileId) -> Option<SpanTable> {
        self.coordinator.span_table(file_id)
    }

    fn line_index(&self, file_id: FileId) -> Option<LineIndex> {
        self.coordinator.line_index(file_id)
    }
}

/// Non-Unix stub for [`CheckpointedTexBackend`] returning [`BackendError::UnsupportedPlatform`].
#[cfg(not(unix))]
#[derive(Debug)]
pub struct CheckpointedTexBackend {
    _config: TexBridgeConfig,
    _stats: TexCompileStats,
    _resources: ResourceRegistry,
}

#[cfg(not(unix))]
impl CheckpointedTexBackend {
    /// Returns [`TexBridgeError::UnsupportedPlatform`] on non-Unix targets.
    pub fn new(_config: TexBridgeConfig) -> Result<Self, TexBridgeError> {
        Err(TexBridgeError::UnsupportedPlatform)
    }

    /// Always returns `0` on non-Unix targets.
    #[must_use]
    pub fn snapshot_count(&self) -> usize {
        0
    }

    /// Always returns `false` on non-Unix targets.
    #[must_use]
    pub fn has_preamble_snapshot(&self) -> bool {
        false
    }

    /// Always returns an empty list on non-Unix targets.
    #[must_use]
    pub fn snapshot_pids(&self) -> Vec<u32> {
        Vec::new()
    }

    /// Always returns an empty list on non-Unix targets.
    #[must_use]
    pub fn snapshot_pages(&self) -> Vec<u32> {
        Vec::new()
    }

    /// Returns empty telemetry on non-Unix targets.
    #[must_use]
    pub fn last_run_stats(&self) -> &TexCompileStats {
        &self._stats
    }

    /// Returns an empty [`ResourceRegistry`] on non-Unix targets.
    #[must_use]
    pub fn resources(&self) -> &ResourceRegistry {
        &self._resources
    }
}

#[cfg(not(unix))]
impl CompilerBackend for CheckpointedTexBackend {
    fn open_root(&mut self, _root_file: FileId, _vfs: &Vfs) -> Result<(), BackendError> {
        Err(TexBridgeError::UnsupportedPlatform.into_backend_error())
    }

    fn notify_vfs_change(&mut self, _changed_files: &[FileId], _vfs: &Vfs) {}

    fn compile_viewport(
        &mut self,
        _vfs: &Vfs,
        _viewport_page: u32,
        _cancel: &CancelToken,
    ) -> Result<CompileOutput, BackendError> {
        Err(TexBridgeError::UnsupportedPlatform.into_backend_error())
    }

    fn converge_background(
        &mut self,
        _vfs: &Vfs,
        _cancel: &CancelToken,
    ) -> Result<CompileOutput, BackendError> {
        Err(TexBridgeError::UnsupportedPlatform.into_backend_error())
    }
}
