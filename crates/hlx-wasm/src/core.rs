//! Non-JS-dependent wrapper logic combining `HotLatexEngine` and `IncrementalPdfRenderer`.

use std::sync::Arc;

use hlx_engine::{
    BackendKind, BundleProvider, CompactionPolicy, DocumentMetadata, EngineConfig, EngineEvent,
    ExportConfig, ExportProfile, FileId, HotLatexEngine, PdfDate, PdfVersion, Rect,
    StreamedTexBackend, TexPageStream,
};
use hlx_ps::FontSource;
use hlx_render::{
    DEFAULT_CACHE_BUDGET_BYTES, DEFAULT_TILE_SIZE_PX, IncrementalPdfRenderer, RenderConfig,
    RgbaPixmap,
};

use crate::clock::Clock;
use crate::error::WasmError;
use crate::types::{
    ConvertedFigure, OpenRootResult, PatchResult, RenderedBitmap, WasmDiagnostic, WasmDirtyRect,
    WasmEngineConfig, WasmExportMetadata, WasmPageSize, WasmPdfDate, WasmPdfLocation,
    WasmSourceHit, WasmTileKey,
};

/// Testable core session wrapping [`HotLatexEngine`] and [`IncrementalPdfRenderer`] without any
/// JavaScript runtime dependency.
#[derive(Debug)]
pub struct WasmCore {
    engine: HotLatexEngine,
    renderer: IncrementalPdfRenderer,
    /// Where the host puts the pages of its TeX engine, if it runs one.
    tex_pages: Option<TexPageStream>,
    tex_fonts: Option<TexFonts>,
    opened: bool,
    doc_seed: [u8; 16],
    /// Page dimensions that the host knows.
    page_sizes: Vec<WasmPageSize>,
}

impl WasmCore {
    /// Creates a new [`WasmCore`] configured from `config`.
    pub fn new(config: WasmEngineConfig) -> Result<Self, WasmError> {
        Self::with_tex(config, None)
    }

    /// Creates a [`WasmCore`] that takes its pages from a TeX engine run by the host.
    ///
    /// The host reports pages with [`Self::tex_page`] before it calls [`Self::open_root`],
    /// [`Self::apply_edit`] or [`Self::drive_background`]. `tex_files` gives access to the fonts
    /// and figures of its TeX installation.
    pub fn with_tex_engine(
        config: WasmEngineConfig,
        tex_files: Arc<dyn BundleProvider>,
    ) -> Result<Self, WasmError> {
        Self::with_tex(config, Some(tex_files))
    }

    fn with_tex(
        config: WasmEngineConfig,
        tex_files: Option<Arc<dyn BundleProvider>>,
    ) -> Result<Self, WasmError> {
        let pdf_version = parse_pdf_version(config.pdf_version.as_deref())?;
        let cache_budget_bytes = parse_cache_budget_bytes(config.tile_cache_budget_mib)?;
        let tile_size_px = config.tile_size_px.unwrap_or(DEFAULT_TILE_SIZE_PX);

        let mut compaction_policy = CompactionPolicy::default();
        if let Some(max_revisions) = config.max_revisions {
            compaction_policy.max_revisions = max_revisions;
        }
        if let Some(max_dead_byte_ratio) = config.max_dead_byte_ratio {
            compaction_policy.max_dead_byte_ratio = max_dead_byte_ratio;
        }

        let engine_config = EngineConfig {
            backend_kind: BackendKind::RustIncremental,
            pdf_version,
            compaction_policy,
            enable_background_worker: false,
            ..EngineConfig::default()
        };
        let render_config = RenderConfig {
            tile_size_px,
            cache_budget_bytes,
            ..RenderConfig::default()
        };

        let tex_pages = tex_files.is_some().then(TexPageStream::new);
        let tex_fonts = tex_files.clone().map(TexFonts);
        let engine = match tex_pages.clone().zip(tex_files) {
            Some((pages, files)) => {
                let backend = StreamedTexBackend::new(pages, files);
                HotLatexEngine::with_backend(engine_config, Box::new(backend))?
            }
            None => HotLatexEngine::new(engine_config)?,
        };
        let renderer = IncrementalPdfRenderer::new(render_config)?;
        let doc_seed = engine.config().doc_seed.unwrap_or([0u8; 16]);

        Ok(Self {
            engine,
            renderer,
            tex_pages,
            tex_fonts,
            opened: false,
            doc_seed,
            page_sizes: Vec::new(),
        })
    }

    /// Adds the next page of the host's TeX engine, as the bytes it appended to its XDV and SyncTeX
    /// output.
    pub fn tex_page(&self, xdv: &[u8], synctex: &[u8]) -> Result<(), WasmError> {
        self.tex_pages()?.push_page(xdv.to_vec(), synctex.to_vec());
        Ok(())
    }

    /// Adds the next page of the host's pdfTeX, as the bytes it appended to its PDF and SyncTeX
    /// output, and what its `hlx_page_info` says about the page.
    pub fn tex_pdf_page(&self, pdf: &[u8], info: &str, synctex: &[u8]) -> Result<(), WasmError> {
        self.tex_pages()?
            .push_pdf_page(pdf.to_vec(), info.to_owned(), synctex.to_vec());
        Ok(())
    }

    /// Adds what the host's pdfTeX wrote to its PDF output after the last page.
    pub fn tex_pdf_end(&self, pdf: &[u8]) -> Result<(), WasmError> {
        self.tex_pages()?.push_pdf_end(pdf.to_vec());
        Ok(())
    }

    /// Turns a PostScript figure into a PDF file for the host's pdfTeX, which reads no PostScript.
    pub fn convert_figure(&self, source: &[u8]) -> Result<ConvertedFigure, WasmError> {
        let fonts = self.tex_fonts.as_ref().ok_or_else(missing_tex_files)?;
        Ok(match hlx_ps::convert(source, fonts) {
            Ok(figure) => ConvertedFigure {
                pdf: Some(figure.pdf),
                warnings: figure.warnings,
            },
            Err(error) => ConvertedFigure {
                pdf: None,
                warnings: vec![error.to_string()],
            },
        })
    }

    /// Notes that the host's TeX engine saved its state after the pages so far.
    pub fn tex_checkpoint(&self) -> Result<(), WasmError> {
        self.tex_pages()?.checkpoint();
        Ok(())
    }

    /// Goes back to the start or to a checkpoint, when `page_count` pages were finished.
    pub fn tex_rewind(&self, page_count: usize) -> Result<(), WasmError> {
        self.tex_pages()?.rewind(page_count);
        Ok(())
    }

    /// Notes that the host's TeX engine is done with the document, with its complete log.
    pub fn tex_finished(&self, log: &str) -> Result<(), WasmError> {
        self.tex_pages()?.finish(log.to_owned());
        Ok(())
    }

    fn tex_pages(&self) -> Result<&TexPageStream, WasmError> {
        self.tex_pages.as_ref().ok_or_else(missing_tex_files)
    }

    /// Mounts raw file bytes into the virtual filesystem and returns its numeric `file_id`.
    pub fn mount_file(&mut self, path: &str, bytes: &[u8]) -> Result<u32, WasmError> {
        let file_id = self.engine.mount_file(path, bytes.to_vec())?;
        Ok(file_id.as_u32())
    }

    /// Mounts UTF-8 text into the virtual filesystem and returns its numeric `file_id`.
    pub fn mount_text_file(&mut self, path: &str, text: &str) -> Result<u32, WasmError> {
        self.mount_file(path, text.as_bytes())
    }

    /// Opens `root_path`, compiles Revision 0, and loads it into the incremental renderer.
    pub fn open_root(&mut self, root_path: &str) -> Result<OpenRootResult, WasmError> {
        let initial = self.engine.open_root(root_path)?;
        let _ = self.engine.poll_events();

        let pdf_arc: Arc<[u8]> = Arc::from(self.engine.current_pdf_bytes());
        self.renderer.load_pdf(pdf_arc)?;

        let page_sizes = self.current_page_sizes()?;
        self.page_sizes.clone_from(&page_sizes);

        let diagnostics = initial
            .diagnostics
            .into_iter()
            .map(WasmDiagnostic::from)
            .collect();

        self.opened = true;
        Ok(OpenRootResult {
            page_count: initial.page_count,
            revision: 0,
            pdf_bytes: initial.pdf_bytes,
            page_sizes,
            diagnostics,
            converged: initial.converged,
        })
    }

    /// Sets the 0-based visible page range prioritized during fast-path compilation.
    pub fn set_viewport(&mut self, start_page: u32, end_page: u32) {
        self.engine.set_viewport(start_page..=end_page);
    }

    /// Applies an incremental UTF-8 edit, compiles the visible viewport, emits an ISO 32000-2
    /// delta patch, and selectively invalidates intersecting renderer tiles.
    pub fn apply_edit(
        &mut self,
        file_id: u32,
        start_byte: usize,
        end_byte: usize,
        replacement: &str,
    ) -> Result<PatchResult, WasmError> {
        self.ensure_opened()?;
        let _ = self.engine.poll_events();
        let clock = Clock::now();

        let ticket =
            self.engine
                .apply_edit(FileId::from_raw(file_id), start_byte..end_byte, replacement)?;

        if ticket.was_noop {
            return Ok(PatchResult {
                changed: false,
                converged: false,
                revision: self.engine.revision_count(),
                base_offset: self.engine.current_pdf_bytes().len() as u64,
                patch_bytes: Vec::new(),
                dirty_rects: Vec::new(),
                invalidated_tiles: Vec::new(),
                diagnostics: self.current_diagnostics(),
                page_count: self.engine.page_count(),
                page_sizes: None,
                latency_ms: clock.elapsed_ms_f32(),
                compacted: false,
            });
        }

        let patch_opt = self.engine.compile_viewport_now()?;
        let events = self.engine.poll_events();

        let mut dirty_by_page: Vec<(u32, Vec<Rect>)> = Vec::new();
        let mut event_patch = None;
        let mut event_diagnostics = None;

        for event in events {
            match event {
                EngineEvent::ViewportUpdated {
                    patch,
                    dirty_rects,
                    diagnostics,
                    ..
                } => {
                    event_patch = Some(patch);
                    dirty_by_page.extend(dirty_rects);
                    event_diagnostics = Some(diagnostics);
                }
                EngineEvent::DiagnosticsUpdated { diagnostics } => {
                    event_diagnostics = Some(diagnostics);
                }
                _ => {}
            }
        }

        let diagnostics = event_diagnostics.map_or_else(
            || self.current_diagnostics(),
            |list| list.into_iter().map(WasmDiagnostic::from).collect(),
        );
        let dirty_rects = flatten_dirty_rects(&dirty_by_page);

        let active_patch = event_patch.or(patch_opt);
        if let Some(patch) = active_patch {
            let pdf_arc: Arc<[u8]> = Arc::from(self.engine.current_pdf_bytes());
            let invalidated = self.renderer.apply_invalidation(pdf_arc, &dirty_by_page)?;
            let invalidated_tiles = invalidated.into_iter().map(WasmTileKey::from).collect();

            Ok(PatchResult {
                changed: true,
                converged: false,
                revision: patch.revision,
                base_offset: patch.base_byte_offset,
                patch_bytes: patch.appended_bytes,
                dirty_rects,
                invalidated_tiles,
                diagnostics,
                page_count: self.engine.page_count(),
                page_sizes: self.changed_page_sizes()?,
                latency_ms: clock.elapsed_ms_f32(),
                compacted: false,
            })
        } else {
            let invalidated_tiles = if dirty_by_page.is_empty() {
                Vec::new()
            } else {
                let pdf_arc: Arc<[u8]> = Arc::from(self.engine.current_pdf_bytes());
                self.renderer
                    .apply_invalidation(pdf_arc, &dirty_by_page)?
                    .into_iter()
                    .map(WasmTileKey::from)
                    .collect()
            };

            Ok(PatchResult {
                changed: false,
                converged: false,
                revision: self.engine.revision_count(),
                base_offset: self.engine.current_pdf_bytes().len() as u64,
                patch_bytes: Vec::new(),
                dirty_rects,
                invalidated_tiles,
                diagnostics,
                page_count: self.engine.page_count(),
                page_sizes: None,
                latency_ms: clock.elapsed_ms_f32(),
                compacted: false,
            })
        }
    }

    /// Runs background convergence (remaining pages, cross-references, TOC) and triggers
    /// automatic compaction if policy thresholds are exceeded.
    pub fn drive_background(&mut self) -> Result<PatchResult, WasmError> {
        self.ensure_opened()?;
        let _ = self.engine.poll_events();
        let clock = Clock::now();

        let patch_opt = self.engine.drive_background_convergence()?;
        let events = self.engine.poll_events();

        let mut dirty_by_page: Vec<(u32, Vec<Rect>)> = Vec::new();
        let mut event_patch = None;
        let mut bg_converged = None;
        let mut compacted = false;
        let mut event_diagnostics = None;

        for event in events {
            match event {
                EngineEvent::BackgroundConverged {
                    patch,
                    dirty_rects,
                    converged,
                    ..
                } => {
                    if let Some(p) = patch {
                        event_patch = Some(p);
                    }
                    dirty_by_page.extend(dirty_rects);
                    bg_converged = Some(converged);
                }
                EngineEvent::SessionCompacted { .. } => {
                    compacted = true;
                }
                EngineEvent::DiagnosticsUpdated { diagnostics } => {
                    event_diagnostics = Some(diagnostics);
                }
                EngineEvent::ViewportUpdated { .. } => {}
            }
        }

        let diagnostics = event_diagnostics.map_or_else(
            || self.current_diagnostics(),
            |list| list.into_iter().map(WasmDiagnostic::from).collect(),
        );
        let dirty_rects = flatten_dirty_rects(&dirty_by_page);
        let converged = bg_converged.unwrap_or(true);
        let page_count = self.engine.page_count();

        if compacted {
            let full_bytes = self.engine.current_pdf_bytes().to_vec();
            self.renderer.load_pdf(Arc::from(full_bytes.as_slice()))?;

            return Ok(PatchResult {
                changed: true,
                converged,
                revision: self.engine.revision_count(),
                base_offset: 0,
                patch_bytes: full_bytes,
                dirty_rects,
                invalidated_tiles: Vec::new(),
                diagnostics,
                page_count,
                page_sizes: self.changed_page_sizes()?,
                latency_ms: clock.elapsed_ms_f32(),
                compacted: true,
            });
        }

        if let Some(patch) = event_patch.or(patch_opt) {
            let pdf_arc: Arc<[u8]> = Arc::from(self.engine.current_pdf_bytes());
            let invalidated_tiles = self
                .renderer
                .apply_invalidation(pdf_arc, &dirty_by_page)?
                .into_iter()
                .map(WasmTileKey::from)
                .collect();

            Ok(PatchResult {
                changed: true,
                converged,
                revision: patch.revision,
                base_offset: patch.base_byte_offset,
                patch_bytes: patch.appended_bytes,
                dirty_rects,
                invalidated_tiles,
                diagnostics,
                page_count,
                page_sizes: self.changed_page_sizes()?,
                latency_ms: clock.elapsed_ms_f32(),
                compacted: false,
            })
        } else {
            Ok(PatchResult {
                changed: false,
                converged,
                revision: self.engine.revision_count(),
                base_offset: self.engine.current_pdf_bytes().len() as u64,
                patch_bytes: Vec::new(),
                dirty_rects: Vec::new(),
                invalidated_tiles: Vec::new(),
                diagnostics,
                page_count,
                page_sizes: None,
                latency_ms: clock.elapsed_ms_f32(),
                compacted: false,
            })
        }
    }

    /// Maps a 0-based source `(line, col_utf8)` position to the PDF rectangles of the word or math
    /// symbol there, or of its line if it cannot be traced further.
    pub fn forward_sync(
        &self,
        file_id: u32,
        line: u32,
        col: u32,
    ) -> Result<Vec<WasmPdfLocation>, WasmError> {
        self.ensure_opened()?;
        let locations = self
            .engine
            .forward_sync_target(FileId::from_raw(file_id), line, col)
            .into_iter()
            .map(WasmPdfLocation::from)
            .collect();
        Ok(locations)
    }

    /// Maps a page-space point `(x_pt, y_pt)` (top-left Y-down, points) to the source of the closest
    /// word or math symbol within `radius_pt`.
    pub fn backward_sync(
        &self,
        page_index: u32,
        x_pt: f64,
        y_pt: f64,
        radius_pt: f64,
    ) -> Result<Option<WasmSourceHit>, WasmError> {
        self.ensure_opened()?;
        if !x_pt.is_finite() || !y_pt.is_finite() || !radius_pt.is_finite() || radius_pt < 0.0 {
            return Err(WasmError::InvalidArgument {
                message: "x_pt and y_pt must be finite, and radius_pt must be finite and >= 0"
                    .to_owned(),
            });
        }
        Ok(self
            .engine
            .backward_sync_target(page_index, x_pt, y_pt, radius_pt)
            .map(WasmSourceHit::from))
    }

    /// Rasterizes a clipped page region (in top-left Y-down PDF points) into straight RGBA8.
    pub fn render_region(
        &mut self,
        page_index: u32,
        x_pt: f64,
        y_pt: f64,
        width_pt: f64,
        height_pt: f64,
        dpi: f32,
    ) -> Result<RenderedBitmap, WasmError> {
        self.ensure_opened()?;
        let clip_rect = Rect::new(x_pt, y_pt, width_pt, height_pt)?;
        let _ = self.renderer.set_dpi(dpi)?;
        let pixmap = self
            .renderer
            .render_page_region(page_index, clip_rect, dpi)?;
        pixmap_to_bitmap(pixmap)
    }

    /// Rasterizes an entire PDF page at `dpi` into straight RGBA8.
    pub fn render_page(&mut self, page_index: u32, dpi: f32) -> Result<RenderedBitmap, WasmError> {
        self.ensure_opened()?;
        let _ = self.renderer.set_dpi(dpi)?;
        let pixmap = self.renderer.render_page(page_index, dpi)?;
        pixmap_to_bitmap(pixmap)
    }

    /// Returns the complete live incremental PDF byte buffer.
    #[must_use]
    pub fn current_pdf_bytes(&self) -> &[u8] {
        self.engine.current_pdf_bytes()
    }

    /// Exports a clean, single-xref, font-subsetted PDF 2.0 conforming to `profile`.
    pub fn export_pdf(
        &self,
        profile: &str,
        metadata: WasmExportMetadata,
    ) -> Result<Vec<u8>, WasmError> {
        self.ensure_opened()?;
        let export_profile = parse_export_profile(profile)?;
        let doc_metadata = convert_export_metadata(metadata)?;
        let config = ExportConfig {
            profile: export_profile,
            metadata: doc_metadata,
            doc_seed: self.doc_seed,
        };
        let bytes = self.engine.export_pdf(config)?;
        Ok(bytes)
    }

    fn current_page_sizes(&self) -> Result<Vec<WasmPageSize>, WasmError> {
        (0..self.engine.page_count())
            .map(|page_index| Ok(self.renderer.page_size_pt(page_index)?.into()))
            .collect()
    }

    /// Returns the page dimensions unless they are as the host knows them.
    fn changed_page_sizes(&mut self) -> Result<Option<Vec<WasmPageSize>>, WasmError> {
        let page_sizes = self.current_page_sizes()?;
        if page_sizes == self.page_sizes {
            return Ok(None);
        }
        self.page_sizes.clone_from(&page_sizes);
        Ok(Some(page_sizes))
    }

    fn ensure_opened(&self) -> Result<(), WasmError> {
        if self.opened {
            Ok(())
        } else {
            Err(WasmError::DocumentNotOpened)
        }
    }

    fn current_diagnostics(&self) -> Vec<WasmDiagnostic> {
        self.engine
            .diagnostics()
            .iter()
            .cloned()
            .map(WasmDiagnostic::from)
            .collect()
    }
}

fn parse_pdf_version(version: Option<&str>) -> Result<PdfVersion, WasmError> {
    match version {
        None | Some("2.0") => Ok(PdfVersion::Pdf20),
        Some("1.7") => Ok(PdfVersion::Pdf17),
        Some(other) => Err(WasmError::InvalidConfig {
            message: format!("unsupported pdfVersion '{other}' (expected '1.7' or '2.0')"),
        }),
    }
}

fn parse_cache_budget_bytes(budget_mib: Option<u32>) -> Result<usize, WasmError> {
    let Some(mib) = budget_mib else {
        return Ok(DEFAULT_CACHE_BUDGET_BYTES);
    };
    let mib_usize = usize::try_from(mib).map_err(|_| WasmError::InvalidConfig {
        message: format!("tileCacheBudgetMiB {mib} overflows usize on this target"),
    })?;
    mib_usize
        .checked_mul(1024 * 1024)
        .ok_or_else(|| WasmError::InvalidConfig {
            message: format!("tileCacheBudgetMiB {mib} overflows byte budget on this target"),
        })
}

fn parse_export_profile(profile: &str) -> Result<ExportProfile, WasmError> {
    match profile {
        "standard" => Ok(ExportProfile::StandardPdf20),
        "pdf-a4" => Ok(ExportProfile::PdfA4),
        "pdf-ua2" => Ok(ExportProfile::PdfUA2),
        "pdf-a4-ua2" => Ok(ExportProfile::PdfA4AndUA2),
        other => Err(WasmError::InvalidArgument {
            message: format!(
                "unsupported export profile '{other}' (expected 'standard', 'pdf-a4', 'pdf-ua2', or 'pdf-a4-ua2')"
            ),
        }),
    }
}

fn convert_pdf_date(date: WasmPdfDate) -> Result<PdfDate, WasmError> {
    let parsed = PdfDate::new(
        date.year,
        date.month,
        date.day,
        date.hour,
        date.minute,
        date.second,
        date.utc_offset_minutes,
    )?;
    Ok(parsed)
}

fn convert_export_metadata(meta: WasmExportMetadata) -> Result<DocumentMetadata, WasmError> {
    let creation_date = meta.creation_date.map(convert_pdf_date).transpose()?;
    let mod_date = meta.mod_date.map(convert_pdf_date).transpose()?;
    Ok(DocumentMetadata {
        title: meta.title,
        author: meta.author,
        subject: meta.subject,
        keywords: meta.keywords.unwrap_or_default(),
        language: meta.language.unwrap_or_else(|| "en-US".to_owned()),
        creator: meta.creator.unwrap_or_else(|| "hotlatex".to_owned()),
        creation_date,
        mod_date,
    })
}

fn missing_tex_files() -> WasmError {
    WasmError::InvalidConfig {
        message: "the engine was not created with a TeX file reader".to_owned(),
    }
}

/// Fonts that PostScript figures name but do not contain.
struct TexFonts(Arc<dyn BundleProvider>);

impl std::fmt::Debug for TexFonts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TexFonts").finish_non_exhaustive()
    }
}

impl FontSource for TexFonts {
    fn load(&self, name: &str) -> Option<Vec<u8>> {
        // A font that cannot be read is left out, with a warning.
        let (_, font) = self.0.read_file(name).ok()??;
        Some(font.to_vec())
    }
}

fn flatten_dirty_rects(dirty_by_page: &[(u32, Vec<Rect>)]) -> Vec<WasmDirtyRect> {
    let mut out = Vec::new();
    for (page_index, rects) in dirty_by_page {
        for &rect in rects {
            out.push(WasmDirtyRect::from_page_rect(*page_index, rect));
        }
    }
    out
}

fn pixmap_to_bitmap(pixmap: RgbaPixmap) -> Result<RenderedBitmap, WasmError> {
    let offset_x = i32::try_from(pixmap.origin_x).map_err(|_| WasmError::Render {
        message: format!("pixel origin_x {} exceeds i32::MAX", pixmap.origin_x),
    })?;
    let offset_y = i32::try_from(pixmap.origin_y).map_err(|_| WasmError::Render {
        message: format!("pixel origin_y {} exceeds i32::MAX", pixmap.origin_y),
    })?;
    Ok(RenderedBitmap {
        width: pixmap.width,
        height: pixmap.height,
        offset_x,
        offset_y,
        rgba: pixmap.pixels,
    })
}
