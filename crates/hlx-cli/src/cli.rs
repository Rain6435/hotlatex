use std::path::{Path, PathBuf};
use std::sync::Arc;

use clap::{Args, Parser, Subcommand, ValueEnum};
use hlx_backend::BackendError;
use hlx_backend_wasmtex::{ENGINE_DATE, ModuleCache, WasmTexBackend, WasmTexConfig, WasmTexError};
use hlx_engine::{
    BackendKind, CompactionPolicy, EngineConfig, ExportProfile, HotLatexEngine, TexWorkerConfig,
};

use crate::error::CliError;
use crate::tex_files::TexFiles;

/// Directory with the files for `--backend wasmtex`.
const TEX_DIR_ENV: &str = "HLX_TEX_DIR";
/// Seconds since 1970, as used by other tools for reproducible builds.
const DATE_ENV: &str = "SOURCE_DATE_EPOCH";

/// Command-line interface for the `hotlatex` (`hlx`) incremental LaTeX-to-PDF engine.
#[derive(Debug, Parser)]
#[command(
    name = "hlx",
    version,
    about = "Hot-reloading incremental LaTeX-to-PDF engine CLI"
)]
pub struct Cli {
    /// Subcommand to execute.
    #[command(subcommand)]
    pub command: Command,
}

/// Compiler backend selection for CLI commands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum BackendArg {
    /// Full LaTeX, or the pure-Rust backend while the TeX files cannot be downloaded.
    Auto,
    /// Pure-Rust incremental LaTeX backend (`hlx-backend`).
    Rust,
    /// Checkpointed XeTeX/Tectonic worker backend (`hlx-backend-tex`).
    Tex,
    /// Full LaTeX with pdfTeX, LuaHBTeX or XeTeX in WebAssembly, without an installed TeX (`hlx-backend-wasmtex`).
    #[value(name = "wasmtex")]
    WasmTex,
}

/// Compiler backend and where it finds its files.
#[derive(Debug, Clone, Args)]
pub struct BackendArgs {
    /// Compiler backend to use.
    #[arg(long, value_enum, default_value_t = BackendArg::Auto)]
    pub backend: BackendArg,
    /// Path to the checkpointable XeTeX/Tectonic worker binary (used with `--backend tex`).
    #[arg(long = "xetex-bin")]
    pub xetex_bin: Option<PathBuf>,
    /// Directory with the TeX files built by `tools/xetex-wasm` and `tools/pdftex-wasm`, for full LaTeX.
    /// The default is the environment variable HLX_TEX_DIR. Without either, the files that a document needs
    /// are downloaded from HLX_TEX_URL, which has a default, too, and kept in HLX_TEX_CACHE or the cache
    /// folder of the user. An empty HLX_TEX_URL turns this off.
    #[arg(long = "tex-dir")]
    pub tex_dir: Option<PathBuf>,
}

/// Target PDF export compliance profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ProfileArg {
    /// Clean ISO 32000-2 (PDF 2.0) single-xref export.
    #[value(name = "standard")]
    Standard,
    /// Archival PDF/A-4 (ISO 19005-4).
    #[value(name = "pdf-a4")]
    PdfA4,
    /// Accessible Tagged PDF/UA-2 (ISO 14289-2).
    #[value(name = "pdf-ua2")]
    PdfUa2,
    /// Dual-conformance PDF/A-4 + PDF/UA-2.
    #[value(name = "pdf-a4-ua2")]
    PdfA4Ua2,
}

impl ProfileArg {
    /// Converts this CLI flag value into an [`ExportProfile`].
    #[must_use]
    pub const fn into_export_profile(self) -> ExportProfile {
        match self {
            Self::Standard => ExportProfile::StandardPdf20,
            Self::PdfA4 => ExportProfile::PdfA4,
            Self::PdfUa2 => ExportProfile::PdfUA2,
            Self::PdfA4Ua2 => ExportProfile::PdfA4AndUA2,
        }
    }

    /// Returns the canonical CLI name for this profile.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Standard => "standard",
            Self::PdfA4 => "pdf-a4",
            Self::PdfUa2 => "pdf-ua2",
            Self::PdfA4Ua2 => "pdf-a4-ua2",
        }
    }
}

/// Supported `hlx` subcommands.
#[derive(Debug, Subcommand)]
pub enum Command {
    /// Compile a LaTeX file to a PDF.
    Compile {
        /// Path to the root `.tex` file.
        input: PathBuf,
        /// Destination PDF path (defaults to `<input_stem>.pdf`).
        #[arg(short = 'o', long = "output")]
        output: Option<PathBuf>,
        /// Compiler backend to use.
        #[command(flatten)]
        backend: BackendArgs,
    },
    /// Watch a LaTeX project and stream append-only incremental PDF revisions to disk.
    Watch {
        /// Path to the root `.tex` file.
        input: PathBuf,
        /// Destination PDF path (defaults to `<input_stem>.pdf`).
        #[arg(short = 'o', long = "output")]
        output: Option<PathBuf>,
        /// Compiler backend to use.
        #[command(flatten)]
        backend: BackendArgs,
        /// 1-based page number prioritized for fast-path viewport updates.
        #[arg(long = "viewport-page", default_value_t = 1)]
        viewport_page: u32,
    },
    /// Compile and export a compacted, standards-compliant PDF 2.0 document.
    Export {
        /// Path to the root `.tex` file.
        input: PathBuf,
        /// Destination PDF path.
        #[arg(short = 'o', long = "output")]
        output: PathBuf,
        /// Target PDF compliance profile.
        #[arg(long, value_enum, default_value_t = ProfileArg::Standard)]
        profile: ProfileArg,
        /// Document title metadata (required for `pdf-ua2` and `pdf-a4-ua2`).
        #[arg(long)]
        title: Option<String>,
        /// Document author metadata.
        #[arg(long)]
        author: Option<String>,
        /// Document subject metadata.
        #[arg(long)]
        subject: Option<String>,
        /// BCP 47 primary natural language tag (required for `pdf-ua2` and `pdf-a4-ua2`).
        #[arg(long, default_value = "en-US")]
        lang: String,
        /// Compiler backend to use.
        #[command(flatten)]
        backend: BackendArgs,
    },
    /// Benchmark cold compile, warm single-word edit, patch size, and spatial sync latency.
    Bench {
        /// Path to the root `.tex` file.
        input: PathBuf,
        /// Number of warm edit iterations to measure.
        #[arg(long, default_value_t = 20, value_parser = parse_positive_usize)]
        iterations: usize,
        /// Compiler backend to use.
        #[command(flatten)]
        backend: BackendArgs,
    },
    /// Download TeX files ahead of time (for a single document, or the whole set when omitted).
    Fetch {
        /// Optional path to a root `.tex` file whose needed TeX files should be downloaded.
        input: Option<PathBuf>,
        /// Compiler backend options (used when fetching files for a document).
        #[command(flatten)]
        backend: BackendArgs,
    },
    /// Manage the local TeX file download cache.
    Cache {
        /// Cache subcommand to execute.
        #[command(subcommand)]
        command: CacheCommand,
    },
}

/// Subcommands under `hlx cache`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Subcommand)]
pub enum CacheCommand {
    /// Remove all downloaded TeX files from the cache directory.
    #[command(alias = "clean")]
    Clear,
}

fn parse_positive_usize(raw: &str) -> Result<usize, String> {
    let val = raw
        .parse::<usize>()
        .map_err(|_| format!("`{raw}` is not a valid positive integer"))?;
    if val == 0 {
        return Err("iterations must be at least 1".to_owned());
    }
    Ok(val)
}

/// Creates an engine with the backend that was asked for, and tells which one it is.
pub(crate) fn new_engine(
    args: &BackendArgs,
    compaction_policy: CompactionPolicy,
    doc_seed: Option<[u8; 16]>,
) -> Result<(HotLatexEngine, BackendArg), CliError> {
    let mut config = EngineConfig {
        compaction_policy,
        doc_seed,
        enable_background_worker: false,
        ..EngineConfig::default()
    };
    let mut kind = args.backend;
    if matches!(kind, BackendArg::Auto | BackendArg::WasmTex) {
        match wasm_tex_backend(args.tex_dir.as_deref()) {
            Ok(backend) => {
                let engine = HotLatexEngine::with_backend(config, Box::new(backend))?;
                return Ok((engine, BackendArg::WasmTex));
            }
            Err(CliError::TexFiles { reason }) if kind == BackendArg::Auto => {
                eprintln!(
                    "warning: full LaTeX is not available: {reason}. The built-in engine is used \
                     instead. It knows only a part of LaTeX, so pages can look wrong."
                );
                kind = BackendArg::Rust;
            }
            Err(error) => return Err(error),
        }
    }
    if kind == BackendArg::Tex {
        let worker = match &args.xetex_bin {
            Some(bin) => TexWorkerConfig::new(bin),
            None => TexWorkerConfig::default(),
        };
        config.backend_kind = BackendKind::CheckpointedTex(worker);
    }
    Ok((HotLatexEngine::new(config)?, kind))
}

fn wasm_tex_backend(directory: Option<&Path>) -> Result<WasmTexBackend, CliError> {
    let directory = directory
        .map(Path::to_path_buf)
        .or_else(|| std::env::var_os(TEX_DIR_ENV).map(PathBuf::from));
    let downloads = directory.is_none();
    let mut config = match directory {
        Some(directory) => WasmTexConfig::new(directory),
        None => WasmTexConfig::with_bundle(Arc::new(TexFiles::from_environment()?)),
    };
    config.module_cache = ModuleCache::User;
    config.date = match std::env::var(DATE_ENV) {
        Ok(date) => date.parse().map_err(|_| CliError::InvalidArgument {
            reason: format!("{DATE_ENV} is not a number of seconds: `{date}`"),
        })?,
        Err(_) => local_time(),
    };
    WasmTexBackend::new(config).map_err(|error| match error {
        WasmTexError::BundleIo { .. }
        | WasmTexError::BundleFileMissing { .. }
        | WasmTexError::BundleCorrupt { .. }
            if downloads =>
        {
            CliError::TexFiles {
                reason: error.to_string(),
            }
        }
        error => hlx_engine::EngineError::from(BackendError::from(error)).into(),
    })
}

/// The time on the user's clock, as the engines, which know no time zones, print it.
fn local_time() -> u64 {
    let now = chrono::Local::now().naive_local();
    u64::try_from(now.and_utc().timestamp()).unwrap_or(ENGINE_DATE)
}

pub(crate) fn default_output_path(input: &Path) -> PathBuf {
    input.with_extension("pdf")
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::*;

    #[test]
    fn parses_fetch_all_and_fetch_document() {
        let cli = Cli::try_parse_from(["hlx", "fetch"]).unwrap();
        assert!(matches!(cli.command, Command::Fetch { input: None, .. }));

        let cli = Cli::try_parse_from(["hlx", "fetch", "paper.tex"]).unwrap();
        match cli.command {
            Command::Fetch { input, .. } => assert_eq!(input, Some(PathBuf::from("paper.tex"))),
            other => panic!("unexpected command: {other:?}"),
        }
    }

    #[test]
    fn parses_cache_clear_and_clean_alias() {
        for sub in ["clear", "clean"] {
            let cli = Cli::try_parse_from(["hlx", "cache", sub]).unwrap();
            assert!(matches!(
                cli.command,
                Command::Cache {
                    command: CacheCommand::Clear
                }
            ));
        }
    }
}
