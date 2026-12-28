use std::hash::{Hash, Hasher};
use std::sync::Arc;

use comemo::Tracked;
use hlx_scene::{
    Color, FillRule, FillStyle, FontId, GlyphRun, ImageItem, ItemId, LinkAnnotation, LinkTarget,
    PathCmd, PathItem, Point, PositionedGlyph, Rect, SceneItem, SceneKind, StrokeStyle, StructTag,
    Transform2D,
};
use hlx_span::SpanId;

use crate::eval::{
    CiteKind, DisplayMathKind, DisplayMathRow, DocBlock, FloatKind, HashedParagraph, InlineAtom,
    ResolvedFigureImage, TableCell, TableColAlign, TableRow, TableRuleKind, TextStyle,
};
use crate::flow::LABEL_SEP_PT;
use crate::font::{FontBytes, FontSlot, shape_text_run, space_glyph_id};
use crate::math::{
    LaidOutMath, MathFontData, MathFontIds, SpanResolver, layout_math_node, parse_math,
    shift_items, split_top_level_cols,
};
use crate::world::{EvalWorld, TocEntry, record_memo_miss};

/// Quantized floating-point length in `1e-4 pt` units (`-0.0` canonicalized to `0`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct PtQuant(i64);

impl PtQuant {
    pub(crate) fn from_pt(pt: f64) -> Self {
        let v = if !pt.is_finite() || pt == 0.0 {
            0.0
        } else {
            pt
        };
        Self((v * 10_000.0).round() as i64)
    }

    pub(crate) fn to_pt(self) -> f64 {
        (self.0 as f64) / 10_000.0
    }

    pub(crate) fn into_raw(self) -> i64 {
        self.0
    }
}

/// Stable `O(1)`-hashable style key passed to `#[comemo::memoize]` layout functions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct ParagraphStyleKey {
    pub(crate) regular_font: FontId,
    pub(crate) bold_font: FontId,
    pub(crate) italic_font: FontId,
    pub(crate) bold_italic_font: FontId,
    pub(crate) mono_font: FontId,
    pub(crate) math_font: FontId,
    pub(crate) base_size_dp: u32,
    pub(crate) line_height: PtQuant,
    pub(crate) indent: PtQuant,
    pub(crate) hanging_indent: PtQuant,
    pub(crate) centered: bool,
    pub(crate) struct_kind: StructKindKey,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum StructKindKey {
    Paragraph,
    Heading(u8),
    ListItem,
    FigureCaption,
    FigureBody,
    TableCell,
}

impl StructKindKey {
    fn to_struct_tag(self) -> StructTag {
        match self {
            Self::Paragraph => StructTag::Paragraph,
            Self::Heading(l) => StructTag::Heading(l.max(1)),
            Self::ListItem => StructTag::ListItem,
            Self::FigureCaption => StructTag::Paragraph,
            Self::FigureBody => StructTag::Figure {
                alt_text: "Figure".to_owned(),
            },
            Self::TableCell => StructTag::Table,
        }
    }
}

impl ParagraphStyleKey {
    pub(crate) fn font_for_slot(self, slot: FontSlot) -> FontId {
        match slot {
            FontSlot::SerifRegular => self.regular_font,
            FontSlot::SerifBold => self.bold_font,
            FontSlot::SerifItalic => self.italic_font,
            FontSlot::SerifBoldItalic => self.bold_italic_font,
            FontSlot::MonoRegular => self.mono_font,
            FontSlot::MathRegular => self.math_font,
        }
    }

    pub(crate) fn math_font_ids(self) -> MathFontIds {
        MathFontIds {
            math: self.math_font,
            regular: self.regular_font,
            bold: self.bold_font,
            italic: self.italic_font,
            mono: self.mono_font,
        }
    }
}

/// Cheap `O(1)`-hashable wrapper around an inline math atom.
#[derive(Debug, Clone)]
pub(crate) struct HashedInlineMath {
    pub(crate) span_id: SpanId,
    pub(crate) content_hash: [u8; 32],
    pub(crate) latex: String,
    pub(crate) size_dp: u32,
    pub(crate) color: [u8; 4],
}

impl PartialEq for HashedInlineMath {
    fn eq(&self, other: &Self) -> bool {
        self.span_id == other.span_id
            && self.content_hash == other.content_hash
            && self.size_dp == other.size_dp
            && self.color == other.color
    }
}
impl Eq for HashedInlineMath {}
impl Hash for HashedInlineMath {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.span_id.hash(state);
        self.content_hash.hash(state);
        self.size_dp.hash(state);
        self.color.hash(state);
    }
}

/// Cheap `O(1)`-hashable wrapper around a display math block.
#[derive(Debug, Clone)]
pub(crate) struct HashedMath {
    pub(crate) span_id: SpanId,
    pub(crate) content_hash: [u8; 32],
    pub(crate) kind: DisplayMathKind,
    pub(crate) alt_latex: String,
    pub(crate) rows: Arc<Vec<DisplayMathRow>>,
}

impl PartialEq for HashedMath {
    fn eq(&self, other: &Self) -> bool {
        self.span_id == other.span_id && self.content_hash == other.content_hash
    }
}
impl Eq for HashedMath {}
impl Hash for HashedMath {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.span_id.hash(state);
        self.content_hash.hash(state);
    }
}

/// Cheap `O(1)`-hashable wrapper around a verbatim block.
#[derive(Debug, Clone)]
pub(crate) struct HashedVerbatim {
    pub(crate) span_id: SpanId,
    pub(crate) content_hash: [u8; 32],
    pub(crate) lines: Arc<Vec<String>>,
}

impl PartialEq for HashedVerbatim {
    fn eq(&self, other: &Self) -> bool {
        self.span_id == other.span_id && self.content_hash == other.content_hash
    }
}
impl Eq for HashedVerbatim {}
impl Hash for HashedVerbatim {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.span_id.hash(state);
        self.content_hash.hash(state);
    }
}

/// Cheap `O(1)`-hashable wrapper around a table block.
#[derive(Debug, Clone)]
pub(crate) struct HashedTable {
    pub(crate) span_id: SpanId,
    pub(crate) content_hash: [u8; 32],
    pub(crate) col_specs: Vec<TableColAlign>,
    pub(crate) vrules: Vec<u8>,
    pub(crate) rows: Arc<Vec<TableRow>>,
}

impl PartialEq for HashedTable {
    fn eq(&self, other: &Self) -> bool {
        self.span_id == other.span_id && self.content_hash == other.content_hash
    }
}
impl Eq for HashedTable {}
impl Hash for HashedTable {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.span_id.hash(state);
        self.content_hash.hash(state);
    }
}

/// Single visual line produced by memoized paragraph layout (origin at line top-left).
#[derive(Debug, Clone)]
pub(crate) struct LaidOutLine {
    pub(crate) items: Vec<SceneItem>,
    pub(crate) height: f64,
    pub(crate) content_hash: [u8; 32],
}

/// Extracted footnote rendered at the bottom of the page holding its anchor line.
#[derive(Debug, Clone)]
pub(crate) struct LaidOutFootnote {
    pub(crate) items: Vec<SceneItem>,
    pub(crate) height: f64,
    pub(crate) content_hash: [u8; 32],
}

/// Memoized layout output for a document block.
#[derive(Debug, Clone)]
pub(crate) struct LaidOutBlock {
    pub(crate) lines: Vec<LaidOutLine>,
    pub(crate) space_before: f64,
    pub(crate) space_after: f64,
    pub(crate) keep_together: bool,
    pub(crate) keep_with_next: bool,
    pub(crate) footnotes: Vec<LaidOutFootnote>,
    pub(crate) unresolved_refs: Vec<(String, SpanId)>,
    pub(crate) is_bib_list_item: bool,
}

/// Lays out a single paragraph (or heading/list item/caption) using `comemo` constrained
/// memoization and Knuth–Plass optimal line breaking with greedy fallback.
#[comemo::memoize]
pub(crate) fn layout_paragraph_memo(
    block: HashedParagraph,
    max_width: PtQuant,
    style: ParagraphStyleKey,
    prefix_label: Option<String>,
    world: Tracked<dyn EvalWorld + '_>,
) -> Arc<LaidOutBlock> {
    record_memo_miss();

    let max_w = max_width.to_pt().max(36.0);
    let mut unresolved_refs = Vec::new();
    let mut footnotes = Vec::new();
    let mut occ = 0u32;

    // Left edge of a right-aligned list label.
    let mut label_indent = 0.0f64;

    // Expand inline atoms into shaped Knuth–Plass tokens, tracking per-label dependencies!
    let mut tokens: Vec<KpToken> = Vec::new();

    // Cache font_bytes/font_metrics per FontSlot inside this paragraph so `Tracked<dyn EvalWorld>`
    // records at most one constraint per distinct font used in the paragraph.
    let mut font_bytes_cache: [Option<Option<crate::font::FontBytes>>; 6] = [const { None }; 6];
    let mut font_metrics_cache: [Option<Option<crate::font::FontMetricsInfo>>; 6] =
        [const { None }; 6];
    let mut get_bytes = |slot: FontSlot, font_id: FontId| -> Option<crate::font::FontBytes> {
        let idx = slot as usize;
        if let Some(cached) = &font_bytes_cache[idx] {
            return cached.clone();
        }
        let val = world.font_bytes(font_id);
        font_bytes_cache[idx] = Some(val.clone());
        val
    };
    let mut get_space_w = |slot: FontSlot, font_id: FontId, font_size_pt: f32| -> f64 {
        let idx = slot as usize;
        let metrics = if let Some(cached) = font_metrics_cache[idx] {
            cached
        } else {
            let val = world.font_metrics(font_id);
            font_metrics_cache[idx] = Some(val);
            val
        };
        let ratio = metrics.map_or(0.28, |m| m.space_ratio);
        (f64::from(ratio) * f64::from(font_size_pt)).max(1.5)
    };

    if let Some(prefix) = &prefix_label {
        let slot = FontSlot::SerifRegular;
        let font_id = style.regular_font;
        let bytes = get_bytes(slot, font_id);
        let size_pt = (style.base_size_dp as f32) / 10.0;
        let adv = shape_advance(bytes.as_ref().map(|b| b.as_slice()), size_pt, prefix);
        let item = make_glyph_run_item(
            font_id,
            bytes.as_ref().map(|b| b.as_slice()),
            size_pt,
            Color::BLACK,
            prefix,
            block.span_id,
            style.struct_kind.to_struct_tag(),
            &mut occ,
        );
        if let Some(it) = item {
            tokens.push(KpToken::InlineBox {
                width: adv,
                items: vec![it],
                ascent: f64::from(size_pt) * 0.78,
                descent: f64::from(size_pt) * 0.22,
            });
            let hang = style.hanging_indent.to_pt();
            if hang > 0.0 {
                let gap = (hang - adv).max(4.0);
                tokens.push(KpToken::InlineBox {
                    width: gap,
                    items: Vec::new(),
                    ascent: f64::from(size_pt) * 0.78,
                    descent: f64::from(size_pt) * 0.22,
                });
            } else {
                let sp_w = get_space_w(slot, font_id, size_pt);
                tokens.push(KpToken::Glue {
                    width: sp_w,
                    stretch: sp_w * 0.5,
                    shrink: sp_w * 0.2,
                });
            }
        }
    }

    for atom in block.atoms.iter() {
        match atom {
            InlineAtom::Text {
                text,
                style: ts,
                span,
            } => {
                let slot = ts.font_slot();
                let font_id = style.font_for_slot(slot);
                let bytes = get_bytes(slot, font_id);
                let size_pt = ts.size_pt();
                let sp_w = get_space_w(slot, font_id, size_pt);
                push_text_tokens(
                    text,
                    font_id,
                    bytes.as_ref().map(|b| b.as_slice()),
                    size_pt,
                    ts.scene_color(),
                    ts.underline,
                    *span,
                    style.struct_kind.to_struct_tag(),
                    sp_w,
                    &mut occ,
                    &mut tokens,
                );
            }
            InlineAtom::Ref {
                key,
                eqref,
                style: ts,
                span,
            } => {
                // Fine-grained comemo read: only this label key is recorded!
                let resolved = world.resolve_label(key);
                let text = match resolved {
                    Some(t) => {
                        if *eqref {
                            format!("({})", t.section_num)
                        } else {
                            t.section_num
                        }
                    }
                    None => {
                        unresolved_refs.push((key.clone(), *span));
                        if *eqref {
                            "(??)".to_owned()
                        } else {
                            "??".to_owned()
                        }
                    }
                };
                let slot = ts.font_slot();
                let font_id = style.font_for_slot(slot);
                let bytes = get_bytes(slot, font_id);
                let size_pt = ts.size_pt();
                let sp_w = get_space_w(slot, font_id, size_pt);
                push_text_tokens(
                    &text,
                    font_id,
                    bytes.as_ref().map(|b| b.as_slice()),
                    size_pt,
                    ts.scene_color(),
                    ts.underline,
                    *span,
                    style.struct_kind.to_struct_tag(),
                    sp_w,
                    &mut occ,
                    &mut tokens,
                );
            }
            InlineAtom::PageRef {
                key,
                style: ts,
                span,
            } => {
                let resolved = world.resolve_label(key);
                let text = match resolved {
                    Some(t) => t.page_num.to_string(),
                    None => {
                        unresolved_refs.push((key.clone(), *span));
                        "??".to_owned()
                    }
                };
                let slot = ts.font_slot();
                let font_id = style.font_for_slot(slot);
                let bytes = get_bytes(slot, font_id);
                let size_pt = ts.size_pt();
                let sp_w = get_space_w(slot, font_id, size_pt);
                push_text_tokens(
                    &text,
                    font_id,
                    bytes.as_ref().map(|b| b.as_slice()),
                    size_pt,
                    ts.scene_color(),
                    ts.underline,
                    *span,
                    style.struct_kind.to_struct_tag(),
                    sp_w,
                    &mut occ,
                    &mut tokens,
                );
            }
            InlineAtom::Cite {
                keys,
                pre_note,
                post_note,
                kind,
                style: ts,
                span,
            } => {
                let slot = ts.font_slot();
                let font_id = style.font_for_slot(slot);
                let bytes = get_bytes(slot, font_id);
                let font_slice = bytes.as_ref().map(|b| b.as_slice());
                let size_pt = ts.size_pt();
                let sp_w = get_space_w(slot, font_id, size_pt);
                let struct_tag = style.struct_kind.to_struct_tag();

                let resolved: Vec<Option<crate::world::CitationTarget>> =
                    keys.iter().map(|k| world.resolve_citation(k)).collect();

                if *kind == CiteKind::Citet && !keys.is_empty() {
                    for (idx, cit_opt) in resolved.iter().enumerate() {
                        if idx > 0 {
                            let sep = if resolved.len() == 2 { " and " } else { ", " };
                            push_text_tokens(
                                sep,
                                font_id,
                                font_slice,
                                size_pt,
                                ts.scene_color(),
                                ts.underline,
                                *span,
                                struct_tag.clone(),
                                sp_w,
                                &mut occ,
                                &mut tokens,
                            );
                        }
                        if let Some(cit) = cit_opt {
                            push_text_tokens(
                                &cit.author_short,
                                font_id,
                                font_slice,
                                size_pt,
                                ts.scene_color(),
                                ts.underline,
                                *span,
                                struct_tag.clone(),
                                sp_w,
                                &mut occ,
                                &mut tokens,
                            );
                            tokens.push(KpToken::Glue {
                                width: sp_w,
                                stretch: sp_w * 0.5,
                                shrink: sp_w * 0.25,
                            });
                            let note_for_last = if idx + 1 == resolved.len() {
                                post_note.as_deref()
                            } else {
                                None
                            };
                            if note_for_last.is_none() {
                                let bracketed = format!("[{}]", cit.label);
                                push_citation_box(
                                    &bracketed,
                                    cit,
                                    font_id,
                                    font_slice,
                                    size_pt,
                                    ts.scene_color(),
                                    *span,
                                    struct_tag.clone(),
                                    &mut occ,
                                    &mut tokens,
                                );
                            } else {
                                push_plain_inline_box(
                                    "[",
                                    font_id,
                                    font_slice,
                                    size_pt,
                                    ts.scene_color(),
                                    *span,
                                    struct_tag.clone(),
                                    &mut occ,
                                    &mut tokens,
                                );
                                push_citation_box(
                                    &cit.label,
                                    cit,
                                    font_id,
                                    font_slice,
                                    size_pt,
                                    ts.scene_color(),
                                    *span,
                                    struct_tag.clone(),
                                    &mut occ,
                                    &mut tokens,
                                );
                                if let Some(note) = note_for_last {
                                    push_text_tokens(
                                        &format!(", {note}"),
                                        font_id,
                                        font_slice,
                                        size_pt,
                                        ts.scene_color(),
                                        ts.underline,
                                        *span,
                                        struct_tag.clone(),
                                        sp_w,
                                        &mut occ,
                                        &mut tokens,
                                    );
                                }
                                push_plain_inline_box(
                                    "]",
                                    font_id,
                                    font_slice,
                                    size_pt,
                                    ts.scene_color(),
                                    *span,
                                    struct_tag.clone(),
                                    &mut occ,
                                    &mut tokens,
                                );
                            }
                        } else {
                            push_plain_inline_box(
                                "[?]",
                                font_id,
                                font_slice,
                                size_pt,
                                ts.scene_color(),
                                *span,
                                struct_tag.clone(),
                                &mut occ,
                                &mut tokens,
                            );
                        }
                    }
                } else if keys.len() == 1 && pre_note.is_none() && post_note.is_none() {
                    match &resolved[0] {
                        Some(cit) => {
                            let bracketed = format!("[{}]", cit.label);
                            push_citation_box(
                                &bracketed,
                                cit,
                                font_id,
                                font_slice,
                                size_pt,
                                ts.scene_color(),
                                *span,
                                struct_tag,
                                &mut occ,
                                &mut tokens,
                            );
                        }
                        None => {
                            push_plain_inline_box(
                                "[?]",
                                font_id,
                                font_slice,
                                size_pt,
                                ts.scene_color(),
                                *span,
                                struct_tag,
                                &mut occ,
                                &mut tokens,
                            );
                        }
                    }
                } else {
                    push_plain_inline_box(
                        "[",
                        font_id,
                        font_slice,
                        size_pt,
                        ts.scene_color(),
                        *span,
                        struct_tag.clone(),
                        &mut occ,
                        &mut tokens,
                    );
                    if let Some(pre) = pre_note {
                        push_text_tokens(
                            &format!("{pre} "),
                            font_id,
                            font_slice,
                            size_pt,
                            ts.scene_color(),
                            ts.underline,
                            *span,
                            struct_tag.clone(),
                            sp_w,
                            &mut occ,
                            &mut tokens,
                        );
                    }
                    if keys.is_empty() {
                        push_plain_inline_box(
                            "?",
                            font_id,
                            font_slice,
                            size_pt,
                            ts.scene_color(),
                            *span,
                            struct_tag.clone(),
                            &mut occ,
                            &mut tokens,
                        );
                    } else {
                        for (idx, cit_opt) in resolved.iter().enumerate() {
                            if idx > 0 {
                                push_plain_inline_box(
                                    ",",
                                    font_id,
                                    font_slice,
                                    size_pt,
                                    ts.scene_color(),
                                    *span,
                                    struct_tag.clone(),
                                    &mut occ,
                                    &mut tokens,
                                );
                                tokens.push(KpToken::Glue {
                                    width: sp_w,
                                    stretch: sp_w * 0.4,
                                    shrink: sp_w * 0.2,
                                });
                            }
                            match cit_opt {
                                Some(cit) => {
                                    push_citation_box(
                                        &cit.label,
                                        cit,
                                        font_id,
                                        font_slice,
                                        size_pt,
                                        ts.scene_color(),
                                        *span,
                                        struct_tag.clone(),
                                        &mut occ,
                                        &mut tokens,
                                    );
                                }
                                None => {
                                    push_plain_inline_box(
                                        "?",
                                        font_id,
                                        font_slice,
                                        size_pt,
                                        ts.scene_color(),
                                        *span,
                                        struct_tag.clone(),
                                        &mut occ,
                                        &mut tokens,
                                    );
                                }
                            }
                        }
                    }
                    if let Some(post) = post_note {
                        push_plain_inline_box(
                            ",",
                            font_id,
                            font_slice,
                            size_pt,
                            ts.scene_color(),
                            *span,
                            struct_tag.clone(),
                            &mut occ,
                            &mut tokens,
                        );
                        tokens.push(KpToken::Glue {
                            width: sp_w,
                            stretch: sp_w * 0.4,
                            shrink: sp_w * 0.2,
                        });
                        push_text_tokens(
                            post,
                            font_id,
                            font_slice,
                            size_pt,
                            ts.scene_color(),
                            ts.underline,
                            *span,
                            struct_tag.clone(),
                            sp_w,
                            &mut occ,
                            &mut tokens,
                        );
                    }
                    push_plain_inline_box(
                        "]",
                        font_id,
                        font_slice,
                        size_pt,
                        ts.scene_color(),
                        *span,
                        struct_tag,
                        &mut occ,
                        &mut tokens,
                    );
                }
            }
            InlineAtom::Link {
                uri,
                label,
                style: ts,
                span,
            } => {
                let slot = ts.font_slot();
                let font_id = style.font_for_slot(slot);
                let bytes = get_bytes(slot, font_id);
                let size_pt = ts.size_pt();
                let adv = shape_advance(bytes.as_ref().map(|b| b.as_slice()), size_pt, label);
                let mut items = Vec::new();
                if let Some(it) = make_glyph_run_item(
                    font_id,
                    bytes.as_ref().map(|b| b.as_slice()),
                    size_pt,
                    ts.scene_color(),
                    label,
                    *span,
                    style.struct_kind.to_struct_tag(),
                    &mut occ,
                ) {
                    items.push(it);
                }
                let ascent = f64::from(size_pt) * 0.78;
                let descent = f64::from(size_pt) * 0.22;
                if ts.underline
                    && let Some(ul) = make_underline_item(
                        adv,
                        ts.scene_color(),
                        *span,
                        style.struct_kind.to_struct_tag(),
                        &mut occ,
                    )
                {
                    items.push(ul);
                }
                items.push(SceneItem {
                    id: ItemId::from_span(*span, occ),
                    bbox: Rect {
                        x: 0.0,
                        y: -ascent,
                        width: adv.max(0.0),
                        height: ascent + descent,
                    },
                    span: *span,
                    struct_tag: None,
                    kind: SceneKind::LinkAnnotation(LinkAnnotation {
                        rect: Rect {
                            x: 0.0,
                            y: -ascent,
                            width: adv.max(0.0),
                            height: ascent + descent,
                        },
                        target: LinkTarget::ExternalUri(uri.clone()),
                        border: None,
                    }),
                });
                occ = occ.saturating_add(1);
                tokens.push(KpToken::InlineBox {
                    width: adv,
                    items,
                    ascent,
                    descent,
                });
            }
            InlineAtom::InlineMath {
                latex,
                size_dp,
                color,
                span,
            } => {
                let hm = HashedInlineMath {
                    span_id: *span,
                    content_hash: *blake3::hash(latex.as_bytes()).as_bytes(),
                    latex: latex.clone(),
                    size_dp: *size_dp,
                    color: *color,
                };
                let laid = layout_inline_math_memo(hm, style.math_font_ids(), world);
                let mut items = laid.items.clone();
                for item in &mut items {
                    item.id = ItemId::from_span(*span, occ);
                    occ = occ.saturating_add(1);
                }
                tokens.push(KpToken::InlineBox {
                    width: laid.width,
                    items,
                    ascent: laid.ascent,
                    descent: laid.descent,
                });
            }
            InlineAtom::Footnote {
                number,
                atoms: fn_atoms,
                span,
            } => {
                // Superscript marker in body.
                let base_pt = (style.base_size_dp as f32) / 10.0;
                let sup_pt = (base_pt * 0.65).max(4.5);
                let marker = number.to_string();
                let bytes = get_bytes(FontSlot::SerifRegular, style.regular_font);
                let adv = shape_advance(bytes.as_ref().map(|b| b.as_slice()), sup_pt, &marker);
                if let Some(mut it) = make_glyph_run_item(
                    style.regular_font,
                    bytes.as_ref().map(|b| b.as_slice()),
                    sup_pt,
                    Color::BLACK,
                    &marker,
                    *span,
                    style.struct_kind.to_struct_tag(),
                    &mut occ,
                ) {
                    let dy = -(f64::from(base_pt) * 0.35);
                    shift_items(std::slice::from_mut(&mut it), 0.0, dy);
                    tokens.push(KpToken::InlineBox {
                        width: adv,
                        items: vec![it],
                        ascent: f64::from(base_pt) * 0.85,
                        descent: 0.0,
                    });
                }

                // Render footnote text line for placement at page bottom.
                let fn_text = collect_simple_text(fn_atoms);
                let full_fn = format!("{number} {fn_text}");
                let fn_pt = (base_pt * 0.82).max(6.0);
                let mut fn_items = Vec::new();
                if let Some(mut it) = make_glyph_run_item(
                    style.regular_font,
                    bytes.as_ref().map(|b| b.as_slice()),
                    fn_pt,
                    Color::BLACK,
                    &full_fn,
                    *span,
                    StructTag::Paragraph,
                    &mut occ,
                ) {
                    let baseline = f64::from(fn_pt) * 0.82;
                    shift_items(std::slice::from_mut(&mut it), 0.0, baseline);
                    fn_items.push(it);
                }
                let fn_h = f64::from(fn_pt) * 1.25;
                let fn_hash = *blake3::hash(full_fn.as_bytes()).as_bytes();
                footnotes.push(LaidOutFootnote {
                    items: fn_items,
                    height: fn_h,
                    content_hash: fn_hash,
                });
            }
            InlineAtom::Rule {
                width,
                height,
                color,
                span,
            } => {
                let w = width.resolve(max_w).min(max_w);
                let h = height.resolve(max_w).max(0.4);
                let col = Color::rgba8(color[0], color[1], color[2], color[3]);
                let rect = Rect {
                    x: 0.0,
                    y: -h,
                    width: w,
                    height: h,
                };
                let item = SceneItem {
                    id: ItemId::from_span(*span, occ),
                    bbox: rect,
                    span: *span,
                    struct_tag: Some(style.struct_kind.to_struct_tag()),
                    kind: SceneKind::Path(PathItem {
                        commands: vec![
                            PathCmd::MoveTo(Point { x: 0.0, y: -h }),
                            PathCmd::LineTo(Point { x: w, y: -h }),
                            PathCmd::LineTo(Point { x: w, y: 0.0 }),
                            PathCmd::LineTo(Point { x: 0.0, y: 0.0 }),
                            PathCmd::Close,
                        ],
                        fill: Some(FillStyle {
                            color: col,
                            rule: FillRule::NonZero,
                        }),
                        stroke: None,
                    }),
                };
                occ = occ.saturating_add(1);
                tokens.push(KpToken::InlineBox {
                    width: w,
                    items: vec![item],
                    ascent: h,
                    descent: 0.0,
                });
            }
            InlineAtom::LineBreak => {
                tokens.push(KpToken::ForcedBreak);
            }
            InlineAtom::Fill => tokens.push(KpToken::Fill),
            InlineAtom::LabelEnd { right_aligned } => {
                let label_w: f64 = tokens
                    .iter()
                    .map(|token| match token {
                        KpToken::InlineBox { width, .. } | KpToken::Glue { width, .. } => *width,
                        KpToken::Fill | KpToken::ForcedBreak => 0.0,
                    })
                    .sum();
                let hang = style.hanging_indent.to_pt();
                let gap = if *right_aligned {
                    label_indent = (hang - LABEL_SEP_PT - label_w).max(0.0);
                    (hang - label_indent - label_w).max(LABEL_SEP_PT)
                } else {
                    LABEL_SEP_PT
                };
                tokens.push(KpToken::InlineBox {
                    width: gap,
                    items: Vec::new(),
                    ascent: 0.0,
                    descent: 0.0,
                });
            }
            InlineAtom::Placeholder {
                text,
                style: ts,
                span,
            } => {
                let font_id = style.regular_font;
                let bytes = get_bytes(FontSlot::SerifRegular, font_id);
                tokens.push(placeholder_box(
                    text,
                    ts,
                    font_id,
                    bytes.as_ref().map(|b| b.as_slice()),
                    max_w,
                    *span,
                    style.struct_kind.to_struct_tag(),
                    &mut occ,
                ));
            }
        }
    }

    if style.struct_kind == StructKindKey::TableCell {
        for tok in &mut tokens {
            if let KpToken::Glue { shrink, .. } = tok {
                *shrink = 0.0;
            }
        }
    }

    let line_h = style.line_height.to_pt();
    let indent = style.indent.to_pt() + label_indent;
    let hang = style.hanging_indent.to_pt();
    // Runs in one line mostly share a font, so remembering the last lookup is enough.
    let last_space = std::cell::Cell::new(None::<(FontId, u32)>);
    let space_glyph = |font: FontId| match last_space.get() {
        Some((id, gid)) if id == font => gid,
        _ => {
            let gid = world
                .font_bytes(font)
                .map_or(0, |b| space_glyph_id(b.as_slice()));
            last_space.set(Some((font, gid)));
            gid
        }
    };
    let lines = break_into_lines(
        &tokens,
        max_w,
        indent,
        hang,
        line_h,
        style.centered,
        &space_glyph,
    );

    let (space_before, space_after, keep_together, keep_with_next) = match style.struct_kind {
        StructKindKey::Heading(1) => (14.0, 6.0, true, true),
        StructKindKey::Heading(2) => (10.0, 4.0, true, true),
        StructKindKey::Heading(_) => (8.0, 3.0, true, true),
        StructKindKey::ListItem => (1.5, 2.5, false, false),
        StructKindKey::FigureCaption => (4.0, 8.0, true, false),
        StructKindKey::FigureBody => (4.0, 4.0, true, true),
        StructKindKey::TableCell => (0.0, 0.0, false, false),
        StructKindKey::Paragraph => (0.0, 6.0, false, false),
    };

    Arc::new(LaidOutBlock {
        lines,
        space_before,
        space_after,
        keep_together,
        keep_with_next,
        footnotes,
        unresolved_refs,
        is_bib_list_item: prefix_label.is_some() && hang > 0.0,
    })
}

/// Memoized inline math layout (`$...$`, `\(...\)`) keyed on `SpanId`, content hash, and math style.
#[comemo::memoize]
pub(crate) fn layout_inline_math_memo(
    math: HashedInlineMath,
    font_ids: MathFontIds,
    world: Tracked<dyn EvalWorld + '_>,
) -> Arc<LaidOutMath> {
    record_memo_miss();

    let size_pt = (math.size_dp as f32) / 10.0;
    let col = Color::rgba8(math.color[0], math.color[1], math.color[2], math.color[3]);
    let ast = parse_math(&math.latex);

    let math_bytes = world.font_bytes(font_ids.math);
    let reg_bytes = world.font_bytes(font_ids.regular);
    let bold_bytes = world.font_bytes(font_ids.bold);
    let italic_bytes = world.font_bytes(font_ids.italic);
    let mono_bytes = world.font_bytes(font_ids.mono);
    let fonts = MathFontData {
        ids: font_ids,
        math_bytes: math_bytes.as_ref().map_or(&[], |b| b.as_slice()),
        regular_bytes: reg_bytes.as_ref().map_or(&[], |b| b.as_slice()),
        bold_bytes: bold_bytes.as_ref().map_or(&[], |b| b.as_slice()),
        italic_bytes: italic_bytes.as_ref().map_or(&[], |b| b.as_slice()),
        mono_bytes: mono_bytes.as_ref().map_or(&[], |b| b.as_slice()),
    };

    let mut occ = 0u32;
    let laid = layout_math_node(
        &ast,
        &fonts,
        size_pt,
        col,
        SpanResolver::single(math.span_id),
        &math.latex,
        false,
        &mut occ,
    );
    Arc::new(laid)
}

/// Memoized display math layout (`$$...$$`, `\[...\]`, `equation`, `align`, `gather`).
#[comemo::memoize]
pub(crate) fn layout_math_block_memo(
    block: HashedMath,
    max_width: PtQuant,
    font_ids: MathFontIds,
    base_size_dp: u32,
    world: Tracked<dyn EvalWorld + '_>,
) -> Arc<LaidOutBlock> {
    record_memo_miss();

    let max_w = max_width.to_pt();
    let size_pt = (base_size_dp as f32) / 10.0;
    let math_bytes = world.font_bytes(font_ids.math);
    let reg_bytes = world.font_bytes(font_ids.regular);
    let bold_bytes = world.font_bytes(font_ids.bold);
    let italic_bytes = world.font_bytes(font_ids.italic);
    let mono_bytes = world.font_bytes(font_ids.mono);
    let reg_slice = reg_bytes.as_ref().map_or(&[][..], |b| b.as_slice());
    let fonts = MathFontData {
        ids: font_ids,
        math_bytes: math_bytes.as_ref().map_or(&[], |b| b.as_slice()),
        regular_bytes: reg_slice,
        bold_bytes: bold_bytes.as_ref().map_or(&[], |b| b.as_slice()),
        italic_bytes: italic_bytes.as_ref().map_or(&[], |b| b.as_slice()),
        mono_bytes: mono_bytes.as_ref().map_or(&[], |b| b.as_slice()),
    };
    let mut occ = 0u32;

    let lines = match block.kind {
        DisplayMathKind::Equation => {
            let empty_row = DisplayMathRow {
                latex: String::new(),
                eq_num: None,
                span_id: block.span_id,
                line_spans: Vec::new(),
            };
            let row = block.rows.first().unwrap_or(&empty_row);
            let ast = parse_math(&row.latex);
            let spans = SpanResolver {
                default_span: row.span_id,
                line_spans: &row.line_spans,
            };
            let mut laid = layout_math_node(
                &ast,
                &fonts,
                size_pt,
                Color::BLACK,
                spans,
                &block.alt_latex,
                true,
                &mut occ,
            );

            let label_info = row.eq_num.as_ref().map(|num| {
                let lbl = format!("({num})");
                let lw = shape_advance(Some(reg_slice), size_pt, &lbl);
                (lbl, lw)
            });

            let max_math_x = label_info
                .as_ref()
                .map_or(max_w, |(_, lw)| (max_w - lw - 8.0 - laid.width).max(0.0));
            let x_shift = ((max_w - laid.width) * 0.5).max(0.0).min(max_math_x);
            let baseline_y = laid.ascent + 2.0;
            shift_items(&mut laid.items, x_shift, baseline_y);

            if let Some((lbl, lw)) = label_info
                && let Some(mut it) = make_glyph_run_item(
                    font_ids.regular,
                    Some(reg_slice),
                    size_pt,
                    Color::BLACK,
                    &lbl,
                    row.span_id,
                    StructTag::Formula {
                        alt_latex: block.alt_latex.clone(),
                    },
                    &mut occ,
                )
            {
                shift_items(
                    std::slice::from_mut(&mut it),
                    (max_w - lw).max(0.0),
                    baseline_y,
                );
                laid.items.push(it);
            }

            let height = laid.total_height() + 4.0;
            vec![LaidOutLine {
                items: laid.items,
                height,
                content_hash: block.content_hash,
            }]
        }
        DisplayMathKind::Align => {
            let mut laid_rows: Vec<Vec<LaidOutMath>> = Vec::with_capacity(block.rows.len());
            let mut num_cols = 0usize;

            for row in block.rows.iter() {
                let cols = split_top_level_cols(&row.latex);
                num_cols = num_cols.max(cols.len());
                let mut row_cells = Vec::with_capacity(cols.len());
                for (col_off, col_src) in cols {
                    let ast = parse_math(col_src);
                    let col_span = SpanResolver {
                        default_span: row.span_id,
                        line_spans: &row.line_spans,
                    }
                    .resolve(col_off);
                    let shifted_spans: Vec<(usize, SpanId)> = row
                        .line_spans
                        .iter()
                        .filter(|&&(off, _)| off >= col_off)
                        .map(|&(off, sid)| (off - col_off, sid))
                        .collect();
                    let cell_spans = SpanResolver {
                        default_span: col_span,
                        line_spans: &shifted_spans,
                    };
                    row_cells.push(layout_math_node(
                        &ast,
                        &fonts,
                        size_pt,
                        Color::BLACK,
                        cell_spans,
                        &block.alt_latex,
                        true,
                        &mut occ,
                    ));
                }
                laid_rows.push(row_cells);
            }

            let mut col_widths = vec![0.0f64; num_cols];
            for row_cells in &laid_rows {
                for (c_idx, cell) in row_cells.iter().enumerate() {
                    col_widths[c_idx] = col_widths[c_idx].max(cell.width);
                }
            }

            let mut col_x = Vec::with_capacity(num_cols);
            let mut cx = 0.0f64;
            for (c_idx, &cw) in col_widths.iter().enumerate() {
                col_x.push(cx);
                let gap = if c_idx + 1 < num_cols {
                    if c_idx % 2 == 0 {
                        0.0
                    } else {
                        f64::from(size_pt) * 2.0
                    }
                } else {
                    0.0
                };
                cx += cw + gap;
            }
            let total_w = cx;

            let max_eq_w = block
                .rows
                .iter()
                .filter_map(|r| r.eq_num.as_ref())
                .map(|n| shape_advance(Some(reg_slice), size_pt, &format!("({n})")))
                .fold(0.0f64, f64::max);
            let max_origin = if max_eq_w > 0.0 {
                (max_w - max_eq_w - 8.0 - total_w).max(0.0)
            } else {
                max_w
            };
            let x_origin = ((max_w - total_w) * 0.5).max(0.0).min(max_origin);

            let mut out_lines = Vec::with_capacity(laid_rows.len());
            for (r_idx, row_cells) in laid_rows.into_iter().enumerate() {
                let row_meta = &block.rows[r_idx];
                let mut row_asc = f64::from(size_pt) * 0.75;
                let mut row_desc = f64::from(size_pt) * 0.22;
                for cell in &row_cells {
                    row_asc = row_asc.max(cell.ascent);
                    row_desc = row_desc.max(cell.descent);
                }
                let baseline_y = row_asc + 2.0;
                let mut row_items = Vec::new();

                for (c_idx, mut cell) in row_cells.into_iter().enumerate() {
                    let cw = col_widths[c_idx];
                    let cell_x = if num_cols > 1 && c_idx % 2 == 0 {
                        x_origin + col_x[c_idx] + (cw - cell.width)
                    } else {
                        x_origin + col_x[c_idx]
                    };
                    shift_items(&mut cell.items, cell_x, baseline_y);
                    row_items.extend(cell.items);
                }

                if let Some(num) = &row_meta.eq_num {
                    let lbl = format!("({num})");
                    let lw = shape_advance(Some(reg_slice), size_pt, &lbl);
                    if let Some(mut it) = make_glyph_run_item(
                        font_ids.regular,
                        Some(reg_slice),
                        size_pt,
                        Color::BLACK,
                        &lbl,
                        row_meta.span_id,
                        StructTag::Formula {
                            alt_latex: block.alt_latex.clone(),
                        },
                        &mut occ,
                    ) {
                        shift_items(
                            std::slice::from_mut(&mut it),
                            (max_w - lw).max(0.0),
                            baseline_y,
                        );
                        row_items.push(it);
                    }
                }

                let mut rh = blake3::Hasher::new();
                rh.update(&block.content_hash);
                rh.update(&(r_idx as u32).to_le_bytes());
                out_lines.push(LaidOutLine {
                    items: row_items,
                    height: row_asc + row_desc + 6.0,
                    content_hash: *rh.finalize().as_bytes(),
                });
            }
            out_lines
        }
        DisplayMathKind::Gather => {
            let mut out_lines = Vec::with_capacity(block.rows.len());
            for (r_idx, row_meta) in block.rows.iter().enumerate() {
                let ast = parse_math(&row_meta.latex);
                let spans = SpanResolver {
                    default_span: row_meta.span_id,
                    line_spans: &row_meta.line_spans,
                };
                let mut laid = layout_math_node(
                    &ast,
                    &fonts,
                    size_pt,
                    Color::BLACK,
                    spans,
                    &block.alt_latex,
                    true,
                    &mut occ,
                );
                let label_info = row_meta.eq_num.as_ref().map(|num| {
                    let lbl = format!("({num})");
                    let lw = shape_advance(Some(reg_slice), size_pt, &lbl);
                    (lbl, lw)
                });
                let max_math_x = label_info
                    .as_ref()
                    .map_or(max_w, |(_, lw)| (max_w - lw - 8.0 - laid.width).max(0.0));
                let x_shift = ((max_w - laid.width) * 0.5).max(0.0).min(max_math_x);
                let baseline_y = laid.ascent + 2.0;
                shift_items(&mut laid.items, x_shift, baseline_y);

                if let Some((lbl, lw)) = label_info
                    && let Some(mut it) = make_glyph_run_item(
                        font_ids.regular,
                        Some(reg_slice),
                        size_pt,
                        Color::BLACK,
                        &lbl,
                        row_meta.span_id,
                        StructTag::Formula {
                            alt_latex: block.alt_latex.clone(),
                        },
                        &mut occ,
                    )
                {
                    shift_items(
                        std::slice::from_mut(&mut it),
                        (max_w - lw).max(0.0),
                        baseline_y,
                    );
                    laid.items.push(it);
                }

                let line_height = laid.total_height() + 6.0;
                let mut rh = blake3::Hasher::new();
                rh.update(&block.content_hash);
                rh.update(&(r_idx as u32).to_le_bytes());
                out_lines.push(LaidOutLine {
                    items: laid.items,
                    height: line_height,
                    content_hash: *rh.finalize().as_bytes(),
                });
            }
            out_lines
        }
    };

    Arc::new(LaidOutBlock {
        keep_together: block.rows.len() <= 6,
        lines,
        space_before: 6.0,
        space_after: 6.0,
        keep_with_next: false,
        footnotes: Vec::new(),
        unresolved_refs: Vec::new(),
        is_bib_list_item: false,
    })
}

/// Memoized `verbatim` block layout using the monospace font slot.
#[comemo::memoize]
pub(crate) fn layout_verbatim_memo(
    block: HashedVerbatim,
    mono_font: FontId,
    base_size_dp: u32,
    world: Tracked<dyn EvalWorld + '_>,
) -> Arc<LaidOutBlock> {
    record_memo_miss();

    let size_pt = ((base_size_dp as f32) / 10.0 * 0.88).max(6.5);
    let line_h = f64::from(size_pt) * 1.25;
    let bytes = world.font_bytes(mono_font);
    let mut occ = 0u32;
    let mut lines = Vec::with_capacity(block.lines.len());

    for text_line in block.lines.iter() {
        let mut items = Vec::new();
        if let Some(mut it) = make_glyph_run_item(
            mono_font,
            bytes.as_ref().map(|b| b.as_slice()),
            size_pt,
            Color::BLACK,
            text_line,
            block.span_id,
            StructTag::Paragraph,
            &mut occ,
        ) {
            shift_items(
                std::slice::from_mut(&mut it),
                12.0,
                f64::from(size_pt) * 0.85,
            );
            items.push(it);
        }
        let h = *blake3::hash(text_line.as_bytes()).as_bytes();
        lines.push(LaidOutLine {
            items,
            height: line_h,
            content_hash: h,
        });
    }

    Arc::new(LaidOutBlock {
        lines,
        space_before: 4.0,
        space_after: 6.0,
        keep_together: false,
        keep_with_next: false,
        footnotes: Vec::new(),
        unresolved_refs: Vec::new(),
        is_bib_list_item: false,
    })
}

/// Memoized `tabular` layout supporting `l`/`c`/`r`/`p{dim}`, `|`, `\multicolumn`, `\hline`,
/// `\cline`, and `booktabs` (`\toprule`, `\midrule`, `\bottomrule`).
#[comemo::memoize]
pub(crate) fn layout_table_memo(
    block: HashedTable,
    max_width: PtQuant,
    style: ParagraphStyleKey,
    world: Tracked<dyn EvalWorld + '_>,
) -> Arc<LaidOutBlock> {
    record_memo_miss();

    let max_w = max_width.to_pt().max(36.0);
    let num_cols = block.col_specs.len().max(1);
    let size_pt = ((style.base_size_dp as f32) / 10.0 * 0.94).max(6.5);
    let cell_pad_x = 6.0f64;
    let row_pad_y = 2.0f64;
    let min_row_h = f64::from(size_pt) * 1.45;
    let mut occ = 0u32;
    let mut unresolved_refs = Vec::new();

    let cell_style = ParagraphStyleKey {
        base_size_dp: (size_pt * 10.0).round().max(40.0) as u32,
        line_height: PtQuant::from_pt(f64::from(size_pt) * 1.32),
        indent: PtQuant::from_pt(0.0),
        hanging_indent: PtQuant::from_pt(0.0),
        centered: false,
        struct_kind: StructKindKey::TableCell,
        ..style
    };

    let make_cell_para = |row_idx: usize, col_idx: usize, cell: &TableCell| -> HashedParagraph {
        let mut h = blake3::Hasher::new();
        h.update(&block.content_hash);
        h.update(&(row_idx as u32).to_le_bytes());
        h.update(&(col_idx as u32).to_le_bytes());
        h.update(&(cell.atoms.len() as u32).to_le_bytes());
        HashedParagraph {
            span_id: block.span_id,
            content_hash: *h.finalize().as_bytes(),
            atoms: Arc::new(cell.atoms.clone()),
            labels: Arc::new(Vec::new()),
        }
    };

    let measure_natural_width = |laid: &LaidOutBlock| -> f64 {
        laid.lines
            .iter()
            .map(|l| {
                l.items
                    .iter()
                    .map(|it| it.bbox.max_x())
                    .fold(0.0f64, f64::max)
            })
            .fold(0.0f64, f64::max)
    };

    // Pass 1: initialize column widths from p{dim} specs and single-column cells.
    let mut col_widths = vec![16.0f64; num_cols];
    for (c_idx, spec) in block.col_specs.iter().enumerate() {
        if let TableColAlign::Paragraph { width } = spec {
            col_widths[c_idx] = width.resolve(max_w) + 2.0 * cell_pad_x;
        }
    }

    for (r_idx, row) in block.rows.iter().enumerate() {
        let TableRow::Cells(cells) = row else {
            continue;
        };
        let mut c_idx = 0usize;
        for cell in cells {
            if c_idx >= num_cols {
                break;
            }
            let span = cell.span_cols.max(1).min(num_cols - c_idx);
            let eff_align = cell.override_align.unwrap_or_else(|| {
                block
                    .col_specs
                    .get(c_idx)
                    .copied()
                    .unwrap_or(TableColAlign::Left)
            });
            if span == 1 && !matches!(eff_align, TableColAlign::Paragraph { .. }) {
                let para = make_cell_para(r_idx, c_idx, cell);
                let laid = layout_paragraph_memo(
                    para,
                    PtQuant::from_pt(10_000.0),
                    cell_style,
                    None,
                    world,
                );
                let nat_w = measure_natural_width(&laid);
                col_widths[c_idx] = col_widths[c_idx].max(nat_w + 2.0 * cell_pad_x);
            }
            c_idx += span;
        }
    }

    // Pass 2: expand spanned columns if \multicolumn content needs more width.
    for (r_idx, row) in block.rows.iter().enumerate() {
        let TableRow::Cells(cells) = row else {
            continue;
        };
        let mut c_idx = 0usize;
        for cell in cells {
            if c_idx >= num_cols {
                break;
            }
            let span = cell.span_cols.max(1).min(num_cols - c_idx);
            if span > 1 {
                let end_c = (c_idx + span).min(num_cols);
                let spanned_w: f64 = col_widths[c_idx..end_c].iter().sum();
                let needed = match cell.override_align {
                    Some(TableColAlign::Paragraph { width }) => {
                        width.resolve(max_w) + 2.0 * cell_pad_x
                    }
                    _ => {
                        let para = make_cell_para(r_idx, c_idx, cell);
                        let laid = layout_paragraph_memo(
                            para,
                            PtQuant::from_pt(10_000.0),
                            cell_style,
                            None,
                            world,
                        );
                        measure_natural_width(&laid) + 2.0 * cell_pad_x
                    }
                };
                if needed > spanned_w {
                    let extra = (needed - spanned_w) / (span as f64);
                    for cw in &mut col_widths[c_idx..end_c] {
                        *cw += extra;
                    }
                }
            }
            c_idx += span;
        }
    }

    let total_w: f64 = col_widths.iter().sum();
    if total_w > max_w && total_w > 0.0 {
        let scale = max_w / total_w;
        for cw in &mut col_widths {
            *cw *= scale;
        }
    }
    let table_w: f64 = col_widths.iter().sum();
    let table_x = ((max_w - table_w) * 0.5).max(0.0);

    let mut col_x = Vec::with_capacity(num_cols + 1);
    let mut acc_x = table_x;
    col_x.push(acc_x);
    for &cw in &col_widths {
        acc_x += cw;
        col_x.push(acc_x);
    }

    let mut lines = Vec::new();
    for (r_idx, row) in block.rows.iter().enumerate() {
        match row {
            TableRow::Rule(rule_kind) => {
                let (x0, x1, thickness, stroke_y, line_h, tag_byte) = match *rule_kind {
                    TableRuleKind::HLine => (table_x, table_x + table_w, 0.6, 1.0, 2.0, 0x11u8),
                    TableRuleKind::TopRule => (table_x, table_x + table_w, 0.8, 2.4, 5.8, 0x12u8),
                    TableRuleKind::MidRule => (table_x, table_x + table_w, 0.5, 2.75, 5.5, 0x13u8),
                    TableRuleKind::BottomRule => {
                        (table_x, table_x + table_w, 0.8, 3.4, 5.8, 0x14u8)
                    }
                    TableRuleKind::CLine { start_col, end_col } => {
                        let c0 = start_col.saturating_sub(1).min(num_cols.saturating_sub(1));
                        let c1 = end_col.min(num_cols).max(c0 + 1);
                        (col_x[c0], col_x[c1], 0.5, 1.5, 3.0, 0x15u8)
                    }
                };
                let mut items = Vec::new();
                if x1 > x0
                    && let Ok(stroke) = StrokeStyle::solid(Color::BLACK, thickness)
                {
                    items.push(SceneItem {
                        id: ItemId::from_span(block.span_id, occ),
                        bbox: Rect {
                            x: x0,
                            y: (stroke_y - thickness * 0.5).max(0.0),
                            width: x1 - x0,
                            height: thickness,
                        },
                        span: block.span_id,
                        struct_tag: Some(StructTag::Table),
                        kind: SceneKind::Path(PathItem {
                            commands: vec![
                                PathCmd::MoveTo(Point { x: x0, y: stroke_y }),
                                PathCmd::LineTo(Point { x: x1, y: stroke_y }),
                            ],
                            fill: None,
                            stroke: Some(stroke),
                        }),
                    });
                    occ = occ.saturating_add(1);
                }
                let mut rh = blake3::Hasher::new();
                rh.update(&[tag_byte]);
                rh.update(&PtQuant::from_pt(x0).into_raw().to_le_bytes());
                rh.update(&PtQuant::from_pt(x1).into_raw().to_le_bytes());
                lines.push(LaidOutLine {
                    items,
                    height: line_h,
                    content_hash: *rh.finalize().as_bytes(),
                });
            }
            TableRow::Cells(cells) => {
                let mut row_vrules = if block.vrules.len() == num_cols + 1 {
                    block.vrules.clone()
                } else {
                    vec![0u8; num_cols + 1]
                };

                struct LaidCell {
                    cell_left: f64,
                    cell_w: f64,
                    align: TableColAlign,
                    laid: Arc<LaidOutBlock>,
                }

                let mut laid_cells: Vec<LaidCell> = Vec::with_capacity(cells.len());
                let mut max_cell_h = 0.0f64;
                let mut c_idx = 0usize;

                for cell in cells {
                    if c_idx >= num_cols {
                        break;
                    }
                    let span = cell.span_cols.max(1).min(num_cols - c_idx);
                    let end_c = (c_idx + span).min(num_cols);
                    let cell_left = col_x[c_idx];
                    let cell_right = col_x[end_c];
                    let cell_w = cell_right - cell_left;

                    if span > 1 {
                        for vr in &mut row_vrules[(c_idx + 1)..end_c] {
                            *vr = 0;
                        }
                    }
                    if let Some(lv) = cell.left_vrule {
                        row_vrules[c_idx] = lv;
                    }
                    if let Some(rv) = cell.right_vrule {
                        row_vrules[end_c] = rv;
                    }

                    let eff_align = cell.override_align.unwrap_or_else(|| {
                        block
                            .col_specs
                            .get(c_idx)
                            .copied()
                            .unwrap_or(TableColAlign::Left)
                    });

                    let wrap_w = match eff_align {
                        TableColAlign::Paragraph { width } => {
                            let target = width.resolve(max_w);
                            (cell_w - 2.0 * cell_pad_x).min(target).max(12.0)
                        }
                        _ => 10_000.0,
                    };

                    let para = make_cell_para(r_idx, c_idx, cell);
                    let laid = layout_paragraph_memo(
                        para,
                        PtQuant::from_pt(wrap_w),
                        cell_style,
                        None,
                        world,
                    );
                    unresolved_refs.extend(laid.unresolved_refs.iter().cloned());
                    let h: f64 = laid.lines.iter().map(|l| l.height).sum();
                    max_cell_h = max_cell_h.max(h);
                    laid_cells.push(LaidCell {
                        cell_left,
                        cell_w,
                        align: eff_align,
                        laid,
                    });
                    c_idx += span;
                }

                let row_h = (max_cell_h + 2.0 * row_pad_y).max(min_row_h);
                let mut items = Vec::new();
                let mut row_hasher = blake3::Hasher::new();

                for lc in laid_cells {
                    let content_h: f64 = lc.laid.lines.iter().map(|l| l.height).sum();
                    // Vertically center single-line cells nicely; top-align multi-line p{} cells.
                    let mut cur_y = if lc.laid.lines.len() <= 1 {
                        ((row_h - content_h) * 0.5).max(row_pad_y)
                    } else {
                        row_pad_y
                    };

                    for line in &lc.laid.lines {
                        let line_w = line
                            .items
                            .iter()
                            .map(|it| it.bbox.max_x())
                            .fold(0.0f64, f64::max);
                        let dx = match lc.align {
                            TableColAlign::Left | TableColAlign::Paragraph { .. } => {
                                lc.cell_left + cell_pad_x
                            }
                            TableColAlign::Center => {
                                lc.cell_left + ((lc.cell_w - line_w) * 0.5).max(cell_pad_x * 0.5)
                            }
                            TableColAlign::Right => {
                                lc.cell_left
                                    + (lc.cell_w - line_w - cell_pad_x).max(cell_pad_x * 0.5)
                            }
                        };
                        let mut line_items = line.items.clone();
                        shift_items(&mut line_items, dx, cur_y);
                        for it in &mut line_items {
                            it.id = ItemId::from_span(it.span, occ);
                            occ = occ.saturating_add(1);
                        }
                        items.extend(line_items);
                        row_hasher.update(&line.content_hash);
                        cur_y += line.height;
                    }
                }

                // Emit vertical rules `|` for this row.
                if let Ok(vstroke) = StrokeStyle::solid(Color::BLACK, 0.5) {
                    for (b_idx, &count) in row_vrules.iter().enumerate() {
                        if count == 0 {
                            continue;
                        }
                        let Some(&bx) = col_x.get(b_idx) else {
                            continue;
                        };
                        let offsets: &[f64] = if count >= 2 { &[-1.0, 1.0] } else { &[0.0] };
                        for &off_x in offsets {
                            let vx = bx + off_x;
                            items.push(SceneItem {
                                id: ItemId::from_span(block.span_id, occ),
                                bbox: Rect {
                                    x: (vx - 0.25).max(0.0),
                                    y: 0.0,
                                    width: 0.5,
                                    height: row_h,
                                },
                                span: block.span_id,
                                struct_tag: Some(StructTag::Table),
                                kind: SceneKind::Path(PathItem {
                                    commands: vec![
                                        PathCmd::MoveTo(Point { x: vx, y: 0.0 }),
                                        PathCmd::LineTo(Point { x: vx, y: row_h }),
                                    ],
                                    fill: None,
                                    stroke: Some(vstroke.clone()),
                                }),
                            });
                            occ = occ.saturating_add(1);
                        }
                    }
                }

                lines.push(LaidOutLine {
                    items,
                    height: row_h,
                    content_hash: *row_hasher.finalize().as_bytes(),
                });
            }
        }
    }

    Arc::new(LaidOutBlock {
        lines,
        space_before: 6.0,
        space_after: 6.0,
        keep_together: true,
        keep_with_next: false,
        footnotes: Vec::new(),
        unresolved_refs,
        is_bib_list_item: false,
    })
}

/// Splits `text` into lines no wider than `max_width`, breaking only at spaces. A word that is
/// wider than the line stays whole on its own line.
fn wrap_words(
    text: &str,
    font: Option<&FontBytes>,
    font_size_pt: f32,
    max_width: f64,
) -> Vec<String> {
    let bytes = font.map(FontBytes::as_slice);
    if text.is_empty() || shape_advance(bytes, font_size_pt, text) <= max_width {
        return (!text.is_empty())
            .then(|| text.to_owned())
            .into_iter()
            .collect();
    }
    let mut lines: Vec<String> = Vec::new();
    for word in text.split_whitespace() {
        if let Some(line) = lines.last_mut() {
            let candidate = format!("{line} {word}");
            if shape_advance(bytes, font_size_pt, &candidate) <= max_width {
                *line = candidate;
                continue;
            }
        }
        lines.push(word.to_owned());
    }
    lines
}

/// Gives each continuation line of a wrapped title its own hash; the first line keeps the block's.
fn wrapped_line_hash(content_hash: [u8; 32], idx: usize) -> [u8; 32] {
    if idx == 0 {
        return content_hash;
    }
    let mut h = blake3::Hasher::new();
    h.update(&content_hash);
    h.update(&(idx as u64).to_le_bytes());
    *h.finalize().as_bytes()
}

/// Lays out a [`DocBlock::TitleBlock`] without requiring memoization overhead.
#[allow(clippy::too_many_arguments)]
pub(crate) fn layout_title_block(
    title: &str,
    author: &str,
    date: &str,
    span_id: SpanId,
    content_hash: [u8; 32],
    max_width: f64,
    style: ParagraphStyleKey,
    world: &dyn EvalWorld,
) -> Arc<LaidOutBlock> {
    let mut lines = Vec::new();
    let mut occ = 0u32;
    let base_pt = (style.base_size_dp as f32) / 10.0;

    let title_size = base_pt * 1.8;
    for (idx, title) in wrap_words(
        title,
        world.font_bytes(style.bold_font).as_ref(),
        title_size,
        max_width,
    )
    .iter()
    .enumerate()
    {
        let size = title_size;
        let bytes = world.font_bytes(style.bold_font);
        let w = shape_advance(bytes.as_ref().map(|b| b.as_slice()), size, title);
        let mut items = Vec::new();
        if let Some(mut it) = make_glyph_run_item(
            style.bold_font,
            bytes.as_ref().map(|b| b.as_slice()),
            size,
            Color::BLACK,
            title,
            span_id,
            StructTag::Heading(1),
            &mut occ,
        ) {
            shift_items(
                std::slice::from_mut(&mut it),
                ((max_width - w) * 0.5).max(0.0),
                f64::from(size) * 0.85,
            );
            items.push(it);
        }
        lines.push(LaidOutLine {
            items,
            height: f64::from(size) * 1.35,
            content_hash: wrapped_line_hash(content_hash, idx),
        });
    }
    let author_size = base_pt * 1.15;
    for (idx, author) in wrap_words(
        author,
        world.font_bytes(style.regular_font).as_ref(),
        author_size,
        max_width,
    )
    .iter()
    .enumerate()
    {
        let size = author_size;
        let bytes = world.font_bytes(style.regular_font);
        let w = shape_advance(bytes.as_ref().map(|b| b.as_slice()), size, author);
        let mut items = Vec::new();
        if let Some(mut it) = make_glyph_run_item(
            style.regular_font,
            bytes.as_ref().map(|b| b.as_slice()),
            size,
            Color::BLACK,
            author,
            span_id,
            StructTag::Paragraph,
            &mut occ,
        ) {
            shift_items(
                std::slice::from_mut(&mut it),
                ((max_width - w) * 0.5).max(0.0),
                f64::from(size) * 0.9,
            );
            items.push(it);
        }
        lines.push(LaidOutLine {
            items,
            height: f64::from(size) * 1.4,
            content_hash: wrapped_line_hash(content_hash, idx),
        });
    }
    if !date.is_empty() {
        let size = base_pt;
        let bytes = world.font_bytes(style.regular_font);
        let w = shape_advance(bytes.as_ref().map(|b| b.as_slice()), size, date);
        let mut items = Vec::new();
        if let Some(mut it) = make_glyph_run_item(
            style.regular_font,
            bytes.as_ref().map(|b| b.as_slice()),
            size,
            Color::BLACK,
            date,
            span_id,
            StructTag::Paragraph,
            &mut occ,
        ) {
            shift_items(
                std::slice::from_mut(&mut it),
                ((max_width - w) * 0.5).max(0.0),
                f64::from(size) * 0.9,
            );
            items.push(it);
        }
        lines.push(LaidOutLine {
            items,
            height: f64::from(size) * 1.4,
            content_hash,
        });
    }

    Arc::new(LaidOutBlock {
        lines,
        space_before: 8.0,
        space_after: 18.0,
        keep_together: true,
        keep_with_next: false,
        footnotes: Vec::new(),
        unresolved_refs: Vec::new(),
        is_bib_list_item: false,
    })
}

#[derive(Debug, Clone)]
struct HashedToc {
    hash: [u8; 32],
    entries: Arc<Vec<TocEntry>>,
}

impl HashedToc {
    fn new(entries: &[TocEntry]) -> Self {
        let mut h = blake3::Hasher::new();
        for e in entries {
            h.update(&[e.level]);
            h.update(e.number.as_bytes());
            h.update(&[0]);
            h.update(e.title.as_bytes());
            h.update(&[0]);
            h.update(&e.page_num.to_le_bytes());
            h.update(&e.span_id.into_raw().to_le_bytes());
        }
        Self {
            hash: *h.finalize().as_bytes(),
            entries: Arc::new(entries.to_vec()),
        }
    }
}

impl PartialEq for HashedToc {
    fn eq(&self, other: &Self) -> bool {
        self.hash == other.hash
    }
}
impl Eq for HashedToc {}
impl Hash for HashedToc {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.hash.hash(state);
    }
}

/// Renders a `\tableofcontents` block using `comemo` memoization keyed on the TOC content hash.
#[comemo::memoize]
fn layout_toc_memo(
    toc: HashedToc,
    span_id: SpanId,
    max_width: PtQuant,
    style: ParagraphStyleKey,
    world: Tracked<dyn EvalWorld + '_>,
) -> Arc<LaidOutBlock> {
    record_memo_miss();
    let max_width = max_width.to_pt();
    let base_pt = (style.base_size_dp as f32) / 10.0;
    let mut lines = Vec::new();
    let mut occ = 0u32;

    // "Contents" header.
    let title_size = base_pt * 1.3;
    let bold_bytes = world.font_bytes(style.bold_font);
    let mut header_items = Vec::new();
    if let Some(mut it) = make_glyph_run_item(
        style.bold_font,
        bold_bytes.as_ref().map(|b| b.as_slice()),
        title_size,
        Color::BLACK,
        "Contents",
        span_id,
        StructTag::Heading(1),
        &mut occ,
    ) {
        shift_items(
            std::slice::from_mut(&mut it),
            0.0,
            f64::from(title_size) * 0.85,
        );
        header_items.push(it);
    }
    lines.push(LaidOutLine {
        items: header_items,
        height: f64::from(title_size) * 1.5,
        content_hash: *blake3::hash(b"Contents").as_bytes(),
    });

    let reg_bytes = world.font_bytes(style.regular_font);
    let reg_slice = reg_bytes.as_ref().map(|b| b.as_slice());
    for entry in toc.entries.iter() {
        let indent = f64::from(entry.level.saturating_sub(1)) * 16.0;
        let label = if entry.number.is_empty() {
            entry.title.clone()
        } else {
            format!("{}  {}", entry.number, entry.title)
        };
        let page_str = entry.page_num.to_string();
        let page_w = shape_advance(reg_slice, base_pt, &page_str);

        let mut items = Vec::new();
        let baseline = f64::from(base_pt) * 0.9;
        if let Some(mut it) = make_glyph_run_item(
            style.regular_font,
            reg_slice,
            base_pt,
            Color::BLACK,
            &label,
            entry.span_id,
            StructTag::Paragraph,
            &mut occ,
        ) {
            shift_items(std::slice::from_mut(&mut it), indent, baseline);
            items.push(it);
        }
        if let Some(mut it) = make_glyph_run_item(
            style.regular_font,
            reg_slice,
            base_pt,
            Color::BLACK,
            &page_str,
            entry.span_id,
            StructTag::Paragraph,
            &mut occ,
        ) {
            shift_items(
                std::slice::from_mut(&mut it),
                (max_width - page_w).max(indent),
                baseline,
            );
            items.push(it);
        }

        let lh = *blake3::hash(format!("{label}:{}", entry.page_num).as_bytes()).as_bytes();
        lines.push(LaidOutLine {
            items,
            height: f64::from(base_pt) * 1.35,
            content_hash: lh,
        });
    }

    Arc::new(LaidOutBlock {
        lines,
        space_before: 6.0,
        space_after: 12.0,
        keep_together: false,
        keep_with_next: false,
        footnotes: Vec::new(),
        unresolved_refs: Vec::new(),
        is_bib_list_item: false,
    })
}

/// Renders a `\tableofcontents` block from the current converged [`TocEntry`] slice.
pub(crate) fn layout_toc_block(
    entries: &[TocEntry],
    span_id: SpanId,
    max_width: f64,
    style: ParagraphStyleKey,
    tracked_world: Tracked<dyn EvalWorld + '_>,
) -> Arc<LaidOutBlock> {
    layout_toc_memo(
        HashedToc::new(entries),
        span_id,
        PtQuant::from_pt(max_width),
        style,
        tracked_world,
    )
}

/// Lays out a figure image placement box centered within `max_width`.
pub(crate) fn layout_figure_image(
    img: &ResolvedFigureImage,
    span_id: SpanId,
    content_hash: [u8; 32],
    max_width: f64,
    text_width: f64,
) -> Arc<LaidOutBlock> {
    let target_w = if let Some(frac_bp) = img.width_frac_bp {
        let base_w = if img.width_is_textwidth {
            text_width
        } else {
            max_width
        };
        (base_w * (f64::from(frac_bp) / 10_000.0)).min(max_width)
    } else if let Some(wdp) = img.explicit_width_dp {
        (f64::from(wdp) / 10.0).min(max_width)
    } else {
        f64::from(img.intrinsic_w_px).min(max_width)
    }
    .max(1.0);

    let aspect = if img.intrinsic_w_px > 0 {
        f64::from(img.intrinsic_h_px) / f64::from(img.intrinsic_w_px)
    } else {
        0.75
    };
    let target_h = (target_w * aspect).max(1.0);
    let x = ((max_width - target_w) * 0.5).max(0.0);
    let rect = Rect {
        x,
        y: 0.0,
        width: target_w,
        height: target_h,
    };

    let item = SceneItem {
        id: ItemId::from_span(span_id, 0),
        bbox: rect,
        span: span_id,
        struct_tag: Some(StructTag::Figure {
            alt_text: img.alt_text.clone(),
        }),
        kind: SceneKind::Image(ImageItem {
            image_id: img.image_id,
            dest_rect: rect,
            transform: Transform2D::IDENTITY,
        }),
    };

    Arc::new(LaidOutBlock {
        lines: vec![LaidOutLine {
            items: vec![item],
            height: target_h,
            content_hash,
        }],
        space_before: 8.0,
        space_after: 4.0,
        keep_together: true,
        keep_with_next: true,
        footnotes: Vec::new(),
        unresolved_refs: Vec::new(),
        is_bib_list_item: false,
    })
}

/// Dispatches layout for a single [`DocBlock`], reporting whether a memoized miss occurred.
#[allow(clippy::too_many_arguments)]
pub(crate) fn layout_doc_block(
    block: &DocBlock,
    max_width: f64,
    text_width: f64,
    base_style: ParagraphStyleKey,
    toc_entries: &[TocEntry],
    tracked_world: Tracked<dyn EvalWorld + '_>,
    raw_world: &dyn EvalWorld,
) -> (Vec<Arc<LaidOutBlock>>, u64, u64) {
    let mut hits = 0u64;
    let mut misses = 0u64;
    let mw = PtQuant::from_pt(max_width);

    match block {
        DocBlock::TitleBlock {
            title,
            author,
            date,
            span_id,
            content_hash,
        } => {
            let b = layout_title_block(
                title,
                author,
                date,
                *span_id,
                *content_hash,
                max_width,
                base_style,
                raw_world,
            );
            (vec![b], hits, misses)
        }
        DocBlock::Abstract {
            title_para,
            body_para,
        } => {
            let title_pt = (base_style.base_size_dp as f32 / 10.0) * 1.05;
            let title_st = ParagraphStyleKey {
                base_size_dp: (title_pt * 10.0).round() as u32,
                line_height: PtQuant::from_pt(f64::from(title_pt) * 1.25),
                centered: true,
                struct_kind: StructKindKey::Heading(2),
                ..base_style
            };
            let body_pt = (base_style.base_size_dp as f32 / 10.0) * 0.96;
            let body_st = ParagraphStyleKey {
                base_size_dp: (body_pt * 10.0).round() as u32,
                line_height: PtQuant::from_pt(f64::from(body_pt) * 1.25),
                indent: PtQuant::from_pt(14.0),
                hanging_indent: PtQuant::from_pt(14.0),
                ..base_style
            };
            let mut out = Vec::with_capacity(2);
            let (tb, m1) = crate::world::measure_memo_call(|| {
                layout_paragraph_memo(title_para.clone(), mw, title_st, None, tracked_world)
            });
            if m1 {
                misses += 1;
            } else {
                hits += 1;
            }
            out.push(tb);
            let body_w = PtQuant::from_pt((max_width - 14.0).max(48.0));
            let (bb, m2) = crate::world::measure_memo_call(|| {
                layout_paragraph_memo(body_para.clone(), body_w, body_st, None, tracked_world)
            });
            if m2 {
                misses += 1;
            } else {
                hits += 1;
            }
            out.push(bb);
            (out, hits, misses)
        }
        DocBlock::Toc { span_id } => {
            let (b, did_miss) = crate::world::measure_memo_call(|| {
                layout_toc_block(toc_entries, *span_id, max_width, base_style, tracked_world)
            });
            if did_miss {
                misses += 1;
            } else {
                hits += 1;
            }
            (vec![b], hits, misses)
        }
        DocBlock::Heading { level, para, .. } => {
            let pt = match level {
                1 => (base_style.base_size_dp as f32 / 10.0) * 1.45,
                2 => (base_style.base_size_dp as f32 / 10.0) * 1.22,
                _ => (base_style.base_size_dp as f32 / 10.0) * 1.08,
            };
            let st = ParagraphStyleKey {
                base_size_dp: (pt * 10.0).round() as u32,
                line_height: PtQuant::from_pt(f64::from(pt) * 1.25),
                indent: PtQuant::from_pt(0.0),
                struct_kind: StructKindKey::Heading(*level),
                ..base_style
            };
            let (b, did_miss) = crate::world::measure_memo_call(|| {
                layout_paragraph_memo(para.clone(), mw, st, None, tracked_world)
            });
            if did_miss {
                misses += 1;
            } else {
                hits += 1;
            }
            (vec![b], hits, misses)
        }
        DocBlock::Paragraph { para, centered } => {
            let st = ParagraphStyleKey {
                centered: *centered,
                ..base_style
            };
            let (b, did_miss) = crate::world::measure_memo_call(|| {
                layout_paragraph_memo(para.clone(), mw, st, None, tracked_world)
            });
            if did_miss {
                misses += 1;
            } else {
                hits += 1;
            }
            (vec![b], hits, misses)
        }
        DocBlock::ListItem { para, hang } => {
            let st = ParagraphStyleKey {
                hanging_indent: PtQuant::from_pt(*hang),
                struct_kind: StructKindKey::ListItem,
                ..base_style
            };
            let (b, did_miss) = crate::world::measure_memo_call(|| {
                layout_paragraph_memo(para.clone(), mw, st, None, tracked_world)
            });
            if did_miss {
                misses += 1;
            } else {
                hits += 1;
            }
            (vec![b], hits, misses)
        }
        // Pagination places the inner block itself, so that it can move it sideways.
        DocBlock::Inset { block, .. } => layout_doc_block(
            block,
            max_width,
            text_width,
            base_style,
            toc_entries,
            tracked_world,
            raw_world,
        ),
        DocBlock::DisplayMath {
            kind,
            alt_latex,
            rows,
            span_id,
            content_hash,
            ..
        } => {
            let hm = HashedMath {
                span_id: *span_id,
                content_hash: *content_hash,
                kind: *kind,
                alt_latex: alt_latex.clone(),
                rows: Arc::clone(rows),
            };
            let (b, did_miss) = crate::world::measure_memo_call(|| {
                layout_math_block_memo(
                    hm,
                    mw,
                    base_style.math_font_ids(),
                    base_style.base_size_dp,
                    tracked_world,
                )
            });
            if did_miss {
                misses += 1;
            } else {
                hits += 1;
            }
            (vec![b], hits, misses)
        }
        DocBlock::Verbatim {
            lines,
            span_id,
            content_hash,
        } => {
            let hv = HashedVerbatim {
                span_id: *span_id,
                content_hash: *content_hash,
                lines: Arc::clone(lines),
            };
            let (b, did_miss) = crate::world::measure_memo_call(|| {
                layout_verbatim_memo(
                    hv,
                    base_style.mono_font,
                    base_style.base_size_dp,
                    tracked_world,
                )
            });
            if did_miss {
                misses += 1;
            } else {
                hits += 1;
            }
            (vec![b], hits, misses)
        }
        DocBlock::Tabular(tab) => {
            let ht = HashedTable {
                span_id: tab.span_id,
                content_hash: tab.content_hash,
                col_specs: tab.col_specs.clone(),
                vrules: tab.vrules.clone(),
                rows: Arc::clone(&tab.rows),
            };
            let (b, did_miss) = crate::world::measure_memo_call(|| {
                layout_table_memo(ht, mw, base_style, tracked_world)
            });
            if did_miss {
                misses += 1;
            } else {
                hits += 1;
            }
            (vec![b], hits, misses)
        }
        DocBlock::Float(f) => {
            let mut out = Vec::new();
            let push_caption = |cap: &HashedParagraph,
                                out: &mut Vec<Arc<LaidOutBlock>>,
                                hits: &mut u64,
                                misses: &mut u64| {
                let st = ParagraphStyleKey {
                    centered: true,
                    struct_kind: StructKindKey::FigureCaption,
                    ..base_style
                };
                let (b, did_miss) = crate::world::measure_memo_call(|| {
                    layout_paragraph_memo(cap.clone(), mw, st, None, tracked_world)
                });
                if did_miss {
                    *misses += 1;
                } else {
                    *hits += 1;
                }
                out.push(b);
            };

            if f.caption_above
                && let Some(cap) = &f.caption
            {
                push_caption(cap, &mut out, &mut hits, &mut misses);
            }
            if let Some(img) = &f.image {
                out.push(layout_figure_image(
                    img,
                    f.span_id,
                    f.content_hash,
                    max_width,
                    text_width,
                ));
            }
            if let Some(tab) = &f.tabular {
                let ht = HashedTable {
                    span_id: tab.span_id,
                    content_hash: tab.content_hash,
                    col_specs: tab.col_specs.clone(),
                    vrules: tab.vrules.clone(),
                    rows: Arc::clone(&tab.rows),
                };
                let (b, did_miss) = crate::world::measure_memo_call(|| {
                    layout_table_memo(ht, mw, base_style, tracked_world)
                });
                if did_miss {
                    misses += 1;
                } else {
                    hits += 1;
                }
                out.push(b);
            }
            if let Some(bp) = &f.body_para {
                let st = ParagraphStyleKey {
                    centered: true,
                    struct_kind: match f.kind {
                        FloatKind::Figure => StructKindKey::FigureBody,
                        FloatKind::Table => StructKindKey::TableCell,
                    },
                    ..base_style
                };
                let (b, did_miss) = crate::world::measure_memo_call(|| {
                    layout_paragraph_memo(bp.clone(), mw, st, None, tracked_world)
                });
                if did_miss {
                    misses += 1;
                } else {
                    hits += 1;
                }
                out.push(b);
            }
            if !f.caption_above
                && let Some(cap) = &f.caption
            {
                push_caption(cap, &mut out, &mut hits, &mut misses);
            }
            (out, hits, misses)
        }
        DocBlock::Bibliography {
            title,
            span_id,
            entries,
        } => {
            let mut out = Vec::new();
            let pt = (base_style.base_size_dp as f32 / 10.0) * 1.45;
            let heading_st = ParagraphStyleKey {
                base_size_dp: (pt * 10.0).round() as u32,
                line_height: PtQuant::from_pt(f64::from(pt) * 1.25),
                indent: PtQuant::from_pt(0.0),
                hanging_indent: PtQuant::from_pt(0.0),
                struct_kind: StructKindKey::Heading(1),
                ..base_style
            };
            let mut h_style = TextStyle::body(pt);
            h_style.bold = true;
            let h_atoms = vec![InlineAtom::Text {
                text: title.clone(),
                style: h_style,
                span: *span_id,
            }];
            let h_hash = *blake3::hash(title.as_bytes()).as_bytes();
            let h_para = HashedParagraph {
                span_id: *span_id,
                content_hash: h_hash,
                atoms: Arc::new(h_atoms),
                labels: Arc::new(Vec::new()),
            };
            let (h_block, did_miss) = crate::world::measure_memo_call(|| {
                layout_paragraph_memo(h_para, mw, heading_st, None, tracked_world)
            });
            if did_miss {
                misses += 1;
            } else {
                hits += 1;
            }
            out.push(h_block);

            if !entries.is_empty() {
                let base_pt = (base_style.base_size_dp as f32) / 10.0;
                let reg_bytes = raw_world.font_bytes(base_style.regular_font);
                let reg_slice = reg_bytes.as_ref().map(|b| b.as_slice());
                let max_label_w = entries
                    .iter()
                    .map(|e| shape_advance(reg_slice, base_pt, &format!("[{}]", e.label)))
                    .fold(0.0f64, f64::max);
                let hang = PtQuant::from_pt((max_label_w + 8.0).max(26.0));
                let entry_st = ParagraphStyleKey {
                    indent: PtQuant::from_pt(0.0),
                    hanging_indent: hang,
                    struct_kind: StructKindKey::ListItem,
                    ..base_style
                };
                for entry in entries.iter() {
                    let prefix = format!("[{}]", entry.label);
                    let (b, did_miss) = crate::world::measure_memo_call(|| {
                        layout_paragraph_memo(
                            entry.para.clone(),
                            mw,
                            entry_st,
                            Some(prefix),
                            tracked_world,
                        )
                    });
                    if did_miss {
                        misses += 1;
                    } else {
                        hits += 1;
                    }
                    out.push(b);
                }
            }
            (out, hits, misses)
        }
        DocBlock::SetColumns { .. }
        | DocBlock::SetColumnSep(_)
        | DocBlock::Balance
        | DocBlock::PageBreak { .. } => (Vec::new(), hits, misses),
    }
}

// ---------------------------------------------------------------------------
// Knuth–Plass line breaking with greedy fallback
// ---------------------------------------------------------------------------

enum KpToken {
    InlineBox {
        width: f64,
        items: Vec<SceneItem>,
        ascent: f64,
        descent: f64,
    },
    Glue {
        width: f64,
        stretch: f64,
        shrink: f64,
    },
    /// Space that takes up what is left of the line.
    Fill,
    ForcedBreak,
}

fn break_into_lines(
    tokens: &[KpToken],
    max_width: f64,
    first_indent: f64,
    hanging_indent: f64,
    default_line_h: f64,
    centered: bool,
    space_glyph: &dyn Fn(FontId) -> u32,
) -> Vec<LaidOutLine> {
    if tokens.is_empty() {
        return Vec::new();
    }

    // Split on forced line breaks (`\\`).
    let mut segments: Vec<&[KpToken]> = Vec::new();
    let mut start = 0usize;
    for (i, tok) in tokens.iter().enumerate() {
        if matches!(tok, KpToken::ForcedBreak) {
            segments.push(&tokens[start..i]);
            start = i + 1;
        }
    }
    segments.push(&tokens[start..]);

    let mut out = Vec::new();
    for (seg_idx, seg) in segments.iter().enumerate() {
        if seg.is_empty() {
            continue;
        }
        let indent = if seg_idx == 0 {
            first_indent
        } else {
            hanging_indent
        };
        let breaks = knuth_plass_breaks(seg, max_width, indent, hanging_indent)
            .unwrap_or_else(|| greedy_breaks(seg, max_width, indent, hanging_indent));
        emit_lines_from_breaks(
            seg,
            &breaks,
            max_width,
            indent,
            hanging_indent,
            default_line_h,
            centered,
            space_glyph,
            &mut out,
        );
    }

    out
}

/// Optimal Knuth–Plass dynamic-programming line breaker returning end token indices for each line.
fn knuth_plass_breaks(
    tokens: &[KpToken],
    max_width: f64,
    first_indent: f64,
    hanging_indent: f64,
) -> Option<Vec<usize>> {
    let n = tokens.len();
    // Candidate breakpoints: indices of `Glue` tokens plus end-of-paragraph `n`.
    let mut bp_indices: Vec<usize> = Vec::with_capacity(n / 2 + 2);
    bp_indices.push(0); // start sentinel
    for (i, tok) in tokens.iter().enumerate() {
        if matches!(tok, KpToken::Glue { .. }) {
            bp_indices.push(i);
        }
    }
    bp_indices.push(n);

    // Prefix sums of (width, stretch, shrink) for O(1) line measure queries.
    let mut pref_w = vec![0.0f64; n + 1];
    let mut pref_y = vec![0.0f64; n + 1];
    let mut pref_z = vec![0.0f64; n + 1];
    for (i, tok) in tokens.iter().enumerate() {
        let (dw, dy, dz) = match tok {
            KpToken::InlineBox { width, .. } => (*width, 0.0, 0.0),
            KpToken::Glue {
                width,
                stretch,
                shrink,
            } => (*width, *stretch, *shrink),
            KpToken::Fill => (0.0, 1.0e5, 0.0),
            KpToken::ForcedBreak => (0.0, 0.0, 0.0),
        };
        pref_w[i + 1] = pref_w[i] + dw;
        pref_y[i + 1] = pref_y[i] + dy;
        pref_z[i + 1] = pref_z[i] + dz;
    }

    let m = bp_indices.len();
    let mut dp = vec![f64::INFINITY; m];
    let mut prev = vec![0usize; m];
    dp[0] = 0.0;

    for j in 1..m {
        let end = bp_indices[j];
        let is_last = j == m - 1;
        // Walk backwards from j-1 while line width stays feasible.
        for i in (0..j).rev() {
            if !dp[i].is_finite() {
                continue;
            }
            let start = if i == 0 { 0 } else { bp_indices[i] + 1 };
            if start > end {
                continue;
            }
            let line_target = if i == 0 {
                (max_width - first_indent).max(18.0)
            } else {
                (max_width - hanging_indent).max(18.0)
            };

            let w = pref_w[end] - pref_w[start];
            let y = pref_y[end] - pref_y[start];
            let z = pref_z[end] - pref_z[start];

            let ratio = if w < line_target {
                if is_last {
                    0.0
                } else if y > 0.0 {
                    (line_target - w) / y
                } else {
                    10.0
                }
            } else if w > line_target {
                if z > 0.0 {
                    (line_target - w) / z
                } else {
                    -10.0
                }
            } else {
                0.0
            };

            if ratio < -1.0 {
                // Overfull beyond shrink limit; earlier start indices will only be wider.
                break;
            }

            if ratio > 6.0 && !is_last {
                continue;
            }

            let badness = (100.0 * ratio.abs().powi(3)).min(10_000.0);
            let demerits = (1.0 + badness).powi(2);
            let total = dp[i] + demerits;
            if total < dp[j] {
                dp[j] = total;
                prev[j] = i;
            }
        }
    }

    if !dp[m - 1].is_finite() {
        return None;
    }

    let mut breaks = Vec::new();
    let mut cur = m - 1;
    while cur > 0 {
        breaks.push(bp_indices[cur]);
        cur = prev[cur];
    }
    breaks.reverse();
    Some(breaks)
}

/// Greedy fallback used when Knuth–Plass cannot find a feasible break (e.g., giant unbreakable token).
fn greedy_breaks(
    tokens: &[KpToken],
    max_width: f64,
    first_indent: f64,
    hanging_indent: f64,
) -> Vec<usize> {
    let mut breaks = Vec::new();
    let mut line_w = 0.0f64;
    let mut line_target = (max_width - first_indent).max(18.0);
    let cont_target = (max_width - hanging_indent).max(18.0);
    let mut last_glue: Option<usize> = None;

    for (i, tok) in tokens.iter().enumerate() {
        match tok {
            KpToken::InlineBox { width, .. } => {
                if line_w + width > line_target && line_w > 0.0 {
                    if let Some(g) = last_glue.take() {
                        breaks.push(g);
                        line_w = 0.0;
                        line_target = cont_target;
                    } else {
                        breaks.push(i);
                        line_w = 0.0;
                        line_target = cont_target;
                    }
                }
                line_w += width;
            }
            KpToken::Glue { width, .. } => {
                last_glue = Some(i);
                line_w += width;
            }
            KpToken::Fill => {}
            KpToken::ForcedBreak => {
                breaks.push(i);
                line_w = 0.0;
                line_target = cont_target;
                last_glue = None;
            }
        }
    }
    breaks.push(tokens.len());
    breaks
}

#[allow(clippy::too_many_arguments)]
fn emit_lines_from_breaks(
    tokens: &[KpToken],
    breaks: &[usize],
    max_width: f64,
    first_indent: f64,
    hanging_indent: f64,
    default_line_h: f64,
    centered: bool,
    space_glyph: &dyn Fn(FontId) -> u32,
    out: &mut Vec<LaidOutLine>,
) {
    let mut start = 0usize;
    for (line_idx, &end) in breaks.iter().enumerate() {
        if start >= end {
            start = (end + 1).min(tokens.len());
            continue;
        }
        let indent = if line_idx == 0 {
            first_indent
        } else {
            hanging_indent
        };
        let slice = &tokens[start..end.min(tokens.len())];

        // Compute natural width and max ascent/descent for the line.
        let mut content_w = 0.0f64;
        let mut max_asc = default_line_h * 0.72;
        let mut max_desc = default_line_h * 0.22;
        let mut fills = 0u32;
        for tok in slice {
            match tok {
                KpToken::InlineBox {
                    width,
                    ascent,
                    descent,
                    ..
                } => {
                    content_w += width;
                    max_asc = max_asc.max(*ascent);
                    max_desc = max_desc.max(*descent);
                }
                KpToken::Glue { width, .. } => content_w += width,
                KpToken::Fill => fills += 1,
                KpToken::ForcedBreak => {}
            }
        }

        let start_x = if centered && fills == 0 {
            ((max_width - content_w) * 0.5).max(0.0)
        } else {
            indent
        };
        let fill_w = (max_width - indent - content_w).max(0.0) / f64::from(fills.max(1));
        let baseline_y = max_asc;
        let line_h = (max_asc + max_desc).max(default_line_h);

        let mut x = start_x;
        let mut items: Vec<SceneItem> = Vec::new();
        let mut lh = blake3::Hasher::new();

        for tok in slice {
            match tok {
                KpToken::InlineBox {
                    width,
                    items: box_items,
                    ..
                } => {
                    for it in box_items {
                        let mut cloned = it.clone();
                        shift_items(std::slice::from_mut(&mut cloned), x, baseline_y);
                        // Pages are reused when their lines hash the same, so the hash has to cover
                        // everything visible: position and style as well as text.
                        lh.update(&PtQuant::from_pt(cloned.bbox.x).into_raw().to_le_bytes());
                        match &cloned.kind {
                            SceneKind::GlyphRun(run) => {
                                lh.update(&run.font.0.to_le_bytes());
                                lh.update(&run.font_size_pt.to_bits().to_le_bytes());
                                lh.update(format!("{:?}", run.color).as_bytes());
                                lh.update(&[u8::from(matches!(
                                    cloned.struct_tag,
                                    Some(StructTag::ListItem)
                                ))]);
                                for g in &run.glyphs {
                                    lh.update(g.unicode_cluster.as_bytes());
                                }
                            }
                            SceneKind::LinkAnnotation(link) => {
                                lh.update(b"LNK");
                                match &link.target {
                                    LinkTarget::InternalPage { page, y_pt } => {
                                        lh.update(&page.to_le_bytes());
                                        let yq = (*y_pt * 10_000.0).round() as i64;
                                        lh.update(&yq.to_le_bytes());
                                    }
                                    LinkTarget::NamedDest(name) => {
                                        lh.update(name.as_bytes());
                                    }
                                    LinkTarget::ExternalUri(uri) => {
                                        lh.update(uri.as_bytes());
                                    }
                                }
                            }
                            SceneKind::Path(_) => {
                                lh.update(b"PATH");
                                lh.update(
                                    &PtQuant::from_pt(cloned.bbox.width).into_raw().to_le_bytes(),
                                );
                                lh.update(
                                    &PtQuant::from_pt(cloned.bbox.height)
                                        .into_raw()
                                        .to_le_bytes(),
                                );
                            }
                            _ => {}
                        }
                        if !try_merge_glyph_run(&mut items, &cloned, space_glyph) {
                            items.push(cloned);
                        }
                    }
                    x += width;
                }
                KpToken::Glue { width, .. } => {
                    x += width;
                    lh.update(b" ");
                }
                KpToken::Fill => x += fill_w,
                KpToken::ForcedBreak => {}
            }
        }

        out.push(LaidOutLine {
            items,
            height: line_h,
            content_hash: *lh.finalize().as_bytes(),
        });

        start = end + 1;
    }
}

/// Coalesces `next` into the last item of `items` when both are [`SceneKind::GlyphRun`]s with
/// identical font, size, color, `SpanId`, `StructTag`, and baseline `y`.
///
/// The gap between them becomes one glyph from `space_glyph`. It must be the font's real space:
/// PDF viewers draw glyph 0 (`.notdef`) as a visible box.
fn try_merge_glyph_run(
    items: &mut [SceneItem],
    next: &SceneItem,
    space_glyph: &dyn Fn(FontId) -> u32,
) -> bool {
    let Some(prev) = items.last_mut() else {
        return false;
    };
    if prev.span != next.span || prev.struct_tag != next.struct_tag {
        return false;
    }
    let (SceneKind::GlyphRun(prev_run), SceneKind::GlyphRun(next_run)) =
        (&mut prev.kind, &next.kind)
    else {
        return false;
    };
    if prev_run.font != next_run.font
        || prev_run.font_size_pt.to_bits() != next_run.font_size_pt.to_bits()
        || prev_run.color != next_run.color
        || (prev_run.origin.y - next_run.origin.y).abs() > 1e-4
    {
        return false;
    }

    let prev_adv: f64 = prev_run.glyphs.iter().map(|g| f64::from(g.x_advance)).sum();
    let prev_end_x = prev_run.origin.x + prev_adv;
    let gap = next_run.origin.x - prev_end_x;
    if gap < -0.5 {
        return false;
    }
    if gap > 0.01 {
        prev_run.glyphs.push(PositionedGlyph {
            glyph_id: space_glyph(prev_run.font),
            x_advance: gap as f32,
            x_offset: 0.0,
            y_offset: 0.0,
            unicode_cluster: " ".to_owned(),
        });
    }
    prev_run.glyphs.extend(next_run.glyphs.iter().cloned());

    let new_min_x = prev.bbox.x.min(next.bbox.x);
    let new_min_y = prev.bbox.y.min(next.bbox.y);
    let new_max_x = prev.bbox.max_x().max(next.bbox.max_x());
    let new_max_y = prev.bbox.max_y().max(next.bbox.max_y());
    prev.bbox = Rect {
        x: new_min_x,
        y: new_min_y,
        width: (new_max_x - new_min_x).max(0.0),
        height: (new_max_y - new_min_y).max(0.0),
    };
    true
}

// ---------------------------------------------------------------------------
// Text shaping & item builders
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn push_plain_inline_box(
    text: &str,
    font_id: FontId,
    font_bytes: Option<&[u8]>,
    font_size_pt: f32,
    color: Color,
    span: SpanId,
    struct_tag: StructTag,
    occ: &mut u32,
    tokens: &mut Vec<KpToken>,
) {
    let adv = shape_advance(font_bytes, font_size_pt, text);
    let mut items = Vec::new();
    if let Some(it) = make_glyph_run_item(
        font_id,
        font_bytes,
        font_size_pt,
        color,
        text,
        span,
        struct_tag,
        occ,
    ) {
        items.push(it);
    }
    let ascent = f64::from(font_size_pt) * 0.78;
    let descent = f64::from(font_size_pt) * 0.22;
    tokens.push(KpToken::InlineBox {
        width: adv,
        items,
        ascent,
        descent,
    });
}

#[allow(clippy::too_many_arguments)]
fn push_citation_box(
    text: &str,
    cit: &crate::world::CitationTarget,
    font_id: FontId,
    font_bytes: Option<&[u8]>,
    font_size_pt: f32,
    color: Color,
    span: SpanId,
    struct_tag: StructTag,
    occ: &mut u32,
    tokens: &mut Vec<KpToken>,
) {
    let adv = shape_advance(font_bytes, font_size_pt, text);
    let mut items = Vec::new();
    if let Some(it) = make_glyph_run_item(
        font_id,
        font_bytes,
        font_size_pt,
        color,
        text,
        span,
        struct_tag,
        occ,
    ) {
        items.push(it);
    }
    let ascent = f64::from(font_size_pt) * 0.78;
    let descent = f64::from(font_size_pt) * 0.22;
    if let (Some(page), Some(y_qpt)) = (cit.target_page, cit.target_y_qpt) {
        let y_pt = ((y_qpt as f64) / 10_000.0).max(0.0);
        let rect = Rect {
            x: 0.0,
            y: -ascent,
            width: adv.max(0.0),
            height: ascent + descent,
        };
        items.push(SceneItem {
            id: ItemId::from_span(span, *occ),
            bbox: rect,
            span,
            struct_tag: None,
            kind: SceneKind::LinkAnnotation(LinkAnnotation {
                rect,
                target: LinkTarget::InternalPage { page, y_pt },
                border: None,
            }),
        });
        *occ = occ.saturating_add(1);
    }
    tokens.push(KpToken::InlineBox {
        width: adv,
        items,
        ascent,
        descent,
    });
}

#[allow(clippy::too_many_arguments)]
fn push_text_tokens(
    text: &str,
    font_id: FontId,
    font_bytes: Option<&[u8]>,
    font_size_pt: f32,
    color: Color,
    underline: bool,
    span: SpanId,
    struct_tag: StructTag,
    sp_w: f64,
    occ: &mut u32,
    tokens: &mut Vec<KpToken>,
) {
    let mut pos = 0usize;
    while pos < text.len() {
        let Some(rest) = text.get(pos..) else {
            break;
        };
        let Some(ch) = rest.chars().next() else {
            break;
        };
        if let '\u{00A0}' | '\u{2009}' = ch {
            // `~` and `\,`: space where a line cannot break.
            tokens.push(KpToken::InlineBox {
                width: if ch == '\u{00A0}' { sp_w } else { sp_w * 0.5 },
                items: Vec::new(),
                ascent: 0.0,
                descent: 0.0,
            });
            pos += ch.len_utf8();
        } else if ch.is_whitespace() {
            tokens.push(KpToken::Glue {
                width: sp_w,
                stretch: sp_w * 0.5,
                shrink: sp_w * 0.25,
            });
            let ws_len = rest
                .char_indices()
                .take_while(|&(_, c)| c.is_whitespace() && !matches!(c, '\u{00A0}' | '\u{2009}'))
                .last()
                .map_or(ch.len_utf8(), |(i, c)| i + c.len_utf8());
            pos += ws_len;
        } else {
            let word_len = rest
                .char_indices()
                .take_while(|&(_, c)| !c.is_whitespace())
                .last()
                .map_or(ch.len_utf8(), |(i, c)| i + c.len_utf8());
            let word = &rest[..word_len];
            // Shape each word exactly ONCE and reuse both its advance width and glyph vector.
            let shaped = shape_text_run(font_bytes.unwrap_or(&[]), font_size_pt, word);
            let adv = f64::from(shaped.total_advance_pt).max(0.0);
            let ascent = f64::from(font_size_pt) * 0.78;
            let descent = f64::from(font_size_pt) * 0.22;
            let mut items = Vec::with_capacity(if underline { 2 } else { 1 });
            let id = ItemId::from_span(span, *occ);
            *occ = occ.saturating_add(1);
            items.push(SceneItem {
                id,
                bbox: Rect {
                    x: 0.0,
                    y: -ascent,
                    width: adv,
                    height: ascent + descent,
                },
                span,
                struct_tag: Some(struct_tag.clone()),
                kind: SceneKind::GlyphRun(GlyphRun {
                    font: font_id,
                    font_size_pt,
                    color,
                    origin: Point { x: 0.0, y: 0.0 },
                    glyphs: shaped.glyphs,
                }),
            });
            if underline
                && let Some(ul) = make_underline_item(adv, color, span, struct_tag.clone(), occ)
            {
                items.push(ul);
            }
            tokens.push(KpToken::InlineBox {
                width: adv,
                items,
                ascent,
                descent,
            });
            pos += word_len;
        }
    }
}

fn shape_advance(font_bytes: Option<&[u8]>, font_size_pt: f32, text: &str) -> f64 {
    if text.is_empty() {
        return 0.0;
    }
    if let Some(bytes) = font_bytes {
        f64::from(shape_text_run(bytes, font_size_pt, text).total_advance_pt)
    } else {
        (text.chars().count() as f64) * f64::from(font_size_pt) * 0.5
    }
}

#[allow(clippy::too_many_arguments)]
fn make_glyph_run_item(
    font_id: FontId,
    font_bytes: Option<&[u8]>,
    font_size_pt: f32,
    color: Color,
    text: &str,
    span: SpanId,
    struct_tag: StructTag,
    occ: &mut u32,
) -> Option<SceneItem> {
    if text.is_empty() {
        return None;
    }
    let bytes = font_bytes.unwrap_or(&[]);
    let shaped = shape_text_run(bytes, font_size_pt, text);
    let width = f64::from(shaped.total_advance_pt).max(0.0);
    let ascent = f64::from(font_size_pt) * 0.78;
    let descent = f64::from(font_size_pt) * 0.22;
    let id = ItemId::from_span(span, *occ);
    *occ = occ.saturating_add(1);
    Some(SceneItem {
        id,
        bbox: Rect {
            x: 0.0,
            y: -ascent,
            width,
            height: ascent + descent,
        },
        span,
        struct_tag: Some(struct_tag),
        kind: SceneKind::GlyphRun(GlyphRun {
            font: font_id,
            font_size_pt,
            color,
            origin: Point { x: 0.0, y: 0.0 },
            glyphs: shaped.glyphs,
        }),
    })
}

/// Framed note standing in for content that cannot be drawn.
#[allow(clippy::too_many_arguments)]
fn placeholder_box(
    text: &str,
    style: &TextStyle,
    font_id: FontId,
    font_bytes: Option<&[u8]>,
    max_width: f64,
    span: SpanId,
    struct_tag: StructTag,
    occ: &mut u32,
) -> KpToken {
    let size = style.size_pt();
    let color = style.scene_color();
    let text_w = shape_advance(font_bytes, size, text);
    let height = f64::from(size) * 3.6;
    let width = (text_w + 2.0 * f64::from(size)).max(120.0).min(max_width);
    let mut items = Vec::new();
    if let Ok(stroke) = StrokeStyle::solid(color, 0.6) {
        let corner = |x, y| Point { x, y };
        items.push(SceneItem {
            id: ItemId::from_span(span, *occ),
            bbox: Rect {
                x: 0.0,
                y: -height,
                width,
                height,
            },
            span,
            struct_tag: Some(StructTag::Artifact),
            kind: SceneKind::Path(PathItem {
                commands: vec![
                    PathCmd::MoveTo(corner(0.0, -height)),
                    PathCmd::LineTo(corner(width, -height)),
                    PathCmd::LineTo(corner(width, 0.0)),
                    PathCmd::LineTo(corner(0.0, 0.0)),
                    PathCmd::Close,
                ],
                fill: None,
                stroke: Some(stroke),
            }),
        });
        *occ = occ.saturating_add(1);
    }
    if let Some(mut label) = make_glyph_run_item(
        font_id, font_bytes, size, color, text, span, struct_tag, occ,
    ) {
        shift_items(
            std::slice::from_mut(&mut label),
            ((width - text_w) * 0.5).max(0.0),
            -height * 0.5 + f64::from(size) * 0.3,
        );
        items.push(label);
    }
    KpToken::InlineBox {
        width,
        items,
        ascent: height + 2.0,
        descent: 2.0,
    }
}

fn make_underline_item(
    width: f64,
    color: Color,
    span: SpanId,
    struct_tag: StructTag,
    occ: &mut u32,
) -> Option<SceneItem> {
    let stroke = StrokeStyle::solid(color, 0.55).ok()?;
    let id = ItemId::from_span(span, *occ);
    *occ = occ.saturating_add(1);
    Some(SceneItem {
        id,
        bbox: Rect {
            x: 0.0,
            y: 1.2,
            width: width.max(0.0),
            height: 0.6,
        },
        span,
        struct_tag: Some(struct_tag),
        kind: SceneKind::Path(PathItem {
            commands: vec![
                PathCmd::MoveTo(Point { x: 0.0, y: 1.5 }),
                PathCmd::LineTo(Point { x: width, y: 1.5 }),
            ],
            fill: None,
            stroke: Some(stroke),
        }),
    })
}

fn collect_simple_text(atoms: &[InlineAtom]) -> String {
    let mut out = String::new();
    for a in atoms {
        match a {
            InlineAtom::Text { text, .. } => out.push_str(text),
            InlineAtom::Link { label, .. } => out.push_str(label),
            InlineAtom::InlineMath { latex, .. } => out.push_str(latex),
            InlineAtom::Cite { keys, .. } => {
                out.push('[');
                out.push_str(&keys.join(", "));
                out.push(']');
            }
            _ => {}
        }
    }
    out
}
