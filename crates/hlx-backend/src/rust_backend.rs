use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Instant;

use comemo::Track;
use hlx_scene::{DocumentScene, ResourceRegistry};
use hlx_span::{LineIndex, SpanId, SpanTable};
use hlx_vfs::{EditSummary, FileId, Vfs};
use tree_sitter::Parser;

use crate::backend::{CancelToken, CompileMetrics, CompileOutput, CompilerBackend};
use crate::diagnostics::{Diagnostic, DiagnosticCode, Severity};
use crate::error::BackendError;
use crate::eval::{EvalCache, evaluate_document, find_included_files};
use crate::font::{FontSlot, FontStore};
use crate::layout::{ParagraphStyleKey, PtQuant, StructKindKey};
use crate::paginate::{CachedPage, layout_and_paginate};
use crate::parser::{ParsedFile, create_latex_parser};
use crate::world::{AuxState, BackendWorld, EvalWorld};

/// Configuration for [`RustIncrementalBackend`].
#[derive(Debug, Clone)]
pub struct RustBackendConfig {
    /// Maximum age passed to `comemo::evict` after each compilation.
    pub cache_max_age: usize,
    /// Maximum number of fixed-point passes executed by `converge_background`.
    pub max_convergence_passes: u32,
}

impl Default for RustBackendConfig {
    fn default() -> Self {
        Self {
            cache_max_age: 10,
            max_convergence_passes: 5,
        }
    }
}

/// Pure-Rust incremental LaTeX backend powered by `tree-sitter-latex`, `comemo`, and `rustybuzz`.
pub struct RustIncrementalBackend {
    config: RustBackendConfig,
    root_file: Option<FileId>,
    parser: Parser,
    parsed_files: BTreeMap<FileId, ParsedFile>,
    dirty_files: BTreeSet<FileId>,
    pending_edits: BTreeMap<FileId, Vec<EditSummary>>,
    fonts: Arc<FontStore>,
    resources: ResourceRegistry,
    eval_cache: EvalCache,
    aux_state: Arc<AuxState>,
    cached_pages: Vec<CachedPage>,
}

impl std::fmt::Debug for RustIncrementalBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RustIncrementalBackend")
            .field("config", &self.config)
            .field("root_file", &self.root_file)
            .field("parsed_file_count", &self.parsed_files.len())
            .field("dirty_file_count", &self.dirty_files.len())
            .field("cached_page_count", &self.cached_pages.len())
            .finish()
    }
}

impl RustIncrementalBackend {
    /// Constructs a new [`RustIncrementalBackend`] with default configuration and built-in fonts.
    pub fn new() -> Result<Self, BackendError> {
        Self::with_config(RustBackendConfig::default())
    }

    /// Constructs a new [`RustIncrementalBackend`] with the given [`RustBackendConfig`].
    pub fn with_config(config: RustBackendConfig) -> Result<Self, BackendError> {
        let parser = create_latex_parser()?;
        let mut resources = ResourceRegistry::new();
        let fonts = FontStore::with_defaults(&mut resources)?;
        Ok(Self {
            config,
            root_file: None,
            parser,
            parsed_files: BTreeMap::new(),
            dirty_files: BTreeSet::new(),
            pending_edits: BTreeMap::new(),
            fonts: Arc::new(fonts),
            resources,
            eval_cache: EvalCache::default(),
            aux_state: Arc::new(AuxState::default()),
            cached_pages: Vec::new(),
        })
    }

    /// Overrides a built-in [`FontSlot`] with caller-supplied OpenType/TrueType font bytes.
    pub fn register_font_bytes(
        &mut self,
        slot: FontSlot,
        bytes: impl Into<Arc<[u8]>>,
    ) -> Result<(), BackendError> {
        let mut next_store = (*self.fonts).clone();
        let _ = next_store.register_font_bytes(slot, bytes, &mut self.resources)?;
        self.fonts = Arc::new(next_store);
        self.cached_pages.clear();
        Ok(())
    }

    /// Returns the currently registered [`ResourceRegistry`].
    #[must_use]
    pub fn resources(&self) -> &ResourceRegistry {
        &self.resources
    }

    fn sync_dirty_files(&mut self, vfs: &Vfs) -> Result<Vec<Diagnostic>, BackendError> {
        let Some(root) = self.root_file else {
            return Err(BackendError::RootNotOpened);
        };

        let mut io_diags = Vec::new();
        let mut queue: Vec<FileId> = self.dirty_files.iter().copied().collect();
        self.dirty_files.clear();
        if !self.parsed_files.contains_key(&root) && !queue.contains(&root) {
            queue.push(root);
        }

        let mut seen = BTreeSet::new();
        while let Some(file_id) = queue.pop() {
            if !seen.insert(file_id) {
                continue;
            }
            let edits = self.pending_edits.remove(&file_id).unwrap_or_default();
            let resolved = match vfs.read(file_id) {
                Ok(r) => r,
                Err(err) => {
                    io_diags.push(Diagnostic::new(
                        Severity::Error,
                        DiagnosticCode::MissingFile,
                        SpanId::DETACHED,
                        None,
                        format!("failed to read file {file_id}: {err}"),
                        None,
                    ));
                    continue;
                }
            };
            let text_str = match std::str::from_utf8(&resolved.bytes) {
                Ok(s) => s,
                Err(_) => {
                    io_diags.push(Diagnostic::new(
                        Severity::Error,
                        DiagnosticCode::InvalidUtf8,
                        SpanId::DETACHED,
                        None,
                        format!("file {file_id} contains invalid UTF-8"),
                        None,
                    ));
                    continue;
                }
            };
            let text: Arc<str> = Arc::from(text_str);

            if let Some(existing) = self.parsed_files.get_mut(&file_id) {
                let edit_hint = if edits.len() == 1 {
                    edits.first()
                } else {
                    None
                };
                existing.update_incremental(
                    &mut self.parser,
                    resolved.revision,
                    resolved.hash,
                    text,
                    edit_hint,
                )?;
            } else {
                let parsed = ParsedFile::parse_initial(
                    &mut self.parser,
                    file_id,
                    resolved.revision,
                    resolved.hash,
                    text,
                )?;
                self.parsed_files.insert(file_id, parsed);
            }

            // Ensure any `\input` / `\include` dependencies are parsed as well.
            if let Some(parsed) = self.parsed_files.get(&file_id) {
                for inc in find_included_files(parsed, vfs) {
                    if !self.parsed_files.contains_key(&inc) {
                        queue.push(inc);
                    }
                }
            }
        }

        Ok(io_diags)
    }

    fn base_style(&self, base_font_size_pt: f32) -> ParagraphStyleKey {
        let regular_font = self.fonts.font_id(FontSlot::SerifRegular);
        let line_h = self
            .fonts
            .metrics(regular_font)
            .map_or(f64::from(base_font_size_pt) * 1.25, |m| {
                f64::from(m.line_height_pt(base_font_size_pt))
            });
        ParagraphStyleKey {
            regular_font,
            bold_font: self.fonts.font_id(FontSlot::SerifBold),
            italic_font: self.fonts.font_id(FontSlot::SerifItalic),
            bold_italic_font: self.fonts.font_id(FontSlot::SerifBoldItalic),
            mono_font: self.fonts.font_id(FontSlot::MonoRegular),
            math_font: self.fonts.font_id(FontSlot::MathRegular),
            base_size_dp: (base_font_size_pt * 10.0).round().max(40.0) as u32,
            line_height: PtQuant::from_pt(line_h),
            indent: PtQuant::from_pt(0.0),
            centered: false,
            struct_kind: StructKindKey::Paragraph,
        }
    }

    fn run_compile(
        &mut self,
        vfs: &Vfs,
        stop_after_page: Option<u32>,
        max_passes: u32,
        cancel: &CancelToken,
    ) -> Result<CompileOutput, BackendError> {
        cancel.check()?;
        let root = self.root_file.ok_or(BackendError::RootNotOpened)?;

        let parse_start = Instant::now();
        let mut diagnostics = self.sync_dirty_files(vfs)?;
        let parse_us = parse_start.elapsed().as_micros() as u64;

        cancel.check()?;
        let layout_start = Instant::now();

        let eval = evaluate_document(
            root,
            &self.parsed_files,
            vfs,
            &mut self.resources,
            &mut self.eval_cache,
        );
        diagnostics.extend(eval.diagnostics);

        let base_style = self.base_style(eval.config.base_font_size_pt);
        let snapshot = vfs.snapshot();

        let mut total_hits = 0u64;
        let mut total_misses = 0u64;
        let mut passes = 0u32;
        let mut converged = false;
        let mut final_pages = Vec::new();
        let mut final_updated = BTreeSet::new();
        let mut final_unresolved = Vec::new();

        let pass_limit = max_passes.max(1);
        for _ in 0..pass_limit {
            cancel.check()?;
            passes += 1;

            let world = BackendWorld::new(
                snapshot.clone(),
                Arc::clone(&self.fonts),
                Arc::clone(&self.aux_state),
            );
            let trait_obj: &dyn EvalWorld = &world;
            let tracked = trait_obj.track();

            let pag = layout_and_paginate(
                &eval.blocks,
                &eval.config,
                base_style,
                &self.aux_state,
                &mut self.cached_pages,
                &self.resources,
                tracked,
                trait_obj,
                stop_after_page,
                cancel,
            )?;

            total_hits = total_hits.saturating_add(pag.cache_hits);
            total_misses = total_misses.saturating_add(pag.cache_misses);
            final_updated.extend(pag.updated_pages);
            final_pages = pag.pages;
            final_unresolved = pag.unresolved_refs;

            if stop_after_page.is_some() {
                // Viewport fast path: update aux state if we happened to cover the whole document,
                // otherwise leave full convergence to `converge_background`.
                converged = pag.aux_state == *self.aux_state;
                break;
            }

            if pag.aux_state == *self.aux_state {
                converged = true;
                break;
            }
            self.aux_state = Arc::new(pag.aux_state);
        }

        // Emit undefined reference diagnostics on the final pass.
        if stop_after_page.is_none() {
            let mut seen_undef = BTreeSet::new();
            for (key, span) in final_unresolved {
                if seen_undef.insert(key.clone()) {
                    let loc = self
                        .parsed_files
                        .get(&root)
                        .and_then(|pf| pf.span_table.resolve_location(span, &pf.line_index).ok());
                    diagnostics.push(Diagnostic::new(
                        Severity::Warning,
                        DiagnosticCode::UndefinedReference,
                        span,
                        loc,
                        format!("undefined reference `{key}`"),
                        None,
                    ));
                }
            }
        }

        let updated_pages: Vec<u32> = final_updated.into_iter().collect();
        let layout_us = layout_start.elapsed().as_micros() as u64;
        let pages_built = final_pages.len() as u32;
        let resources_arc = Arc::new(self.resources.clone());
        let doc_pages = if stop_after_page.is_none() {
            final_pages.iter().map(|p| (**p).clone()).collect()
        } else {
            updated_pages
                .iter()
                .filter_map(|&idx| final_pages.get(idx as usize).map(|p| (**p).clone()))
                .collect()
        };
        let document = DocumentScene {
            resources: (*resources_arc).clone(),
            pages: doc_pages,
        };

        // Bound comemo cache memory across long editing sessions.
        comemo::evict(self.config.cache_max_age);

        let mut metrics = CompileMetrics {
            parse_us,
            layout_us,
            cache_hits: total_hits,
            cache_misses: total_misses,
            cache_hit_rate: 1.0,
            passes,
            pages_built,
        };
        metrics.finalize_hit_rate();

        Ok(CompileOutput {
            document,
            pages: final_pages,
            updated_pages,
            resources: resources_arc,
            diagnostics,
            converged,
            metrics,
        })
    }
}

impl CompilerBackend for RustIncrementalBackend {
    fn open_root(&mut self, root_file: FileId, vfs: &Vfs) -> Result<(), BackendError> {
        self.root_file = Some(root_file);
        self.parsed_files.clear();
        self.dirty_files.clear();
        self.pending_edits.clear();
        self.eval_cache.clear();
        self.cached_pages.clear();
        self.aux_state = Arc::new(AuxState::default());
        self.dirty_files.insert(root_file);
        let _ = self.sync_dirty_files(vfs)?;
        Ok(())
    }

    fn notify_vfs_change(&mut self, changed_files: &[FileId], _vfs: &Vfs) {
        for &fid in changed_files {
            self.dirty_files.insert(fid);
        }
    }

    fn notify_edit(&mut self, summary: &EditSummary, _vfs: &Vfs) {
        if summary.is_noop() {
            return;
        }
        self.dirty_files.insert(summary.file_id);
        self.pending_edits
            .entry(summary.file_id)
            .or_default()
            .push(summary.clone());
    }

    fn compile_viewport(
        &mut self,
        vfs: &Vfs,
        viewport_page: u32,
        cancel: &CancelToken,
    ) -> Result<CompileOutput, BackendError> {
        self.run_compile(vfs, Some(viewport_page), 1, cancel)
    }

    fn converge_background(
        &mut self,
        vfs: &Vfs,
        cancel: &CancelToken,
    ) -> Result<CompileOutput, BackendError> {
        self.run_compile(vfs, None, self.config.max_convergence_passes, cancel)
    }

    fn span_table(&self, file_id: FileId) -> Option<SpanTable> {
        self.parsed_files
            .get(&file_id)
            .map(|pf| pf.span_table.snapshot())
    }

    fn line_index(&self, file_id: FileId) -> Option<LineIndex> {
        self.parsed_files
            .get(&file_id)
            .map(|pf| pf.line_index.snapshot())
    }
}
