//! 3-tier TeX asset & bundle resolution (`TexAssetResolver`) and pure-Rust `ls-R` index parser.
//!
//! Resolution order for worker `OPEN(path, "r", file_id)` requests:
//! 1. `hlx-vfs` dirty overlays, mounted project files, and `FileProvider`.
//! 2. Configured `hlx-vfs::BundleProvider` (either attached to `Vfs` or `TexBridgeConfig`).
//! 3. System TeX search (cached pure-Rust `ls-R` index + cached `kpsewhich` fallback) when
//!    `allow_system_tex_search = true`.
//! 4. Returns `None` so the coordinator replies `PASS` cleanly.

#![forbid(unsafe_code)]

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use hlx_scene::Size;
use hlx_vfs::{BundleProvider, ContentHash, FileId, ResolutionTier, Vfs, normalize_virtual_path};

use crate::backend::TexBridgeConfig;
use crate::dvips::PageProgram;
use crate::fonts::{FontFiles, FontLoader, Loaded, MapEntry, OutlineFont, TexFont};
use crate::postscript::FigureFonts;
use crate::protocol::HandshakeMode;

/// Resolution tier that supplied an asset to the TeX worker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AssetTier {
    /// Tier 1: `hlx-vfs` dirty overlay, mounted project file, or `FileProvider`.
    Vfs {
        /// Optional `FileId` if interned in `Vfs`.
        file_id: Option<FileId>,
        /// Underlying `hlx-vfs` resolution tier (`Overlay` or `Mounted`).
        vfs_tier: ResolutionTier,
    },
    /// Tier 2: Content-addressed `hlx-vfs::BundleProvider`.
    Bundle {
        /// Canonical bundle path that matched.
        canonical_path: String,
    },
    /// Tier 3: System TeX tree (`ls-R` database or `kpsewhich` fallback).
    SystemTex {
        /// Resolved filesystem path on disk.
        fs_path: PathBuf,
    },
}

/// Asset bytes and metadata resolved by [`TexAssetResolver`].
#[derive(Debug, Clone)]
pub struct ResolvedAsset {
    /// Shared byte payload.
    pub bytes: Arc<[u8]>,
    /// BLAKE3 content hash of `bytes`.
    pub hash: ContentHash,
    /// Resolution tier that provided the asset.
    pub tier: AssetTier,
    /// Whether the asset looks like TeX source (`.tex` / `.ltx`).
    pub is_tex: bool,
}

/// Pure-Rust in-memory index parsed from a TeX `ls-R` filename database.
#[derive(Debug, Clone, Default)]
pub struct LsRDatabase {
    texmf_root: PathBuf,
    by_relative_path: HashMap<String, PathBuf>,
    by_basename: HashMap<String, Vec<PathBuf>>,
    entry_count: usize,
}

impl LsRDatabase {
    /// Parses a TeX `ls-R` database text anchored at `texmf_root`.
    #[must_use]
    pub fn parse(contents: &str, texmf_root: impl Into<PathBuf>) -> Self {
        let texmf_root = texmf_root.into();
        let mut by_relative_path: HashMap<String, PathBuf> = HashMap::new();
        let mut by_basename: HashMap<String, Vec<PathBuf>> = HashMap::new();
        let mut current_dir = String::new();
        let mut entry_count = 0usize;

        for raw_line in contents.lines() {
            let line = raw_line.trim();
            if line.is_empty() || line.starts_with('%') {
                continue;
            }
            if let Some(dir_header) = line.strip_suffix(':') {
                current_dir = normalize_ls_r_dir(dir_header);
                continue;
            }

            // Skip subdirectory markers or control entries.
            if line.ends_with('/') {
                continue;
            }

            let file_name = line.trim_start_matches("./");
            if file_name.is_empty() {
                continue;
            }

            let rel_path = if current_dir.is_empty() {
                file_name.to_owned()
            } else {
                format!("{current_dir}/{file_name}")
            };

            let full_path = texmf_root.join(&rel_path);
            let basename = file_name.rsplit('/').next().unwrap_or(file_name).to_owned();

            by_relative_path
                .entry(rel_path)
                .or_insert_with(|| full_path.clone());
            by_basename.entry(basename).or_default().push(full_path);
            entry_count = entry_count.saturating_add(1);
        }

        Self {
            texmf_root,
            by_relative_path,
            by_basename,
            entry_count,
        }
    }

    /// Reads and parses an `ls-R` file on disk anchored at `texmf_root`.
    pub fn from_file(ls_r_path: &Path, texmf_root: impl Into<PathBuf>) -> io::Result<Self> {
        let contents = std::fs::read_to_string(ls_r_path)?;
        Ok(Self::parse(&contents, texmf_root))
    }

    /// Returns the root `texmf` directory associated with this `ls-R` database.
    #[must_use]
    pub fn texmf_root(&self) -> &Path {
        &self.texmf_root
    }

    /// Returns the total number of indexed file entries.
    #[must_use]
    pub const fn entry_count(&self) -> usize {
        self.entry_count
    }

    /// Resolves a TeX logical path (e.g. `amsmath.sty` or `tex/latex/amsmath/amsmath.sty`) to an
    /// existing file on disk.
    #[must_use]
    pub fn resolve(&self, query: &str) -> Option<PathBuf> {
        let normalized = normalize_query_path(query);
        if normalized.is_empty() {
            return None;
        }

        if let Some(exact) = self.by_relative_path.get(&normalized)
            && exact.is_file()
        {
            return Some(exact.clone());
        }

        let basename = normalized.rsplit('/').next().unwrap_or(&normalized);
        let candidates = self.by_basename.get(basename)?;

        if normalized.contains('/') {
            let suffix = format!("/{normalized}");
            for cand in candidates {
                let s = cand.to_string_lossy();
                let s_norm = s.replace('\\', "/");
                if (s_norm.ends_with(&suffix) || s_norm == normalized) && cand.is_file() {
                    return Some(cand.clone());
                }
            }
        }

        candidates.iter().find(|cand| cand.is_file()).cloned()
    }
}

/// 3-tier TeX asset and bundle resolver used on worker `OPEN(path, "r", ...)` requests and
/// `SPIC`/`GPIC` hashing.
#[derive(Clone)]
pub struct TexAssetResolver {
    config_bundle_provider: Option<Arc<dyn BundleProvider>>,
    allow_system_tex_search: bool,
    /// Directories searched on behalf of a worker that ignores `TEXINPUTS`.
    tex_inputs: Vec<PathBuf>,
    configured_texmf_roots: Vec<PathBuf>,
    configured_ls_r_paths: Vec<PathBuf>,
    system_index_loaded: bool,
    ls_r_databases: Vec<LsRDatabase>,
    kpsewhich_checked: bool,
    kpsewhich_bin: Option<PathBuf>,
    kpsewhich_cache: BTreeMap<String, Option<PathBuf>>,
    system_file_cache: BTreeMap<PathBuf, (ContentHash, Arc<[u8]>)>,
    /// Whether fonts may be looked up in the host's TeX tree. Unlike other files, the worker does
    /// not hand over their contents, so this holds for TeXpresso workers too.
    allow_font_search: bool,
    /// Environment of the worker, so that `kpsewhich` searches the same trees.
    kpsewhich_env: Vec<(String, String)>,
    fonts: FontLoader,
    image_data: BTreeMap<ContentHash, Arc<[u8]>>,
    /// PostScript figures by the hash of their files.
    figures: BTreeMap<ContentHash, Option<ConvertedFigure>>,
}

/// PostScript figure that is a PDF file now.
#[derive(Debug, Clone)]
pub(crate) struct ConvertedFigure {
    pub(crate) hash: ContentHash,
    pub(crate) bounding_box: [f64; 4],
    pub(crate) warnings: Vec<String>,
}

impl std::fmt::Debug for TexAssetResolver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TexAssetResolver")
            .field("has_config_bundle", &self.config_bundle_provider.is_some())
            .field("allow_system_tex_search", &self.allow_system_tex_search)
            .field("ls_r_db_count", &self.ls_r_databases.len())
            .field("system_file_cache_len", &self.system_file_cache.len())
            .finish()
    }
}

impl TexAssetResolver {
    /// Creates a [`TexAssetResolver`] from `config`.
    #[must_use]
    pub fn from_config(config: &TexBridgeConfig) -> Self {
        // A TeXpresso worker finds host files itself, with a better ranking of duplicates.
        let worker_searches_host = config.handshake_mode == HandshakeMode::TeXpresso;
        let has_explicit_tree = !config.texmf_roots.is_empty() || !config.ls_r_paths.is_empty();
        Self {
            config_bundle_provider: config.bundle_provider.clone(),
            allow_system_tex_search: config.allow_system_tex_search
                && (has_explicit_tree || !worker_searches_host),
            tex_inputs: if worker_searches_host {
                config.tex_inputs.clone()
            } else {
                Vec::new()
            },
            configured_texmf_roots: config.texmf_roots.clone(),
            configured_ls_r_paths: config.ls_r_paths.clone(),
            system_index_loaded: false,
            ls_r_databases: Vec::new(),
            kpsewhich_checked: false,
            kpsewhich_bin: None,
            kpsewhich_cache: BTreeMap::new(),
            system_file_cache: BTreeMap::new(),
            allow_font_search: config.allow_system_tex_search,
            kpsewhich_env: tex_search_env(config),
            fonts: FontLoader::default(),
            image_data: BTreeMap::new(),
            figures: BTreeMap::new(),
        }
    }

    /// Loads the OpenType font that XDV refers to by `path`.
    pub(crate) fn load_native_font(
        &mut self,
        path: &str,
        index: u32,
        vfs: &Vfs,
    ) -> Loaded<OutlineFont> {
        self.with_fonts(vfs, |fonts, files| fonts.load_native(path, index, files))
    }

    /// Loads the TeX font `name`, or returns `None` when its metrics are missing.
    pub(crate) fn load_tex_font(&mut self, name: &str, vfs: &Vfs) -> Option<Loaded<TexFont>> {
        self.with_fonts(vfs, |fonts, files| fonts.load_tex(name, files))
    }

    /// Loads a TeX font whose outlines the engine has already looked up.
    pub(crate) fn load_mapped_font(
        &mut self,
        name: &str,
        entry: &MapEntry,
        vfs: &Vfs,
    ) -> Option<Loaded<TexFont>> {
        self.with_fonts(vfs, |fonts, files| fonts.load_mapped(name, entry, files))
    }

    /// Returns the OpenType bytes to embed for every font loaded so far, keyed by content hash.
    #[must_use]
    pub const fn font_data(&self) -> &BTreeMap<ContentHash, Arc<[u8]>> {
        self.fonts.data()
    }

    /// Reads a picture and keeps its bytes for [`Self::image_data`].
    pub(crate) fn load_picture(&mut self, path: &str, vfs: &Vfs) -> Option<ResolvedAsset> {
        let asset = self.resolve_read(path, None, vfs)?;
        self.image_data.insert(asset.hash, Arc::clone(&asset.bytes));
        Some(asset)
    }

    /// Reads a PostScript figure and keeps it as a PDF file, or returns `None` if there is none.
    pub(crate) fn load_postscript(&mut self, path: &str, vfs: &Vfs) -> Option<ConvertedFigure> {
        let asset = self.resolve_read(path, None, vfs)?;
        if let Some(known) = self.figures.get(&asset.hash) {
            return known.clone();
        }
        let mut files = ResolverFontFiles {
            resolver: self,
            vfs,
        };
        let fonts = FigureFonts(RefCell::new(&mut files));
        let figure = hlx_ps::convert(&asset.bytes, &fonts).ok();
        let figure = figure.map(|figure| ConvertedFigure {
            hash: self.add_picture(figure.pdf),
            bounding_box: figure.bounding_box,
            warnings: figure.warnings,
        });
        self.figures.insert(asset.hash, figure.clone());
        figure
    }

    /// Runs the program of a page.
    pub(crate) fn run_page(
        &mut self,
        program: &[u8],
        page: &PageProgram,
        size: Size,
        vfs: &Vfs,
    ) -> hlx_ps::Page {
        let mut files = ResolverFontFiles {
            resolver: self,
            vfs,
        };
        let fonts = FigureFonts(RefCell::new(&mut files));
        hlx_ps::run_page(program, [size.width, size.height], &page.fonts(&fonts))
    }

    /// Keeps a picture that was made from specials.
    pub(crate) fn add_picture(&mut self, bytes: Vec<u8>) -> ContentHash {
        let hash = ContentHash::hash_bytes(&bytes);
        self.image_data
            .entry(hash)
            .or_insert_with(|| Arc::from(bytes));
        hash
    }

    /// Returns the files of all pictures loaded so far, keyed by content hash.
    #[must_use]
    pub const fn image_data(&self) -> &BTreeMap<ContentHash, Arc<[u8]>> {
        &self.image_data
    }

    /// Drops loaded fonts, so that changed project files are read again.
    pub(crate) fn forget_fonts(&mut self) {
        self.fonts = FontLoader::default();
    }

    fn with_fonts<T>(
        &mut self,
        vfs: &Vfs,
        load: impl FnOnce(&mut FontLoader, &mut dyn FontFiles) -> T,
    ) -> T {
        let mut fonts = std::mem::take(&mut self.fonts);
        let mut files = ResolverFontFiles {
            resolver: self,
            vfs,
        };
        let loaded = load(&mut fonts, &mut files);
        self.fonts = fonts;
        loaded
    }

    /// Finds a font file with `kpsewhich`, which knows the search order of the TeX tree.
    fn find_host_font_file(&mut self, name: &str) -> Option<Arc<[u8]>> {
        if !self.allow_font_search || name.contains(['/', '\\']) {
            return None;
        }
        let path = match self.kpsewhich_cache.get(name) {
            Some(cached) => cached.clone(),
            None => {
                let bin =
                    ensure_kpsewhich_bin(&mut self.kpsewhich_checked, &mut self.kpsewhich_bin);
                let found = bin.and_then(|bin| run_kpsewhich(&bin, name, &self.kpsewhich_env));
                self.kpsewhich_cache.insert(name.to_owned(), found.clone());
                found
            }
        };
        self.read_system_file_cached(&path?).map(|(_, bytes)| bytes)
    }

    /// Resolves `raw_path` across Tier 1 (`hlx-vfs`), Tier 2 (`BundleProvider`), and Tier 3
    /// (system `ls-R` / cached `kpsewhich` when `allow_system_tex_search` is enabled).
    pub fn resolve_read(
        &mut self,
        raw_path: &str,
        root_file: Option<FileId>,
        vfs: &Vfs,
    ) -> Option<ResolvedAsset> {
        let is_tex = is_tex_path(raw_path);
        let candidates = build_candidate_paths(raw_path, root_file, vfs);

        // Tier 1: `hlx-vfs` dirty overlays, mounted project files, and `FileProvider`.
        let mut vfs_bundle_hit: Option<(ContentHash, Arc<[u8]>, String)> = None;
        for cand in &candidates {
            if let Ok(Some(resolved)) = vfs.resolve_path(cand) {
                if resolved.tier != ResolutionTier::Bundle {
                    return Some(ResolvedAsset {
                        bytes: resolved.bytes,
                        hash: resolved.hash,
                        tier: AssetTier::Vfs {
                            file_id: resolved.file_id,
                            vfs_tier: resolved.tier,
                        },
                        is_tex,
                    });
                }
                if vfs_bundle_hit.is_none() {
                    vfs_bundle_hit = Some((resolved.hash, resolved.bytes, cand.clone()));
                }
            }
        }

        // Check direct match against `root_file` if worker opened by basename/suffix.
        if let Some(root_fid) = root_file
            && let Ok(root_path) = vfs.path(root_fid)
        {
            let trimmed = normalize_query_path(raw_path);
            if !trimmed.is_empty()
                && (root_path == trimmed || root_path.ends_with(&format!("/{trimmed}")))
                && let Ok(resolved) = vfs.read(root_fid)
                && resolved.tier != ResolutionTier::Bundle
            {
                return Some(ResolvedAsset {
                    bytes: resolved.bytes,
                    hash: resolved.hash,
                    tier: AssetTier::Vfs {
                        file_id: Some(root_fid),
                        vfs_tier: resolved.tier,
                    },
                    is_tex,
                });
            }
        }

        // Tier 2: Configured `hlx-vfs::BundleProvider` (attached to `Vfs` or `TexBridgeConfig`).
        if let Some((hash, bytes, canonical_path)) = vfs_bundle_hit {
            return Some(ResolvedAsset {
                bytes,
                hash,
                tier: AssetTier::Bundle { canonical_path },
                is_tex,
            });
        }
        if let Some(bundle) = &self.config_bundle_provider {
            for cand in &candidates {
                // Bundles have no root directory, so absolute paths of their engine lose the slash.
                if let Ok(canonical) = normalize_virtual_path(cand.trim_start_matches('/'))
                    && let Ok(Some((hash, bytes))) = bundle.read_file(&canonical)
                {
                    return Some(ResolvedAsset {
                        bytes,
                        hash,
                        tier: AssetTier::Bundle {
                            canonical_path: canonical,
                        },
                        is_tex,
                    });
                }
            }
        }

        let query = normalize_query_path(raw_path);
        let input = self.tex_inputs.iter().map(|dir| dir.join(&query));
        if !query.is_empty()
            && let Some(fs_path) = input.into_iter().find(|path| path.is_file())
            && let Some((hash, bytes)) = self.read_system_file_cached(&fs_path)
        {
            return Some(ResolvedAsset {
                bytes,
                hash,
                tier: AssetTier::SystemTex { fs_path },
                is_tex,
            });
        }

        // Tier 3: System TeX search via pure-Rust `ls-R` database and cached `kpsewhich`.
        if self.allow_system_tex_search
            && let Some((fs_path, hash, bytes)) = self.resolve_system_tex(raw_path)
        {
            return Some(ResolvedAsset {
                bytes,
                hash,
                tier: AssetTier::SystemTex { fs_path },
                is_tex,
            });
        }

        None
    }

    /// Computes the effective [`ContentHash`] for `raw_path` across all active resolution tiers,
    /// falling back to hashing the path bytes when the asset is not found.
    pub fn content_hash_for_path(
        &mut self,
        raw_path: &str,
        root_file: Option<FileId>,
        vfs: &Vfs,
    ) -> ContentHash {
        if let Some(resolved) = self.resolve_read(raw_path, root_file, vfs) {
            return resolved.hash;
        }
        ContentHash::hash_bytes(raw_path.as_bytes())
    }

    /// Returns the number of loaded `ls-R` databases.
    #[must_use]
    pub fn ls_r_database_count(&self) -> usize {
        self.ls_r_databases.len()
    }

    /// Ensures configured and discovered `ls-R` databases are loaded (at most once).
    pub fn ensure_system_index_loaded(&mut self) {
        if self.system_index_loaded || !self.allow_system_tex_search {
            return;
        }
        self.system_index_loaded = true;

        let explicit_ls_r = self.configured_ls_r_paths.clone();
        for ls_r_path in explicit_ls_r {
            if let Some(root) = ls_r_path.parent()
                && let Ok(db) = LsRDatabase::from_file(&ls_r_path, root)
            {
                self.ls_r_databases.push(db);
            }
        }

        let explicit_roots = self.configured_texmf_roots.clone();
        for root in explicit_roots {
            let ls_r_path = root.join("ls-R");
            if ls_r_path.is_file()
                && let Ok(db) = LsRDatabase::from_file(&ls_r_path, &root)
            {
                self.ls_r_databases.push(db);
            }
        }

        // Only auto-probe host TeX Live trees when no explicit roots/ls-R paths were supplied.
        if self.ls_r_databases.is_empty()
            && self.configured_ls_r_paths.is_empty()
            && self.configured_texmf_roots.is_empty()
        {
            for root in
                discover_system_texmf_roots(&mut self.kpsewhich_checked, &mut self.kpsewhich_bin)
            {
                let ls_r_path = root.join("ls-R");
                if ls_r_path.is_file()
                    && let Ok(db) = LsRDatabase::from_file(&ls_r_path, &root)
                {
                    self.ls_r_databases.push(db);
                }
            }
        }
    }

    fn resolve_system_tex(&mut self, raw_path: &str) -> Option<(PathBuf, ContentHash, Arc<[u8]>)> {
        self.ensure_system_index_loaded();

        let query = normalize_query_path(raw_path);
        if query.is_empty() {
            return None;
        }

        if let Some(fs_path) = self.ls_r_databases.iter().find_map(|db| db.resolve(&query))
            && let Some((hash, bytes)) = self.read_system_file_cached(&fs_path)
        {
            return Some((fs_path, hash, bytes));
        }

        // Cached `kpsewhich` fallback (runs at most once per unique unknown query, and never if
        // `kpsewhich` is unavailable on PATH).
        if let Some(cached) = self.kpsewhich_cache.get(&query).cloned() {
            let fs_path = cached?;
            let (hash, bytes) = self.read_system_file_cached(&fs_path)?;
            return Some((fs_path, hash, bytes));
        }

        let kpsewhich = ensure_kpsewhich_bin(&mut self.kpsewhich_checked, &mut self.kpsewhich_bin);
        let found = kpsewhich.and_then(|bin| run_kpsewhich(&bin, &query, &self.kpsewhich_env));
        self.kpsewhich_cache.insert(query, found.clone());
        let fs_path = found?;
        let (hash, bytes) = self.read_system_file_cached(&fs_path)?;
        Some((fs_path, hash, bytes))
    }

    fn read_system_file_cached(&mut self, fs_path: &Path) -> Option<(ContentHash, Arc<[u8]>)> {
        if let Some(cached) = self.system_file_cache.get(fs_path) {
            return Some((cached.0, Arc::clone(&cached.1)));
        }
        let raw = std::fs::read(fs_path).ok()?;
        let bytes: Arc<[u8]> = Arc::from(raw);
        let hash = ContentHash::hash_bytes(&bytes);
        self.system_file_cache
            .insert(fs_path.to_path_buf(), (hash, Arc::clone(&bytes)));
        Some((hash, bytes))
    }
}

/// Gives the font loader access to every tier of a [`TexAssetResolver`].
struct ResolverFontFiles<'a> {
    resolver: &'a mut TexAssetResolver,
    vfs: &'a Vfs,
}

impl FontFiles for ResolverFontFiles<'_> {
    fn find(&mut self, name: &str) -> Option<Arc<[u8]>> {
        if let Some(asset) = self.resolver.resolve_read(name, None, self.vfs) {
            return Some(asset.bytes);
        }
        self.resolver.find_host_font_file(name)
    }

    fn read_path(&mut self, path: &str) -> Option<Arc<[u8]>> {
        // Workers ask for project files first, and otherwise read paths relative to the directory
        // that they share with this process.
        if let Some(asset) = self.resolver.resolve_read(path, None, self.vfs) {
            return Some(asset.bytes);
        }
        if path.contains('/') {
            let found = self.resolver.read_system_file_cached(Path::new(path));
            return found.map(|(_, bytes)| bytes);
        }
        // TeXpresso workers leave out the directory and extension of fonts in the TeX tree.
        ["", ".otf", ".ttf", ".ttc", ".pfb"]
            .iter()
            .find_map(|extension| self.find(&format!("{path}{extension}")))
    }
}

pub(crate) fn tex_search_env(config: &TexBridgeConfig) -> Vec<(String, String)> {
    let mut env = Vec::new();
    if let Some(cnf) = &config.texmf_cnf {
        env.push(("TEXMFCNF".to_owned(), cnf.to_string_lossy().into_owned()));
    }
    env.extend(config.worker_env.iter().cloned());
    env
}

fn normalize_ls_r_dir(raw: &str) -> String {
    let trimmed = raw.trim().replace('\\', "/");
    let stripped = trimmed
        .strip_prefix("./")
        .unwrap_or(&trimmed)
        .trim_matches('/');
    if stripped == "." {
        String::new()
    } else {
        stripped.to_owned()
    }
}

fn normalize_query_path(raw: &str) -> String {
    let replaced = raw.trim().replace('\\', "/");
    replaced
        .strip_prefix("./")
        .unwrap_or(&replaced)
        .trim_start_matches('/')
        .to_owned()
}

fn is_tex_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower.ends_with(".tex") || lower.ends_with(".ltx")
}

fn build_candidate_paths(raw_path: &str, root_file: Option<FileId>, vfs: &Vfs) -> Vec<String> {
    let mut candidates = Vec::new();
    let trimmed = raw_path.trim();
    if trimmed.is_empty() {
        return candidates;
    }

    let push_unique = |list: &mut Vec<String>, val: String| {
        if !val.is_empty() && !list.contains(&val) {
            list.push(val);
        }
    };

    push_unique(&mut candidates, trimmed.to_owned());
    let no_dot = trimmed.strip_prefix("./").unwrap_or(trimmed).to_owned();
    push_unique(&mut candidates, no_dot.clone());

    if let Some(root_fid) = root_file
        && let Ok(root_path) = vfs.path(root_fid)
        && let Some((parent, _)) = root_path.rsplit_once('/')
        && !parent.is_empty()
        && !no_dot.starts_with('/')
    {
        push_unique(&mut candidates, format!("{parent}/{no_dot}"));
    }

    candidates
}

fn ensure_kpsewhich_bin(checked: &mut bool, cached_bin: &mut Option<PathBuf>) -> Option<PathBuf> {
    if !*checked {
        *checked = true;
        *cached_bin = find_on_path("kpsewhich");
    }
    cached_bin.clone()
}

pub(crate) fn find_on_path(binary_name: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let cand = dir.join(binary_name);
        if cand.is_file() {
            return Some(cand);
        }
    }
    None
}

fn discover_system_texmf_roots(
    kpsewhich_checked: &mut bool,
    kpsewhich_bin: &mut Option<PathBuf>,
) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    for var in ["TEXMFDIST", "TEXMFMAIN", "TEXMFLOCAL"] {
        if let Some(val) = std::env::var_os(var) {
            let p = PathBuf::from(val);
            if p.is_dir() && !roots.contains(&p) {
                roots.push(p);
            }
        }
    }
    if roots.is_empty()
        && let Some(kpse) = ensure_kpsewhich_bin(kpsewhich_checked, kpsewhich_bin)
        && let Ok(out) = Command::new(kpse).arg("--var-value=TEXMFDIST").output()
        && out.status.success()
    {
        let raw = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        if !raw.is_empty() {
            let p = PathBuf::from(raw);
            if p.is_dir() && !roots.contains(&p) {
                roots.push(p);
            }
        }
    }
    roots
}

fn run_kpsewhich(kpsewhich_bin: &Path, query: &str, env: &[(String, String)]) -> Option<PathBuf> {
    let out = Command::new(kpsewhich_bin)
        .envs(env.iter().map(|(key, value)| (key, value)))
        .arg("--")
        .arg(query)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let resolved = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    if resolved.is_empty() {
        return None;
    }
    let path = PathBuf::from(resolved);
    if path.is_file() { Some(path) } else { None }
}
