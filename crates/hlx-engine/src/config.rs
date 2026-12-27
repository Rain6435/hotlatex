use hlx_backend::RustBackendConfig;
#[cfg(feature = "tex-bridge")]
use hlx_backend_tex::TexBridgeConfig;
use hlx_pdf_inc::PdfVersion;
use hlx_spatial::DEFAULT_DIRTY_PADDING_PT;

use crate::error::EngineError;

/// Configuration type for the checkpointed TeX/XeTeX worker backend.
#[cfg(feature = "tex-bridge")]
pub type TexWorkerConfig = TexBridgeConfig;

/// Default maximum number of incremental revisions before idle compaction triggers.
pub const DEFAULT_MAX_REVISIONS: u64 = 50;

/// Default ratio of dead (superseded) bytes to live bytes before idle compaction triggers.
pub const DEFAULT_MAX_DEAD_BYTE_RATIO: f32 = 2.0;

/// Default debounce delay (in milliseconds) before running background convergence.
pub const DEFAULT_DEBOUNCE_MS: u64 = 150;

/// Default anti-aliasing padding (in points) inflated around each emitted dirty rectangle.
pub const DEFAULT_DIRTY_RECT_PADDING_PT: f64 = DEFAULT_DIRTY_PADDING_PT;

/// Selects which compiler backend powers a [`crate::HotLatexEngine`].
#[derive(Debug, Clone, Default)]
#[allow(clippy::large_enum_variant)]
pub enum BackendKind {
    /// Pure-Rust incremental LaTeX backend with default settings.
    #[default]
    RustIncremental,
    /// Pure-Rust incremental LaTeX backend with explicit configuration.
    RustIncrementalWithConfig(RustBackendConfig),
    /// Checkpointed XeTeX/Tectonic worker backend (supported on Unix targets).
    #[cfg(feature = "tex-bridge")]
    CheckpointedTex(TexWorkerConfig),
}

/// Policy controlling automatic idle-time PDF session compaction.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CompactionPolicy {
    /// Trigger compaction when `revision_count >= max_revisions` (disabled if `0`).
    pub max_revisions: u64,
    /// Trigger compaction when `dead_bytes / live_bytes >= max_dead_byte_ratio` (disabled if `0.0`).
    pub max_dead_byte_ratio: f32,
}

impl Default for CompactionPolicy {
    fn default() -> Self {
        Self {
            max_revisions: DEFAULT_MAX_REVISIONS,
            max_dead_byte_ratio: DEFAULT_MAX_DEAD_BYTE_RATIO,
        }
    }
}

impl CompactionPolicy {
    /// Validates policy thresholds without panicking.
    pub fn validate(&self) -> Result<(), EngineError> {
        if !self.max_dead_byte_ratio.is_finite() || self.max_dead_byte_ratio < 0.0 {
            return Err(EngineError::InvalidConfig {
                reason: format!(
                    "max_dead_byte_ratio must be finite and non-negative, got {}",
                    self.max_dead_byte_ratio
                ),
            });
        }
        Ok(())
    }

    /// Returns `true` when the given live PDF session metrics exceed this compaction policy.
    #[must_use]
    pub fn should_compact(
        &self,
        revision_count: u64,
        total_bytes: usize,
        dead_bytes: usize,
    ) -> bool {
        if self.max_revisions > 0 && revision_count >= self.max_revisions {
            return true;
        }
        if self.max_dead_byte_ratio > 0.0 && dead_bytes > 0 {
            let live_bytes = total_bytes.saturating_sub(dead_bytes);
            if live_bytes == 0 {
                return true;
            }
            let ratio = (dead_bytes as f32) / (live_bytes as f32);
            if ratio >= self.max_dead_byte_ratio {
                return true;
            }
        }
        false
    }
}

/// Top-level configuration for [`crate::HotLatexEngine`].
#[derive(Debug, Clone)]
pub struct EngineConfig {
    /// Compiler backend implementation to instantiate.
    pub backend_kind: BackendKind,
    /// PDF header version emitted for Revision 0 and compacted live sessions.
    pub pdf_version: PdfVersion,
    /// Automatic idle-time compaction thresholds.
    pub compaction_policy: CompactionPolicy,
    /// Debounce delay in milliseconds before the background convergence pass starts.
    pub debounce_ms: u64,
    /// Padding in points added around each dirty rectangle.
    pub dirty_rect_padding_pt: f64,
    /// Optional deterministic 16-byte document creation seed for trailer `/ID`.
    ///
    /// When `None`, a deterministic seed is derived via `blake3` from the canonical root path.
    pub doc_seed: Option<[u8; 16]>,
    /// When `true` on native targets, spawns a dedicated background worker thread for
    /// non-blocking two-speed compilation. When `false` (default), compilation executes
    /// deterministically on the caller's thread via `compile_viewport_now()`,
    /// `drive_background_convergence()`, or `step_sync()`.
    pub enable_background_worker: bool,
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            backend_kind: BackendKind::default(),
            pdf_version: PdfVersion::Pdf20,
            compaction_policy: CompactionPolicy::default(),
            debounce_ms: DEFAULT_DEBOUNCE_MS,
            dirty_rect_padding_pt: DEFAULT_DIRTY_RECT_PADDING_PT,
            doc_seed: None,
            enable_background_worker: false,
        }
    }
}

impl EngineConfig {
    /// Validates all configuration parameters.
    pub fn validate(&self) -> Result<(), EngineError> {
        self.compaction_policy.validate()?;
        if !self.dirty_rect_padding_pt.is_finite() || self.dirty_rect_padding_pt < 0.0 {
            return Err(EngineError::InvalidConfig {
                reason: format!(
                    "dirty_rect_padding_pt must be finite and non-negative, got {}",
                    self.dirty_rect_padding_pt
                ),
            });
        }
        Ok(())
    }
}
