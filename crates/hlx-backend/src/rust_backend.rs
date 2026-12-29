use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use comemo::Track;
use hlx_scene::{PageScene, ResourceRegistry, SceneKind};
use hlx_span::{LineIndex, SpanId, SpanTable};
use hlx_vfs::{DependencyRecorder, EditSummary, FileId, Vfs, VfsSnapshot};

use crate::backend::{CancelToken, CompileMetrics, CompileOutput, CompilerBackend};
use crate::bibtex::{
    BibDatabase, BibStyle, ParsedBibFile, build_bibliography, parse_bib_file_memo, suggest_bib_key,
};
use crate::clock::Clock;
use crate::diagnostics::{Diagnostic, DiagnosticCode, Severity};
use crate::error::BackendError;
use crate::eval::{
    BibEntryBlock, DocBlock, EvalCache, HashedParagraph, evaluate_document, find_included_files,
};
use crate::font::{FontSlot, FontStore};
use crate::layout::{ParagraphStyleKey, PtQuant, StructKindKey};
use crate::paginate::{CachedPage, layout_and_paginate};
use crate::parser::{LatexParser, ParsedFile, create_latex_parser};
use crate::world::{AuxState, BackendWorld, CitationTarget, EvalWorld};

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

#[derive(Debug)]
struct CachedBibState {
    recorder: DependencyRecorder<VfsSnapshot>,
    file_ids: Vec<FileId>,
    style: BibStyle,
    cited_keys: Vec<String>,
    cite_all: bool,
    base_size_dp: u32,
    bib_span: SpanId,
    db: BibDatabase,
    entries: Arc<Vec<BibEntryBlock>>,
    citations: BTreeMap<String, (String, String)>,
    diagnostics: Vec<Diagnostic>,
}

/// Pure-Rust incremental LaTeX backend powered by `tree-sitter-latex`, `comemo`, and `rustybuzz`.
pub struct RustIncrementalBackend {
    config: RustBackendConfig,
    root_file: Option<FileId>,
    parser: LatexParser,
    parsed_files: BTreeMap<FileId, ParsedFile>,
    bib_file_ids: BTreeSet<FileId>,
    bib_cache: Option<CachedBibState>,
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
            bib_file_ids: BTreeSet::new(),
            bib_cache: None,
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
            if file_id != root
                && (self.bib_file_ids.contains(&file_id)
                    || vfs.path(file_id).is_ok_and(|p| p.ends_with(".bib")))
            {
                let _ = self.pending_edits.remove(&file_id);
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
            hanging_indent: PtQuant::from_pt(0.0),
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

        let parse_start = Clock::now();
        let mut diagnostics = self.sync_dirty_files(vfs)?;
        let parse_us = parse_start.elapsed_us();

        cancel.check()?;
        let layout_start = Clock::now();

        self.eval_cache.start_run(self.config.cache_max_age);
        let mut eval = evaluate_document(
            root,
            &self.parsed_files,
            vfs,
            &mut self.resources,
            &mut self.eval_cache,
        );
        diagnostics.extend(eval.diagnostics);

        let base_style = self.base_style(eval.config.base_font_size_pt);
        let snapshot = vfs.snapshot();

        // Resolve and memoize BibTeX files + formatted bibliography entries.
        let mut resolved_bib_ids: Vec<FileId> = Vec::new();
        for req in &eval.bib_resources {
            if let Some(fid) = req.resolved_file {
                self.bib_file_ids.insert(fid);
                if !resolved_bib_ids.contains(&fid) {
                    resolved_bib_ids.push(fid);
                }
            } else {
                diagnostics.push(Diagnostic::new(
                    Severity::Error,
                    DiagnosticCode::MissingFile,
                    req.span,
                    req.location,
                    format!("bibliography file `{}` not found in VFS", req.raw_path),
                    None,
                ));
            }
        }

        let mut cited_keys_dedup: Vec<String> = Vec::new();
        let mut seen_cited = BTreeSet::new();
        for use_site in &eval.cited_uses {
            if seen_cited.insert(use_site.key_lower.clone()) {
                cited_keys_dedup.push(use_site.key_lower.clone());
            }
        }

        let bib_span = eval
            .blocks
            .iter()
            .find_map(|b| match b {
                DocBlock::Bibliography { span_id, .. } => Some(*span_id),
                _ => None,
            })
            .unwrap_or(SpanId::DETACHED);

        let has_bib_activity =
            !resolved_bib_ids.is_empty() || eval.has_bibliography || !cited_keys_dedup.is_empty();
        if has_bib_activity {
            let cache_valid = self.bib_cache.as_ref().is_some_and(|c| {
                !c.recorder.has_changed(&snapshot)
                    && c.file_ids == resolved_bib_ids
                    && c.style == eval.bib_style
                    && c.cited_keys == cited_keys_dedup
                    && c.cite_all == eval.cite_all
                    && c.base_size_dp == base_style.base_size_dp
                    && c.bib_span == bib_span
            });

            if !cache_valid {
                let recorder = DependencyRecorder::new(snapshot.clone());
                for &fid in &resolved_bib_ids {
                    let _ = recorder.read(fid);
                }
                let bib_world = BackendWorld::new(
                    snapshot.clone(),
                    Arc::clone(&self.fonts),
                    Arc::new(AuxState::default()),
                );
                let bib_trait: &dyn EvalWorld = &bib_world;
                let tracked_bib = bib_trait.track();
                let parsed_bibs: Vec<Arc<ParsedBibFile>> = resolved_bib_ids
                    .iter()
                    .map(|&fid| parse_bib_file_memo(fid, tracked_bib))
                    .collect();
                let db = BibDatabase::from_parsed_files(&parsed_bibs);
                let built = build_bibliography(
                    &db,
                    &cited_keys_dedup,
                    eval.cite_all,
                    eval.bib_style,
                    eval.config.base_font_size_pt,
                    bib_span,
                );
                let entry_blocks: Vec<BibEntryBlock> = built
                    .entries
                    .into_iter()
                    .map(|e| BibEntryBlock {
                        key_lower: e.key_lower,
                        label: e.label,
                        para: HashedParagraph {
                            span_id: bib_span,
                            content_hash: e.content_hash,
                            atoms: Arc::new(e.atoms),
                            labels: Arc::new(Vec::new()),
                        },
                    })
                    .collect();

                self.bib_cache = Some(CachedBibState {
                    recorder,
                    file_ids: resolved_bib_ids,
                    style: eval.bib_style,
                    cited_keys: cited_keys_dedup,
                    cite_all: eval.cite_all,
                    base_size_dp: base_style.base_size_dp,
                    bib_span,
                    db: db.clone(),
                    entries: Arc::new(entry_blocks),
                    citations: built.citations,
                    diagnostics: db.diagnostics,
                });
            }

            if let Some(bib_state) = &self.bib_cache {
                diagnostics.extend(bib_state.diagnostics.iter().cloned());
                for block in &mut eval.blocks {
                    if let DocBlock::Bibliography { entries, .. } = block
                        && entries.is_empty()
                    {
                        *entries = Arc::clone(&bib_state.entries);
                    }
                }
                // Emit fuzzy warnings for undefined citation keys.
                let mut warned_missing = BTreeSet::new();
                for use_site in &eval.cited_uses {
                    if !bib_state.db.by_key.contains_key(&use_site.key_lower)
                        && !eval.bib_items.iter().any(|(k, _)| *k == use_site.key_lower)
                        && warned_missing.insert(use_site.key_lower.clone())
                    {
                        let suggestion = suggest_bib_key(&use_site.raw_key, &bib_state.db);
                        diagnostics.push(Diagnostic::new(
                            Severity::Warning,
                            DiagnosticCode::UndefinedReference,
                            use_site.span,
                            use_site.location,
                            format!("undefined citation `{}`", use_site.raw_key),
                            suggestion,
                        ));
                    }
                }

                // Update `aux_state.citations` labels immediately so pass 1 renders `[1]`/`[Knu84]`.
                let mut next_citations = BTreeMap::new();
                let bib_items = eval.bib_items.iter().map(|(k, label)| (k, label, label));
                let citations = bib_state.citations.iter().map(|(k, (l, a))| (k, l, a));
                for (k, label, author_short) in citations.chain(bib_items) {
                    let prev = self.aux_state.citations.get(k);
                    next_citations.insert(
                        k.clone(),
                        CitationTarget {
                            label: label.clone(),
                            author_short: author_short.clone(),
                            target_page: if eval.has_bibliography {
                                prev.and_then(|p| p.target_page)
                            } else {
                                None
                            },
                            target_y_qpt: if eval.has_bibliography {
                                prev.and_then(|p| p.target_y_qpt)
                            } else {
                                None
                            },
                        },
                    );
                }
                if next_citations != self.aux_state.citations {
                    let mut next_aux = (*self.aux_state).clone();
                    next_aux.citations = next_citations;
                    self.aux_state = Arc::new(next_aux);
                }
            }
        } else {
            self.bib_cache = None;
            if !self.aux_state.citations.is_empty() {
                let mut next_aux = (*self.aux_state).clone();
                next_aux.citations.clear();
                self.aux_state = Arc::new(next_aux);
            }
        }

        let mut total_hits = 0u64;
        let mut total_misses = 0u64;
        let mut passes = 0u32;
        let mut converged = false;
        let mut final_pages = Vec::new();
        let mut final_updated = BTreeSet::new();
        let mut final_unresolved = Vec::new();
        let mut final_pag_diags = Vec::new();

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
            final_pag_diags = pag.diagnostics;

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

        diagnostics.extend(final_pag_diags);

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

        if stop_after_page.is_none() {
            diagnostics.extend(self.missing_glyph_diagnostics(root, &final_pages));
        }

        let updated_pages: Vec<u32> = final_updated.into_iter().collect();
        let layout_us = layout_start.elapsed_us();
        let pages_built = final_pages.len() as u32;
        let resources_arc = Arc::new(self.resources.clone());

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
            font_data: BTreeMap::new(),
            image_data: BTreeMap::new(),
            pages: final_pages,
            updated_pages,
            resources: resources_arc,
            properties: Arc::default(),
            diagnostics,
            converged,
            metrics,
        })
    }
}

impl RustIncrementalBackend {
    /// One warning per character that no built-in font can draw.
    fn missing_glyph_diagnostics(&self, root: FileId, pages: &[Arc<PageScene>]) -> Vec<Diagnostic> {
        let mut seen = BTreeSet::new();
        let mut out = Vec::new();
        for item in pages.iter().flat_map(|page| page.items.iter()) {
            let SceneKind::GlyphRun(run) = &item.kind else {
                continue;
            };
            for glyph in run.glyphs.iter().filter(|glyph| glyph.glyph_id == 0) {
                let text = glyph.unicode_cluster.trim();
                if text.is_empty() || !seen.insert(text.to_owned()) {
                    continue;
                }
                let location = self.parsed_files.get(&root).and_then(|parsed| {
                    parsed
                        .span_table
                        .resolve_location(item.span, &parsed.line_index)
                        .ok()
                });
                out.push(Diagnostic::new(
                    Severity::Warning,
                    DiagnosticCode::Unsupported,
                    item.span,
                    location,
                    format!("the built-in fonts have no glyph for `{text}`, so a box is shown"),
                    None,
                ));
            }
        }
        out
    }
}

impl CompilerBackend for RustIncrementalBackend {
    fn open_root(&mut self, root_file: FileId, vfs: &Vfs) -> Result<(), BackendError> {
        self.root_file = Some(root_file);
        self.parsed_files.clear();
        self.bib_file_ids.clear();
        self.bib_cache = None;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_editing_sessions_drop_old_versions_of_paragraphs() {
        let text = |edit: usize| {
            format!("\\begin{{document}}\nStays.\n\nEdit {edit}.\n\\end{{document}}\n")
        };
        let mut vfs = Vfs::new();
        let file = vfs
            .mount_file("main.tex", text(0).into_bytes())
            .expect("mounts");
        let mut backend = RustIncrementalBackend::new().expect("fonts load");
        backend.open_root(file, &vfs).expect("opens");
        for edit in 1..50 {
            let edited = vfs
                .set_overlay(file, text(edit).into_bytes())
                .expect("replaces");
            backend.notify_edit(&edited, &vfs);
            backend
                .converge_background(&vfs, &CancelToken::new())
                .expect("compiles");
        }
        let kept = backend.eval_cache.entries.len();
        assert!(
            (2..=backend.config.cache_max_age + 2).contains(&kept),
            "{kept}"
        );
    }
}
