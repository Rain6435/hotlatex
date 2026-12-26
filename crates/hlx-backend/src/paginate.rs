use std::collections::BTreeMap;
use std::sync::Arc;

use comemo::Tracked;
use hlx_scene::{
    Color, FontId, GlyphRun, GroupItem, ItemId, PageScene, PathCmd, PathItem, Point, Rect,
    ResourceRegistry, SceneItem, SceneKind, Size, StrokeStyle, StructTag, Transform2D,
};
use hlx_span::SpanId;

use crate::backend::CancelToken;
use crate::error::BackendError;
use crate::eval::{DocBlock, DocumentConfig};
use crate::font::shape_text_run;
use crate::layout::{LaidOutBlock, LaidOutFootnote, ParagraphStyleKey, PtQuant, layout_doc_block};
use crate::math::shift_items;
use crate::world::{AuxState, EvalWorld, LabelTarget, TocEntry};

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
    pub(crate) cache_hits: u64,
    pub(crate) cache_misses: u64,
}

struct PlacedChunk {
    block: Arc<LaidOutBlock>,
    line_idx: usize,
    y: f64,
    content_hash: [u8; 32],
}

/// Lays out `blocks` and flows them into validated [`PageScene`]s with widow/orphan penalties,
/// footnote placement, running page numbers (`StructTag::Artifact`), and zero-copy in-place
/// `Arc<PageScene>` caching.
///
/// When `stop_after_page` is `Some(p)`, pagination exits immediately after page `p` is completed
/// (fast path for `compile_viewport`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn layout_and_paginate(
    blocks: &[DocBlock],
    config: &DocumentConfig,
    base_style: ParagraphStyleKey,
    prev_aux: &AuxState,
    page_cache: &mut Vec<CachedPage>,
    resources: &ResourceRegistry,
    tracked_world: Tracked<dyn EvalWorld + '_>,
    raw_world: &dyn EvalWorld,
    stop_after_page: Option<u32>,
    cancel: &CancelToken,
) -> Result<PaginateOutput, BackendError> {
    let max_width = config.content_width();
    let max_height = config.content_height();
    let page_size = config.page_size;

    let mut pages: Vec<Arc<PageScene>> = Vec::new();
    let mut updated_pages: Vec<u32> = Vec::new();
    let mut aux = AuxState {
        labels: BTreeMap::new(),
        toc_entries: Vec::new(),
        citations: prev_aux.citations.clone(),
    };
    let mut unresolved_refs: Vec<(String, SpanId)> = Vec::new();

    let mut cache_hits = 0u64;
    let mut cache_misses = 0u64;

    let mut cur_page_idx = 0u32;
    let mut cur_y = 0.0f64;
    let mut cur_chunks: Vec<PlacedChunk> = Vec::new();
    let mut cur_footnotes: Vec<LaidOutFootnote> = Vec::new();
    let mut footnote_height_used = 0.0f64;

    let mut flush_page = |page_idx: u32,
                          chunks: &mut Vec<PlacedChunk>,
                          footnotes: &mut Vec<LaidOutFootnote>,
                          fn_h: &mut f64,
                          pages: &mut Vec<Arc<PageScene>>,
                          updated_pages: &mut Vec<u32>|
     -> Result<(), BackendError> {
        let mut page_hasher = blake3::Hasher::new();
        page_hasher.update(&page_idx.to_le_bytes());
        page_hasher.update(&page_size.width.to_bits().to_le_bytes());
        page_hasher.update(&page_size.height.to_bits().to_le_bytes());
        for c in chunks.iter() {
            page_hasher.update(&c.content_hash);
            let yq = (c.y * 10_000.0).round() as i64;
            page_hasher.update(&yq.to_le_bytes());
            page_hasher.update(&[u8::from(c.block.is_bib_list_item)]);
        }
        for f in footnotes.iter() {
            page_hasher.update(&f.content_hash);
        }
        let fp = *page_hasher.finalize().as_bytes();

        // Zero-copy reuse of already-validated and already-hashed PageScene when unchanged.
        if let Some(cached) = page_cache.get(page_idx as usize)
            && cached.fingerprint == fp
        {
            pages.push(Arc::clone(&cached.scene));
            chunks.clear();
            footnotes.clear();
            *fn_h = 0.0;
            return Ok(());
        }

        // Cache miss: materialize and shift SceneItems only for this changed page.
        let mut items: Vec<SceneItem> = Vec::new();
        let mut bib_list_items: Vec<SceneItem> = Vec::new();
        for chunk in chunks.drain(..) {
            if let Some(line) = chunk.block.lines.get(chunk.line_idx) {
                let mut line_items = line.items.clone();
                shift_items(&mut line_items, config.margin_left, chunk.y);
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
                                opacity: 1.0,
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
                    opacity: 1.0,
                    children: bib_list_items,
                },
            )?;
            items.push(list_group);
        }

        // Place collected footnotes at the bottom of the content box above a thin rule.
        if !footnotes.is_empty() {
            let mut fy = config.margin_top + max_height - *fn_h + 4.0;
            if let Ok(stroke) = StrokeStyle::solid(Color::BLACK, 0.45) {
                items.push(SceneItem {
                    id: ItemId::from_span(SpanId::DETACHED, page_idx.saturating_mul(1000) + 1),
                    bbox: Rect {
                        x: config.margin_left,
                        y: fy - 3.0,
                        width: (max_width * 0.35).max(36.0),
                        height: 0.45,
                    },
                    span: SpanId::DETACHED,
                    struct_tag: Some(StructTag::Artifact),
                    kind: SceneKind::Path(PathItem {
                        commands: vec![
                            PathCmd::MoveTo(Point {
                                x: config.margin_left,
                                y: fy - 3.0,
                            }),
                            PathCmd::LineTo(Point {
                                x: config.margin_left + (max_width * 0.35).max(36.0),
                                y: fy - 3.0,
                            }),
                        ],
                        fill: None,
                        stroke: Some(stroke),
                    }),
                });
            }
            for mut f in footnotes.drain(..) {
                shift_items(&mut f.items, config.margin_left, fy);
                items.extend(f.items);
                fy += f.height;
            }
            *fn_h = 0.0;
        }

        // Emit centered running page number (1-based) tagged as StructTag::Artifact.
        emit_page_number(
            page_idx,
            page_size,
            config.margin_bottom,
            base_style.regular_font,
            raw_world,
            &mut items,
        );

        let scene = Arc::new(PageScene::new(page_idx, page_size, items, resources)?);
        let idx = page_idx as usize;
        if let Some(slot) = page_cache.get_mut(idx) {
            slot.fingerprint = fp;
            slot.scene = Arc::clone(&scene);
        } else {
            page_cache.push(CachedPage {
                fingerprint: fp,
                scene: Arc::clone(&scene),
            });
        }
        updated_pages.push(page_idx);
        pages.push(scene);
        Ok(())
    };

    for block in blocks {
        cancel.check()?;

        if matches!(block, DocBlock::PageBreak) {
            if !cur_chunks.is_empty() {
                flush_page(
                    cur_page_idx,
                    &mut cur_chunks,
                    &mut cur_footnotes,
                    &mut footnote_height_used,
                    &mut pages,
                    &mut updated_pages,
                )?;
                cur_page_idx += 1;
                cur_y = 0.0;
                if stop_after_page.is_some_and(|vp| cur_page_idx > vp) {
                    break;
                }
            }
            continue;
        }

        let (laid_blocks, h, m) = layout_doc_block(
            block,
            max_width,
            base_style,
            &prev_aux.toc_entries,
            tracked_world,
            raw_world,
        );
        cache_hits = cache_hits.saturating_add(h);
        cache_misses = cache_misses.saturating_add(m);

        // Remember the page where this block's first line lands for `\label` & TOC tracking.
        let mut block_landing_page: Option<u32> = None;

        for (laid_idx, laid) in laid_blocks.into_iter().enumerate() {
            unresolved_refs.extend(laid.unresolved_refs.iter().cloned());
            let mut pending_footnotes = laid.footnotes.clone();
            let extra_fn_h: f64 = if pending_footnotes.is_empty() {
                0.0
            } else {
                let sum: f64 = pending_footnotes.iter().map(|f| f.height).sum();
                sum + if cur_footnotes.is_empty() { 10.0 } else { 0.0 }
            };

            let avail_h = (max_height - footnote_height_used - extra_fn_h).max(36.0);
            let total_h: f64 = laid.lines.iter().map(|l| l.height).sum();
            let sb = if cur_y > 0.0 { laid.space_before } else { 0.0 };

            // Keep-together / keep-with-next / orphan avoidance.
            if laid.keep_together && cur_y > 0.0 && cur_y + sb + total_h > avail_h {
                flush_page(
                    cur_page_idx,
                    &mut cur_chunks,
                    &mut cur_footnotes,
                    &mut footnote_height_used,
                    &mut pages,
                    &mut updated_pages,
                )?;
                cur_page_idx += 1;
                cur_y = 0.0;
                if stop_after_page.is_some_and(|vp| cur_page_idx > vp) {
                    return Ok(PaginateOutput {
                        pages,
                        updated_pages,
                        aux_state: aux,
                        unresolved_refs,
                        cache_hits,
                        cache_misses,
                    });
                }
            } else if laid.keep_with_next && cur_y > 0.0 && cur_y + sb + total_h + 28.0 > avail_h {
                flush_page(
                    cur_page_idx,
                    &mut cur_chunks,
                    &mut cur_footnotes,
                    &mut footnote_height_used,
                    &mut pages,
                    &mut updated_pages,
                )?;
                cur_page_idx += 1;
                cur_y = 0.0;
                if stop_after_page.is_some_and(|vp| cur_page_idx > vp) {
                    return Ok(PaginateOutput {
                        pages,
                        updated_pages,
                        aux_state: aux,
                        unresolved_refs,
                        cache_hits,
                        cache_misses,
                    });
                }
            }

            // Add space before when not at top of page.
            if cur_y > 0.0 {
                cur_y += laid.space_before;
            }

            let num_lines = laid.lines.len();
            // Orphan penalty: avoid placing just 1 line of a >= 4 line paragraph at the bottom.
            if !laid.keep_together
                && num_lines >= 4
                && cur_y > 0.0
                && let (Some(l0), Some(l1)) = (laid.lines.first(), laid.lines.get(1))
                && cur_y + l0.height + l1.height > avail_h
            {
                flush_page(
                    cur_page_idx,
                    &mut cur_chunks,
                    &mut cur_footnotes,
                    &mut footnote_height_used,
                    &mut pages,
                    &mut updated_pages,
                )?;
                cur_page_idx += 1;
                cur_y = 0.0;
                if stop_after_page.is_some_and(|vp| cur_page_idx > vp) {
                    return Ok(PaginateOutput {
                        pages,
                        updated_pages,
                        aux_state: aux,
                        unresolved_refs,
                        cache_hits,
                        cache_misses,
                    });
                }
            }

            // Attach footnotes to the page hosting the anchor.
            if !pending_footnotes.is_empty() {
                footnote_height_used += extra_fn_h;
                cur_footnotes.append(&mut pending_footnotes);
            }

            let mut entry_landing: Option<(u32, f64)> = None;
            for (l_idx, line) in laid.lines.iter().enumerate() {
                let effective_avail = (max_height - footnote_height_used).max(36.0);
                // Widow penalty: avoid stranding the very last line of a >= 4 line paragraph alone.
                let is_penultimate = num_lines >= 4 && l_idx + 2 == num_lines;
                let must_break = cur_y > 0.0 && (cur_y + line.height > effective_avail);
                let widow_break = is_penultimate
                    && cur_y > 0.0
                    && laid
                        .lines
                        .get(l_idx + 1)
                        .is_some_and(|last| cur_y + line.height + last.height > effective_avail);

                if must_break || widow_break {
                    flush_page(
                        cur_page_idx,
                        &mut cur_chunks,
                        &mut cur_footnotes,
                        &mut footnote_height_used,
                        &mut pages,
                        &mut updated_pages,
                    )?;
                    cur_page_idx += 1;
                    cur_y = 0.0;
                    if stop_after_page.is_some_and(|vp| cur_page_idx > vp) {
                        return Ok(PaginateOutput {
                            pages,
                            updated_pages,
                            aux_state: aux,
                            unresolved_refs,
                            cache_hits,
                            cache_misses,
                        });
                    }
                }

                if block_landing_page.is_none() {
                    block_landing_page = Some(cur_page_idx + 1);
                }

                let abs_y = config.margin_top + cur_y;
                if entry_landing.is_none() {
                    entry_landing = Some((cur_page_idx, abs_y));
                }
                cur_chunks.push(PlacedChunk {
                    block: Arc::clone(&laid),
                    line_idx: l_idx,
                    y: abs_y,
                    content_hash: line.content_hash,
                });
                cur_y += line.height;
            }

            if let DocBlock::Bibliography { entries, .. } = block
                && laid_idx >= 1
                && let Some(entry) = entries.get(laid_idx - 1)
                && let Some((target_page, target_y)) = entry_landing
                && let Some(cit) = aux.citations.get_mut(&entry.key_lower)
            {
                cit.target_page = Some(target_page);
                cit.target_y_qpt = Some(PtQuant::from_pt(target_y).into_raw());
            }

            if !laid.lines.is_empty() {
                cur_y += laid.space_after;
            }
        }

        let landing_page = block_landing_page.unwrap_or(cur_page_idx + 1);
        for label in block.labels() {
            aux.labels.insert(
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
            aux.toc_entries.push(TocEntry {
                level: *level,
                number: number.clone(),
                title: plain_title.clone(),
                page_num: landing_page,
                span_id: para.span_id,
            });
        }
    }

    if !cur_chunks.is_empty() || pages.is_empty() {
        flush_page(
            cur_page_idx,
            &mut cur_chunks,
            &mut cur_footnotes,
            &mut footnote_height_used,
            &mut pages,
            &mut updated_pages,
        )?;
    }

    if stop_after_page.is_none() {
        page_cache.truncate(pages.len());
    }

    Ok(PaginateOutput {
        pages,
        updated_pages,
        aux_state: aux,
        unresolved_refs,
        cache_hits,
        cache_misses,
    })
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
