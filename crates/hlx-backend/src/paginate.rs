use std::collections::BTreeMap;
use std::sync::Arc;

use comemo::Tracked;
use hlx_scene::{
    Color, FontId, GlyphRun, GroupItem, ItemId, PageScene, PathCmd, PathItem, Point, Rect,
    ResourceRegistry, SceneItem, SceneKind, Size, StrokeStyle, StructTag, Transform2D,
};
use hlx_span::{SourceLocation, SpanId};

use crate::backend::CancelToken;
use crate::diagnostics::{Diagnostic, DiagnosticCode, Severity};
use crate::error::BackendError;
use crate::eval::{DocBlock, DocumentConfig, FloatPlacement, LabelDef};
use crate::font::shape_text_run;
use crate::layout::{LaidOutBlock, LaidOutFootnote, ParagraphStyleKey, PtQuant, layout_doc_block};
use crate::math::shift_items;
use crate::world::{AuxState, EvalWorld, LabelTarget, TocEntry};

const FLOAT_GAP: f64 = 10.0;
const MIN_AVAIL_H: f64 = 36.0;

/// Cached validated [`PageScene`] keyed by a deterministic fingerprint of its placed lines.
#[derive(Debug, Clone)]
pub(crate) struct CachedPage {
    pub(crate) fingerprint: [u8; 32],
    pub(crate) scene: Arc<PageScene>,
}

/// Output produced by a single layout + pagination pass.
pub(crate) struct PaginateOutput {
    pub(crate) pages: Vec<Arc<PageScene>>,
    pub(crate) updated_pages: Vec<u32>,
    pub(crate) aux_state: AuxState,
    pub(crate) unresolved_refs: Vec<(String, SpanId)>,
    pub(crate) diagnostics: Vec<Diagnostic>,
    pub(crate) cache_hits: u64,
    pub(crate) cache_misses: u64,
}

#[derive(Clone)]
struct PlacedChunk {
    block: Arc<LaidOutBlock>,
    line_idx: usize,
    x: f64,
    y: f64,
    /// Part of `x` that comes from the indentation of the block in its column.
    inset_x: f64,
    content_hash: [u8; 32],
    is_column_body: bool,
    col_idx: Option<usize>,
}

struct PendingBottomFloat {
    x: f64,
    laid_blocks: Vec<Arc<LaidOutBlock>>,
    total_height: f64,
    labels: Vec<LabelDef>,
}

struct QueuedFloat<'a> {
    doc_block: &'a DocBlock,
    starred: bool,
    placement: FloatPlacement,
    span_id: SpanId,
    location: Option<SourceLocation>,
    laid_blocks: Vec<Arc<LaidOutBlock>>,
    laid_width: f64,
    total_height: f64,
    labels: Vec<LabelDef>,
}

/// Lays out `blocks` and flows them into validated [`PageScene`]s with two-column support,
/// deterministic float placement queues, widow/orphan penalties, footnote placement, running page
/// numbers (`StructTag::Artifact`), and zero-copy in-place `Arc<PageScene>` caching.
///
/// When `stop_after_page` is `Some(p)`, pagination exits immediately after page `p` is completed
/// (fast path for `compile_viewport`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn layout_and_paginate<'a>(
    blocks: &'a [DocBlock],
    config: &'a DocumentConfig,
    base_style: ParagraphStyleKey,
    prev_aux: &'a AuxState,
    page_cache: &'a mut Vec<CachedPage>,
    resources: &'a ResourceRegistry,
    tracked_world: Tracked<'a, dyn EvalWorld + 'a>,
    raw_world: &'a dyn EvalWorld,
    stop_after_page: Option<u32>,
    cancel: &'a CancelToken,
) -> Result<PaginateOutput, BackendError> {
    let mut state = PaginateState {
        config,
        base_style,
        prev_aux,
        page_cache,
        resources,
        tracked_world,
        raw_world,
        stop_after_page,
        text_width: config.content_width(),
        max_height: config.content_height(),
        in_two_column: config.two_column,
        column_sep: config.column_sep,
        balance_columns: config.balance_columns,
        pages: Vec::new(),
        updated_pages: Vec::new(),
        aux: AuxState {
            labels: BTreeMap::new(),
            toc_entries: Vec::new(),
            citations: prev_aux.citations.clone(),
        },
        unresolved_refs: Vec::new(),
        diagnostics: Vec::new(),
        cache_hits: 0,
        cache_misses: 0,
        cur_page_idx: 0,
        cur_col: 0,
        page_top_y: 0.0,
        col_top_y: [0.0, 0.0],
        cur_y: 0.0,
        chunks: Vec::new(),
        col_bottom_floats: [Vec::new(), Vec::new()],
        col_bottom_h: [0.0, 0.0],
        full_bottom_floats: Vec::new(),
        full_bottom_h: 0.0,
        footnotes: Vec::new(),
        footnote_height_used: 0.0,
        has_body_in_columns: false,
        float_queue: Vec::new(),
        stopped_early: false,
    };

    for block in blocks {
        cancel.check()?;
        if state.stopped_early {
            break;
        }
        state.process_block(block)?;
    }

    if !state.stopped_early {
        let should_balance = state.balance_columns;
        if state.has_page_content() || state.pages.is_empty() {
            let _ = state.flush_current_page(should_balance)?;
        }
        if !state.stopped_early && !state.float_queue.is_empty() {
            let _ = state.flush_all_pending_floats()?;
        }
        if state.stop_after_page.is_none() {
            state.page_cache.truncate(state.pages.len());
        }
    }

    Ok(PaginateOutput {
        pages: state.pages,
        updated_pages: state.updated_pages,
        aux_state: state.aux,
        unresolved_refs: state.unresolved_refs,
        diagnostics: state.diagnostics,
        cache_hits: state.cache_hits,
        cache_misses: state.cache_misses,
    })
}

struct PaginateState<'a> {
    config: &'a DocumentConfig,
    base_style: ParagraphStyleKey,
    prev_aux: &'a AuxState,
    page_cache: &'a mut Vec<CachedPage>,
    resources: &'a ResourceRegistry,
    tracked_world: Tracked<'a, dyn EvalWorld + 'a>,
    raw_world: &'a dyn EvalWorld,
    stop_after_page: Option<u32>,
    text_width: f64,
    max_height: f64,
    in_two_column: bool,
    column_sep: f64,
    balance_columns: bool,
    pages: Vec<Arc<PageScene>>,
    updated_pages: Vec<u32>,
    aux: AuxState,
    unresolved_refs: Vec<(String, SpanId)>,
    diagnostics: Vec<Diagnostic>,
    cache_hits: u64,
    cache_misses: u64,
    cur_page_idx: u32,
    cur_col: usize,
    page_top_y: f64,
    col_top_y: [f64; 2],
    cur_y: f64,
    chunks: Vec<PlacedChunk>,
    col_bottom_floats: [Vec<PendingBottomFloat>; 2],
    col_bottom_h: [f64; 2],
    full_bottom_floats: Vec<PendingBottomFloat>,
    full_bottom_h: f64,
    footnotes: Vec<LaidOutFootnote>,
    footnote_height_used: f64,
    has_body_in_columns: bool,
    float_queue: Vec<QueuedFloat<'a>>,
    stopped_early: bool,
}

impl<'a> PaginateState<'a> {
    fn active_col_width(&self) -> f64 {
        if self.in_two_column {
            ((self.text_width - self.column_sep) * 0.5).max(36.0)
        } else {
            self.text_width
        }
    }

    fn col_x(&self, col: usize) -> f64 {
        if self.in_two_column && col == 1 {
            self.config.margin_left + self.active_col_width() + self.column_sep
        } else {
            self.config.margin_left
        }
    }

    fn col_avail_h(&self) -> f64 {
        (self.max_height
            - self.footnote_height_used
            - self.full_bottom_h
            - self.col_bottom_h[self.cur_col])
            .max(MIN_AVAIL_H)
    }

    fn has_page_content(&self) -> bool {
        !self.chunks.is_empty()
            || !self.col_bottom_floats[0].is_empty()
            || !self.col_bottom_floats[1].is_empty()
            || !self.full_bottom_floats.is_empty()
            || !self.footnotes.is_empty()
    }

    fn layout_block(&mut self, block: &DocBlock, width: f64) -> Vec<Arc<LaidOutBlock>> {
        let (laid, h, m) = layout_doc_block(
            block,
            width,
            self.text_width,
            self.base_style,
            &self.prev_aux.toc_entries,
            self.tracked_world,
            self.raw_world,
        );
        self.cache_hits = self.cache_hits.saturating_add(h);
        self.cache_misses = self.cache_misses.saturating_add(m);
        for lb in &laid {
            self.unresolved_refs
                .extend(lb.unresolved_refs.iter().cloned());
        }
        laid
    }

    fn process_block(&mut self, block: &'a DocBlock) -> Result<(), BackendError> {
        match block {
            DocBlock::PageBreak { clear_floats } => {
                if *clear_floats {
                    let _ = self.flush_all_pending_floats()?;
                } else if self.in_two_column && self.cur_col == 0 {
                    self.cur_col = 1;
                    self.cur_y = self.col_top_y[1];
                    self.drain_col_floats_at_start_of_col();
                } else if self.has_page_content() {
                    if self.flush_current_page(false)? {
                        return Ok(());
                    }
                    self.drain_floats_at_start_of_page();
                }
                return Ok(());
            }
            DocBlock::SetColumnSep(sep) => {
                self.column_sep = *sep;
                return Ok(());
            }
            DocBlock::Balance => {
                self.balance_columns = true;
                return Ok(());
            }
            DocBlock::SetColumns { two_column, header } => {
                if self.in_two_column != *two_column || header.is_some() {
                    let bal = self.in_two_column && self.balance_columns;
                    if self.has_page_content() && self.flush_current_page(bal)? {
                        return Ok(());
                    }
                    if !self.float_queue.is_empty() && self.flush_all_pending_floats()? {
                        return Ok(());
                    }
                    self.in_two_column = *two_column;
                    if let Some(hdr) = header {
                        self.place_full_width_header_para(hdr)?;
                    }
                }
                return Ok(());
            }
            DocBlock::TitleBlock { .. } => {
                if self.in_two_column
                    && (self.has_body_in_columns || self.cur_col > 0 || !self.chunks.is_empty())
                {
                    if self.flush_current_page(false)? {
                        return Ok(());
                    }
                    self.drain_floats_at_start_of_page();
                }
                let laid = self.layout_block(block, self.text_width);
                self.place_full_width_header_blocks(&laid);
                return Ok(());
            }
            DocBlock::Abstract { .. } => {
                let can_full_width = self.in_two_column
                    && self.cur_page_idx == 0
                    && !self.has_body_in_columns
                    && self.cur_col == 0;
                if can_full_width {
                    let laid = self.layout_block(block, self.text_width);
                    self.place_full_width_header_blocks(&laid);
                    return Ok(());
                }
            }
            DocBlock::Float(f) => {
                self.process_float(
                    block,
                    f.starred,
                    f.placement,
                    f.span_id,
                    f.location,
                    &f.labels,
                )?;
                return Ok(());
            }
            _ => {}
        }

        // Standard body block flowing in current column (`col_width` in 2-col, `text_width` in 1-col).
        let (inner, inset_x, target_w) = resolve_insets(block, self.active_col_width());
        let laid_blocks = self.layout_block(inner, target_w);
        let mut block_landing_page: Option<u32> = None;

        for (laid_idx, laid) in laid_blocks.into_iter().enumerate() {
            if self.stopped_early {
                break;
            }
            let mut pending_footnotes = laid.footnotes.clone();
            let extra_fn_h: f64 = if pending_footnotes.is_empty() {
                0.0
            } else {
                let sum: f64 = pending_footnotes.iter().map(|f| f.height).sum();
                sum + if self.footnotes.is_empty() { 10.0 } else { 0.0 }
            };

            let avail_h = (self.col_avail_h() - extra_fn_h).max(MIN_AVAIL_H);
            let total_h: f64 = laid.lines.iter().map(|l| l.height).sum();
            let col_start_y = self.col_top_y[self.cur_col];
            let at_col_top = self.cur_y <= col_start_y + 1e-6;
            let sb = if !at_col_top { laid.space_before } else { 0.0 };

            // Keep-together / keep-with-next / orphan avoidance.
            if laid.keep_together && !at_col_top && self.cur_y + sb + total_h > avail_h {
                if self.advance_column_or_page()? {
                    return Ok(());
                }
            } else if laid.keep_with_next
                && !at_col_top
                && self.cur_y + sb + total_h + 28.0 > avail_h
                && self.advance_column_or_page()?
            {
                return Ok(());
            }

            let col_start_y = self.col_top_y[self.cur_col];
            if self.cur_y > col_start_y + 1e-6 {
                self.cur_y += laid.space_before;
            }

            let num_lines = laid.lines.len();
            let avail_h = (self.col_avail_h() - extra_fn_h).max(MIN_AVAIL_H);
            if !laid.keep_together
                && num_lines >= 4
                && self.cur_y > self.col_top_y[self.cur_col] + 1e-6
                && let (Some(l0), Some(l1)) = (laid.lines.first(), laid.lines.get(1))
                && self.cur_y + l0.height + l1.height > avail_h
                && self.advance_column_or_page()?
            {
                return Ok(());
            }

            // Attach footnotes to the page hosting the anchor.
            if !pending_footnotes.is_empty() {
                self.footnote_height_used += extra_fn_h;
                self.footnotes.append(&mut pending_footnotes);
            }

            let mut entry_landing: Option<(u32, f64)> = None;
            for (l_idx, line) in laid.lines.iter().enumerate() {
                let effective_avail = self.col_avail_h();
                let at_top = self.cur_y <= self.col_top_y[self.cur_col] + 1e-6;
                let is_penultimate = num_lines >= 4 && l_idx + 2 == num_lines;
                let must_break = !at_top && (self.cur_y + line.height > effective_avail);
                let widow_break = is_penultimate
                    && !at_top
                    && laid.lines.get(l_idx + 1).is_some_and(|last| {
                        self.cur_y + line.height + last.height > effective_avail
                    });

                if (must_break || widow_break) && self.advance_column_or_page()? {
                    return Ok(());
                }

                if block_landing_page.is_none() {
                    block_landing_page = Some(self.cur_page_idx + 1);
                }

                let abs_y = self.config.margin_top + self.cur_y;
                if entry_landing.is_none() {
                    entry_landing = Some((self.cur_page_idx, abs_y));
                }
                self.chunks.push(PlacedChunk {
                    block: Arc::clone(&laid),
                    line_idx: l_idx,
                    x: self.col_x(self.cur_col) + inset_x,
                    y: abs_y,
                    inset_x,
                    content_hash: line.content_hash,
                    is_column_body: true,
                    col_idx: Some(self.cur_col),
                });
                self.has_body_in_columns = true;
                self.cur_y += line.height;
            }

            if let DocBlock::Bibliography { entries, .. } = block
                && laid_idx >= 1
                && let Some(entry) = entries.get(laid_idx - 1)
                && let Some((target_page, target_y)) = entry_landing
                && let Some(cit) = self.aux.citations.get_mut(&entry.key_lower)
            {
                cit.target_page = Some(target_page);
                cit.target_y_qpt = Some(PtQuant::from_pt(target_y).into_raw());
            }

            if !laid.lines.is_empty() {
                self.cur_y += laid.space_after;
            }
        }

        let landing_page = block_landing_page.unwrap_or(self.cur_page_idx + 1);
        for label in block.labels() {
            self.aux.labels.insert(
                label.key.clone(),
                LabelTarget {
                    section_num: label.section_num.clone(),
                    page_num: landing_page,
                },
            );
        }
        if let DocBlock::Heading {
            level,
            number,
            plain_title,
            para,
            ..
        } = block
        {
            self.aux.toc_entries.push(TocEntry {
                level: *level,
                number: number.clone(),
                title: plain_title.clone(),
                page_num: landing_page,
                span_id: para.span_id,
            });
        }

        Ok(())
    }

    fn place_full_width_header_para(
        &mut self,
        para: &crate::eval::HashedParagraph,
    ) -> Result<(), BackendError> {
        let b = crate::layout::layout_paragraph_memo(
            para.clone(),
            PtQuant::from_pt(self.text_width),
            self.base_style,
            None,
            self.tracked_world,
        );
        self.place_full_width_header_blocks(&[b]);
        Ok(())
    }

    fn place_full_width_header_blocks(&mut self, laid_blocks: &[Arc<LaidOutBlock>]) {
        for (idx, lb) in laid_blocks.iter().enumerate() {
            if self.page_top_y > 0.0 || idx > 0 {
                self.page_top_y += lb.space_before;
            }
            for (l_idx, line) in lb.lines.iter().enumerate() {
                self.chunks.push(PlacedChunk {
                    block: Arc::clone(lb),
                    line_idx: l_idx,
                    x: self.config.margin_left,
                    y: self.config.margin_top + self.page_top_y,
                    inset_x: 0.0,
                    content_hash: line.content_hash,
                    is_column_body: false,
                    col_idx: None,
                });
                self.page_top_y += line.height;
            }
            if !lb.lines.is_empty() {
                self.page_top_y += lb.space_after;
            }
        }
        self.col_top_y = [self.page_top_y, self.page_top_y];
        self.cur_y = self.cur_y.max(self.page_top_y);
    }

    fn process_float(
        &mut self,
        block: &'a DocBlock,
        starred: bool,
        placement: FloatPlacement,
        span_id: SpanId,
        location: Option<SourceLocation>,
        labels: &[LabelDef],
    ) -> Result<(), BackendError> {
        let target_w = if starred && self.in_two_column {
            self.text_width
        } else {
            self.active_col_width()
        };
        let laid_blocks = self.layout_block(block, target_w);
        let total_height = measure_float_blocks_height(&laid_blocks);

        // Oversized float guard: place on its own dedicated page with OverfullVBox warning.
        if total_height > self.max_height {
            self.diagnostics.push(Diagnostic::new(
                Severity::Warning,
                DiagnosticCode::OverfullVBox,
                span_id,
                location,
                format!(
                    "Overfull \\vbox: float height ({total_height:.1} pt) exceeds page height ({:.1} pt)",
                    self.max_height
                ),
                None,
            ));
            if self.has_page_content() && self.flush_current_page(false)? {
                return Ok(());
            }
            let x = if starred && self.in_two_column {
                self.config.margin_left
            } else {
                self.col_x(0)
            };
            self.place_float_blocks_at(&laid_blocks, x, 0.0, labels);
            let _ = self.flush_current_page(false)?;
            if !self.stopped_early {
                self.drain_floats_at_start_of_page();
            }
            return Ok(());
        }

        let qf = QueuedFloat {
            doc_block: block,
            starred,
            placement,
            span_id,
            location,
            laid_blocks,
            laid_width: target_w,
            total_height,
            labels: labels.to_vec(),
        };

        // Try immediate placement on current column/page according to specifier.
        if qf.starred && self.in_two_column {
            let page_empty_below = !self.has_body_in_columns
                && self.col_bottom_floats[0].is_empty()
                && self.col_bottom_floats[1].is_empty();
            if (qf.placement.top || qf.placement.here)
                && page_empty_below
                && self.page_top_y + qf.total_height + FLOAT_GAP
                    <= self.max_height - self.full_bottom_h - self.footnote_height_used
            {
                let place_y = self.page_top_y;
                self.place_float_blocks_at(
                    &qf.laid_blocks,
                    self.config.margin_left,
                    place_y,
                    &qf.labels,
                );
                self.page_top_y += qf.total_height + FLOAT_GAP;
                self.col_top_y = [self.page_top_y, self.page_top_y];
                self.cur_y = self.cur_y.max(self.page_top_y);
                return Ok(());
            }
            if qf.placement.bottom && !qf.placement.top {
                let used_y = self.cur_y.max(self.page_top_y);
                if used_y + qf.total_height + FLOAT_GAP
                    <= self.max_height - self.full_bottom_h - self.footnote_height_used
                {
                    self.full_bottom_h += qf.total_height + FLOAT_GAP;
                    self.full_bottom_floats.push(PendingBottomFloat {
                        x: self.config.margin_left,
                        laid_blocks: qf.laid_blocks,
                        total_height: qf.total_height,
                        labels: qf.labels,
                    });
                    return Ok(());
                }
            }
            self.float_queue.push(qf);
            return Ok(());
        }

        // Single-column float (in 1-col mode or unstarred float in 2-col mode).
        let avail = self.col_avail_h();
        let at_col_top = self.cur_y <= self.col_top_y[self.cur_col] + 1e-6;

        // 1) `[H]` exact-here placement.
        if qf.placement.exact_here {
            let gap = if at_col_top { 0.0 } else { FLOAT_GAP };
            if self.cur_y + gap + qf.total_height <= avail {
                let place_y = self.cur_y + gap;
                self.place_float_blocks_at(
                    &qf.laid_blocks,
                    self.col_x(self.cur_col),
                    place_y,
                    &qf.labels,
                );
                self.cur_y = place_y + qf.total_height + FLOAT_GAP;
                self.has_body_in_columns = true;
                return Ok(());
            }
            if self.advance_column_or_page()? {
                return Ok(());
            }
            let place_y = self.cur_y;
            self.place_float_blocks_at(
                &qf.laid_blocks,
                self.col_x(self.cur_col),
                place_y,
                &qf.labels,
            );
            self.cur_y = place_y + qf.total_height + FLOAT_GAP;
            self.has_body_in_columns = true;
            return Ok(());
        }

        // 2) `[h]` inline here if it fits.
        if qf.placement.here {
            let gap = if at_col_top { 0.0 } else { FLOAT_GAP };
            if self.cur_y + gap + qf.total_height <= avail {
                let place_y = self.cur_y + gap;
                self.place_float_blocks_at(
                    &qf.laid_blocks,
                    self.col_x(self.cur_col),
                    place_y,
                    &qf.labels,
                );
                self.cur_y = place_y + qf.total_height + FLOAT_GAP;
                self.has_body_in_columns = true;
                return Ok(());
            }
        }

        // 3) `[t]` at top of current column if column is still at top.
        if qf.placement.top && at_col_top && self.cur_y + qf.total_height + FLOAT_GAP <= avail {
            let place_y = self.col_top_y[self.cur_col];
            self.place_float_blocks_at(
                &qf.laid_blocks,
                self.col_x(self.cur_col),
                place_y,
                &qf.labels,
            );
            self.col_top_y[self.cur_col] += qf.total_height + FLOAT_GAP;
            self.cur_y = self.col_top_y[self.cur_col];
            return Ok(());
        }

        // 4) `[b]` at bottom of current column if it fits.
        if qf.placement.bottom && self.cur_y + qf.total_height + FLOAT_GAP <= avail {
            let x = self.col_x(self.cur_col);
            self.col_bottom_h[self.cur_col] += qf.total_height + FLOAT_GAP;
            self.col_bottom_floats[self.cur_col].push(PendingBottomFloat {
                x,
                laid_blocks: qf.laid_blocks,
                total_height: qf.total_height,
                labels: qf.labels,
            });
            return Ok(());
        }

        // 5) Defer to FloatQueue for next column / next page.
        self.float_queue.push(qf);
        Ok(())
    }

    fn place_float_blocks_at(
        &mut self,
        laid_blocks: &[Arc<LaidOutBlock>],
        x: f64,
        start_y: f64,
        labels: &[LabelDef],
    ) {
        let mut y = start_y;
        for (idx, lb) in laid_blocks.iter().enumerate() {
            if idx > 0 {
                y += 4.0;
            }
            for (l_idx, line) in lb.lines.iter().enumerate() {
                self.chunks.push(PlacedChunk {
                    block: Arc::clone(lb),
                    line_idx: l_idx,
                    x,
                    y: self.config.margin_top + y,
                    inset_x: 0.0,
                    content_hash: line.content_hash,
                    is_column_body: false,
                    col_idx: None,
                });
                y += line.height;
            }
        }
        let landing_page = self.cur_page_idx + 1;
        for label in labels {
            self.aux.labels.insert(
                label.key.clone(),
                LabelTarget {
                    section_num: label.section_num.clone(),
                    page_num: landing_page,
                },
            );
        }
    }

    fn advance_column_or_page(&mut self) -> Result<bool, BackendError> {
        if self.in_two_column && self.cur_col == 0 {
            self.cur_col = 1;
            self.cur_y = self.col_top_y[1];
            self.drain_col_floats_at_start_of_col();
            Ok(false)
        } else {
            if self.flush_current_page(false)? {
                return Ok(true);
            }
            self.drain_floats_at_start_of_page();
            Ok(false)
        }
    }

    fn drain_floats_at_start_of_page(&mut self) {
        // Place eligible starred (`figure*` / `table*`) floats at the top of the new page.
        if self.in_two_column {
            let mut idx = 0usize;
            while idx < self.float_queue.len() {
                if !self.float_queue[idx].starred {
                    idx += 1;
                    continue;
                }
                let qf = &self.float_queue[idx];
                if (qf.laid_width - self.text_width).abs() > 0.5 {
                    let laid = self.layout_block(qf.doc_block, self.text_width);
                    let th = measure_float_blocks_height(&laid);
                    self.float_queue[idx].laid_blocks = laid;
                    self.float_queue[idx].laid_width = self.text_width;
                    self.float_queue[idx].total_height = th;
                }
                let qf = &self.float_queue[idx];
                let fits_top = self.page_top_y + qf.total_height
                    <= self.max_height - self.full_bottom_h - self.footnote_height_used;
                if (qf.placement.top || qf.placement.here || qf.placement.page) && fits_top {
                    let item = self.float_queue.remove(idx);
                    let place_y = self.page_top_y;
                    self.place_float_blocks_at(
                        &item.laid_blocks,
                        self.config.margin_left,
                        place_y,
                        &item.labels,
                    );
                    self.page_top_y += item.total_height + FLOAT_GAP;
                } else if qf.placement.bottom && fits_top {
                    let item = self.float_queue.remove(idx);
                    self.full_bottom_h += item.total_height + FLOAT_GAP;
                    self.full_bottom_floats.push(PendingBottomFloat {
                        x: self.config.margin_left,
                        laid_blocks: item.laid_blocks,
                        total_height: item.total_height,
                        labels: item.labels,
                    });
                } else {
                    idx += 1;
                }
            }
        }

        self.col_top_y = [self.page_top_y, self.page_top_y];
        self.cur_col = 0;
        self.cur_y = self.page_top_y;
        self.drain_col_floats_at_start_of_col();
    }

    fn drain_col_floats_at_start_of_col(&mut self) {
        let target_w = self.active_col_width();
        let mut idx = 0usize;
        while idx < self.float_queue.len() {
            if self.in_two_column && self.float_queue[idx].starred {
                idx += 1;
                continue;
            }
            if (self.float_queue[idx].laid_width - target_w).abs() > 0.5 {
                let doc_block = self.float_queue[idx].doc_block;
                let laid = self.layout_block(doc_block, target_w);
                let th = measure_float_blocks_height(&laid);
                self.float_queue[idx].laid_blocks = laid;
                self.float_queue[idx].laid_width = target_w;
                self.float_queue[idx].total_height = th;
            }
            let avail = self.col_avail_h();
            let qf = &self.float_queue[idx];
            if (qf.placement.top || qf.placement.here || qf.placement.page)
                && self.cur_y + qf.total_height <= avail
            {
                let item = self.float_queue.remove(idx);
                let place_y = self.cur_y;
                self.place_float_blocks_at(
                    &item.laid_blocks,
                    self.col_x(self.cur_col),
                    place_y,
                    &item.labels,
                );
                let gap = if place_y + item.total_height + FLOAT_GAP <= avail {
                    FLOAT_GAP
                } else {
                    0.0
                };
                self.col_top_y[self.cur_col] = place_y + item.total_height + gap;
                self.cur_y = self.col_top_y[self.cur_col];
            } else if qf.placement.bottom && self.cur_y + qf.total_height + FLOAT_GAP <= avail {
                let item = self.float_queue.remove(idx);
                let x = self.col_x(self.cur_col);
                self.col_bottom_h[self.cur_col] += item.total_height + FLOAT_GAP;
                self.col_bottom_floats[self.cur_col].push(PendingBottomFloat {
                    x,
                    laid_blocks: item.laid_blocks,
                    total_height: item.total_height,
                    labels: item.labels,
                });
            } else {
                idx += 1;
            }
        }
    }

    fn flush_all_pending_floats(&mut self) -> Result<bool, BackendError> {
        if self.has_page_content() && self.flush_current_page(false)? {
            return Ok(true);
        }
        while !self.float_queue.is_empty() {
            let before_len = self.float_queue.len();
            self.drain_floats_at_start_of_page();
            if self.in_two_column && !self.float_queue.is_empty() {
                self.cur_col = 1;
                self.cur_y = self.col_top_y[1];
                self.drain_col_floats_at_start_of_col();
            }
            if self.float_queue.len() == before_len {
                // Force-place head float on its own page to guarantee termination.
                let item = self.float_queue.remove(0);
                self.diagnostics.push(Diagnostic::new(
                    Severity::Warning,
                    DiagnosticCode::OverfullVBox,
                    item.span_id,
                    item.location,
                    format!(
                        "Overfull \\vbox: float height ({:.1} pt) could not fit with remaining elements",
                        item.total_height
                    ),
                    None,
                ));
                let x = if item.starred && self.in_two_column {
                    self.config.margin_left
                } else {
                    self.col_x(0)
                };
                self.place_float_blocks_at(&item.laid_blocks, x, 0.0, &item.labels);
            }
            if self.flush_current_page(false)? {
                return Ok(true);
            }
        }
        self.drain_floats_at_start_of_page();
        Ok(false)
    }

    fn flush_current_page(&mut self, balance_here: bool) -> Result<bool, BackendError> {
        // Materialize pending bottom floats above footnotes.
        let fn_reserved = self.footnote_height_used;
        let full_bot_top = self.max_height - fn_reserved - self.full_bottom_h;

        let full_bots = std::mem::take(&mut self.full_bottom_floats);
        let mut fy = full_bot_top + FLOAT_GAP;
        for bf in full_bots {
            self.place_float_blocks_at(&bf.laid_blocks, bf.x, fy, &bf.labels);
            fy += bf.total_height + FLOAT_GAP;
        }

        for col in 0..2 {
            let col_bots = std::mem::take(&mut self.col_bottom_floats[col]);
            let mut cy =
                self.max_height - fn_reserved - self.full_bottom_h - self.col_bottom_h[col]
                    + FLOAT_GAP;
            for bf in col_bots {
                self.place_float_blocks_at(&bf.laid_blocks, bf.x, cy, &bf.labels);
                cy += bf.total_height + FLOAT_GAP;
            }
            self.col_bottom_h[col] = 0.0;
        }
        self.full_bottom_h = 0.0;

        // Optional final-page column balancing (`\balance`).
        if balance_here
            && self.in_two_column
            && (self.col_top_y[0] - self.page_top_y).abs() < 1e-4
            && (self.col_top_y[1] - self.page_top_y).abs() < 1e-4
        {
            self.balance_column_chunks();
        }

        let page_idx = self.cur_page_idx;
        let page_size = self.config.page_size;

        let mut page_hasher = blake3::Hasher::new();
        page_hasher.update(&page_idx.to_le_bytes());
        page_hasher.update(&page_size.width.to_bits().to_le_bytes());
        page_hasher.update(&page_size.height.to_bits().to_le_bytes());
        for c in &self.chunks {
            page_hasher.update(&c.content_hash);
            let xq = (c.x * 10_000.0).round() as i64;
            let yq = (c.y * 10_000.0).round() as i64;
            page_hasher.update(&xq.to_le_bytes());
            page_hasher.update(&yq.to_le_bytes());
            page_hasher.update(&[u8::from(c.block.is_bib_list_item)]);
        }
        for f in &self.footnotes {
            page_hasher.update(&f.content_hash);
        }
        let fp = *page_hasher.finalize().as_bytes();

        if let Some(cached) = self.page_cache.get(page_idx as usize)
            && cached.fingerprint == fp
        {
            self.pages.push(Arc::clone(&cached.scene));
            self.reset_page_cursors();
            return Ok(self.check_stop_after_page());
        }

        let mut items: Vec<SceneItem> = Vec::new();
        let mut bib_list_items: Vec<SceneItem> = Vec::new();
        for chunk in self.chunks.drain(..) {
            if let Some(line) = chunk.block.lines.get(chunk.line_idx) {
                let mut line_items = line.items.clone();
                shift_items(&mut line_items, chunk.x, chunk.y);
                if chunk.block.is_bib_list_item {
                    bib_list_items.extend(line_items);
                } else {
                    if !bib_list_items.is_empty() {
                        let list_group = SceneItem::group(
                            ItemId::from_span(
                                SpanId::DETACHED,
                                100_000u32
                                    .saturating_add(page_idx.saturating_mul(16))
                                    .saturating_add(items.len() as u32),
                            ),
                            SpanId::DETACHED,
                            Some(StructTag::List),
                            GroupItem {
                                transform: Transform2D::IDENTITY,
                                clip: None,
                                clip_rule: hlx_scene::FillRule::NonZero,
                                opacity: 1.0,
                                compositing: Default::default(),
                                children: std::mem::take(&mut bib_list_items),
                            },
                        )?;
                        items.push(list_group);
                    }
                    items.extend(line_items);
                }
            }
        }
        if !bib_list_items.is_empty() {
            let list_group = SceneItem::group(
                ItemId::from_span(
                    SpanId::DETACHED,
                    100_000u32
                        .saturating_add(page_idx.saturating_mul(16))
                        .saturating_add(items.len() as u32),
                ),
                SpanId::DETACHED,
                Some(StructTag::List),
                GroupItem {
                    transform: Transform2D::IDENTITY,
                    clip: None,
                    clip_rule: hlx_scene::FillRule::NonZero,
                    opacity: 1.0,
                    compositing: Default::default(),
                    children: bib_list_items,
                },
            )?;
            items.push(list_group);
        }

        // Place collected footnotes at the bottom of the content box above a thin rule.
        if !self.footnotes.is_empty() {
            let mut fy = self.config.margin_top + self.max_height - self.footnote_height_used + 4.0;
            if let Ok(stroke) = StrokeStyle::solid(Color::BLACK, 0.45) {
                items.push(SceneItem {
                    id: ItemId::from_span(SpanId::DETACHED, page_idx.saturating_mul(1000) + 1),
                    bbox: Rect {
                        x: self.config.margin_left,
                        y: fy - 3.0,
                        width: (self.text_width * 0.35).max(36.0),
                        height: 0.45,
                    },
                    span: SpanId::DETACHED,
                    struct_tag: Some(StructTag::Artifact),
                    kind: SceneKind::Path(PathItem {
                        commands: vec![
                            PathCmd::MoveTo(Point {
                                x: self.config.margin_left,
                                y: fy - 3.0,
                            }),
                            PathCmd::LineTo(Point {
                                x: self.config.margin_left + (self.text_width * 0.35).max(36.0),
                                y: fy - 3.0,
                            }),
                        ],
                        fill: None,
                        stroke: Some(stroke),
                    }),
                });
            }
            for mut f in self.footnotes.drain(..) {
                shift_items(&mut f.items, self.config.margin_left, fy);
                items.extend(f.items);
                fy += f.height;
            }
        }

        emit_page_number(
            page_idx,
            page_size,
            self.config.margin_bottom,
            self.base_style.regular_font,
            self.raw_world,
            &mut items,
        );

        let scene = Arc::new(PageScene::new(page_idx, page_size, items, self.resources)?);
        let idx = page_idx as usize;
        if let Some(slot) = self.page_cache.get_mut(idx) {
            slot.fingerprint = fp;
            slot.scene = Arc::clone(&scene);
        } else {
            self.page_cache.push(CachedPage {
                fingerprint: fp,
                scene: Arc::clone(&scene),
            });
        }
        self.updated_pages.push(page_idx);
        self.pages.push(scene);

        self.reset_page_cursors();
        Ok(self.check_stop_after_page())
    }

    fn reset_page_cursors(&mut self) {
        self.chunks.clear();
        self.footnotes.clear();
        self.footnote_height_used = 0.0;
        self.page_top_y = 0.0;
        self.col_top_y = [0.0, 0.0];
        self.cur_col = 0;
        self.cur_y = 0.0;
        self.has_body_in_columns = false;
    }

    fn check_stop_after_page(&mut self) -> bool {
        self.cur_page_idx += 1;
        if self
            .stop_after_page
            .is_some_and(|vp| self.cur_page_idx > vp)
        {
            self.stopped_early = true;
            true
        } else {
            false
        }
    }

    fn balance_column_chunks(&mut self) {
        let mut body_indices: Vec<usize> = self
            .chunks
            .iter()
            .enumerate()
            .filter_map(|(i, c)| if c.is_column_body { Some(i) } else { None })
            .collect();
        if body_indices.len() < 2 {
            return;
        }
        // Sort by original (col_idx, y) reading order.
        body_indices.sort_by(|&a, &b| {
            let ca = self.chunks[a].col_idx.unwrap_or(0);
            let cb = self.chunks[b].col_idx.unwrap_or(0);
            ca.cmp(&cb).then_with(|| {
                self.chunks[a]
                    .y
                    .partial_cmp(&self.chunks[b].y)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
        });

        // Compute vertical step for each chunk so inter-paragraph gaps are preserved.
        let mut steps: Vec<(f64, f64)> = Vec::with_capacity(body_indices.len());
        for (pos, &idx) in body_indices.iter().enumerate() {
            let cur = &self.chunks[idx];
            let line_h = cur.block.lines.get(cur.line_idx).map_or(12.0, |l| l.height);
            let gap_before = if pos > 0 {
                let prev = &self.chunks[body_indices[pos - 1]];
                if prev.col_idx == cur.col_idx {
                    let prev_h = prev
                        .block
                        .lines
                        .get(prev.line_idx)
                        .map_or(12.0, |l| l.height);
                    (cur.y - (prev.y + prev_h)).max(0.0)
                } else {
                    6.0
                }
            } else {
                0.0
            };
            steps.push((gap_before, line_h));
        }

        let total_h: f64 = steps.iter().map(|(g, h)| g + h).sum();
        let half = total_h * 0.5;
        let mut best_split = 1usize;
        let mut best_diff = f64::INFINITY;
        let mut acc = 0.0f64;
        for (i, (g, h)) in steps.iter().enumerate() {
            acc += g + h;
            if i + 1 < steps.len() {
                let right_h = total_h - acc;
                let diff = (acc - right_h).abs() + (acc - half).abs() * 0.1;
                if diff < best_diff {
                    best_diff = diff;
                    best_split = i + 1;
                }
            }
        }

        let start_y = self.config.margin_top + self.page_top_y;
        let mut y0 = start_y;
        let x0 = self.col_x(0);
        for (i, &chunk_idx) in body_indices[..best_split].iter().enumerate() {
            let (g, h) = steps[i];
            if i > 0 {
                y0 += g;
            }
            self.chunks[chunk_idx].x = x0 + self.chunks[chunk_idx].inset_x;
            self.chunks[chunk_idx].y = y0;
            self.chunks[chunk_idx].col_idx = Some(0);
            y0 += h;
        }

        let mut y1 = start_y;
        let x1 = self.col_x(1);
        for (j, &chunk_idx) in body_indices[best_split..].iter().enumerate() {
            let (g, h) = steps[best_split + j];
            if j > 0 {
                y1 += g;
            }
            self.chunks[chunk_idx].x = x1 + self.chunks[chunk_idx].inset_x;
            self.chunks[chunk_idx].y = y1;
            self.chunks[chunk_idx].col_idx = Some(1);
            y1 += h;
        }
    }
}

/// Unwraps nested [`DocBlock::Inset`]s into the block to lay out, its horizontal offset in a column
/// of `width`, and the width left for it.
fn resolve_insets(mut block: &DocBlock, mut width: f64) -> (&DocBlock, f64, f64) {
    let mut x = 0.0;
    while let DocBlock::Inset {
        left,
        right,
        width: own_width,
        block: inner,
    } = block
    {
        let outer = own_width.map_or(width, |w| w.resolve(width).min(width));
        width = (outer - left - right).max(36.0);
        x += left;
        block = inner;
    }
    (block, x, width)
}

fn measure_float_blocks_height(laid_blocks: &[Arc<LaidOutBlock>]) -> f64 {
    let mut h = 0.0f64;
    for (idx, lb) in laid_blocks.iter().enumerate() {
        if idx > 0 {
            h += 4.0;
        }
        for line in &lb.lines {
            h += line.height;
        }
    }
    h
}

fn emit_page_number(
    page_idx: u32,
    page_size: Size,
    margin_bottom: f64,
    font_id: FontId,
    world: &dyn EvalWorld,
    items: &mut Vec<SceneItem>,
) {
    let text = (page_idx + 1).to_string();
    let size_pt = 9.0f32;
    let bytes = world.font_bytes(font_id);
    let shaped = shape_text_run(bytes.as_ref().map_or(&[], |b| b.as_slice()), size_pt, &text);
    let w = f64::from(shaped.total_advance_pt).max(0.0);
    let x = (page_size.width - w) * 0.5;
    let baseline_y = page_size.height - (margin_bottom * 0.5).max(18.0);
    let ascent = f64::from(size_pt) * 0.78;
    let descent = f64::from(size_pt) * 0.22;

    items.push(SceneItem {
        id: ItemId::from_span(SpanId::DETACHED, page_idx.saturating_add(1)),
        bbox: Rect {
            x,
            y: baseline_y - ascent,
            width: w,
            height: ascent + descent,
        },
        span: SpanId::DETACHED,
        struct_tag: Some(StructTag::Artifact),
        kind: SceneKind::GlyphRun(GlyphRun {
            font: font_id,
            font_size_pt: size_pt,
            color: Color::BLACK,
            origin: Point { x, y: baseline_y },
            glyphs: shaped.glyphs,
        }),
    });
}
