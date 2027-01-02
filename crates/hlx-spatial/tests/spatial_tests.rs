#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::time::Instant;

use hlx_scene::{
    BlendMode, Color, Compositing, ContentHash, FontDescriptor, FontId, FontStyle, GlyphRun,
    GroupItem, ImageDescriptor, ImageFormat, ImageId, ImageItem, ItemId, MAX_GROUP_DEPTH,
    PageScene, PathCmd, PathItem, Point, PositionedGlyph, Rect, ResourceRegistry, SceneItem,
    SceneKind, Size, StrokeStyle, StructTag, Transform2D,
};
use hlx_span::{ByteRange, LineIndex, SpanId, SpanNodeInput, SpanTable};
use hlx_spatial::{
    DEFAULT_DIRTY_PADDING_PT, DocumentSpatialIndex, FileId, ForwardLookupOptions, IndexOptions,
    MatchConfidence, PRIORITY_GLYPH_RUN, PRIORITY_GROUP, PRIORITY_PATH, PageSpatialIndex,
    SpatialError, coalesce_same_line_rects, compute_dirty_rects,
};

fn sample_resources() -> (ResourceRegistry, FontId, ImageId) {
    let mut reg = ResourceRegistry::new();
    let font_id = reg
        .register_font(FontDescriptor {
            family_name: "Latin Modern Roman".to_owned(),
            postscript_name: "LMRoman10-Regular".to_owned(),
            style: FontStyle::Normal,
            weight: 400,
            content_hash: ContentHash::hash_bytes(b"lmroman10-regular.otf"),
            units_per_em: 1000,
        })
        .unwrap();
    let image_id = reg
        .register_image(ImageDescriptor {
            format: ImageFormat::Png,
            intrinsic_size: Size::new(200.0, 120.0).unwrap(),
            content_hash: ContentHash::hash_bytes(b"sample.png"),
        })
        .unwrap();
    (reg, font_id, image_id)
}

fn make_glyph_item(
    id: ItemId,
    bbox: Rect,
    span: SpanId,
    font: FontId,
    text: &str,
    struct_tag: Option<StructTag>,
) -> SceneItem {
    let glyphs = text
        .chars()
        .map(|ch| PositionedGlyph {
            glyph_id: ch as u32,
            x_advance: 5.0,
            x_offset: 0.0,
            y_offset: 0.0,
            unicode_cluster: ch.to_string(),
        })
        .collect();
    SceneItem::new(
        id,
        bbox,
        span,
        struct_tag,
        SceneKind::GlyphRun(GlyphRun {
            font,
            font_size_pt: 10.0,
            color: Color::BLACK,
            origin: Point::new(bbox.x, bbox.y + bbox.height * 0.8).unwrap(),
            glyphs,
        }),
    )
    .unwrap()
}

fn make_rect_path(
    id: ItemId,
    bbox: Rect,
    span: SpanId,
    stroke_width: f64,
    struct_tag: Option<StructTag>,
) -> SceneItem {
    let x0 = bbox.min_x();
    let y0 = bbox.min_y();
    let x1 = bbox.max_x();
    let y1 = bbox.max_y();
    SceneItem::new(
        id,
        bbox,
        span,
        struct_tag,
        SceneKind::Path(PathItem {
            commands: vec![
                PathCmd::MoveTo(Point::new(x0, y0).unwrap()),
                PathCmd::LineTo(Point::new(x1, y0).unwrap()),
                PathCmd::LineTo(Point::new(x1, y1).unwrap()),
                PathCmd::LineTo(Point::new(x0, y1).unwrap()),
                PathCmd::Close,
            ],
            fill: None,
            stroke: Some(StrokeStyle::solid(Color::BLACK, stroke_width).unwrap()),
        }),
    )
    .unwrap()
}

#[test]
fn round_trip_accuracy_500_glyph_runs() {
    let (resources, font_id, _) = sample_resources();
    let file_id = FileId::from_raw(1);

    let mut source = String::new();
    let mut ranges = Vec::with_capacity(500);
    for i in 0..500 {
        let start = source.len();
        let word = format!("tok{i:03}");
        source.push_str(&word);
        let end = source.len();
        ranges.push(ByteRange::new(start, end).unwrap());
        if (i + 1) % 10 == 0 {
            source.push('\n');
        } else {
            source.push(' ');
        }
    }

    let line_index = LineIndex::new(&source);
    let span_table = SpanTable::from_ranges(file_id, &ranges).unwrap();
    let spans: Vec<SpanId> = span_table.entries().iter().map(|e| e.span_id).collect();

    let mut items = Vec::with_capacity(500);
    let mut expected_rects = Vec::with_capacity(500);
    for (i, &span) in spans.iter().enumerate() {
        let col = (i % 10) as f64;
        let row = (i / 10) as f64;
        let rect = Rect::new(36.0 + col * 52.0, 36.0 + row * 14.0, 44.0, 10.0).unwrap();
        expected_rects.push(rect);
        items.push(make_glyph_item(
            ItemId::from_raw(i as u64 + 1),
            rect,
            span,
            font_id,
            "tok",
            Some(StructTag::Paragraph),
        ));
    }

    let page = PageScene::new(0, Size::US_LETTER, items, &resources).unwrap();
    let mut doc_index = DocumentSpatialIndex::new();
    doc_index.update_page(&page).unwrap();

    let resolver = (&span_table, &line_index);
    for (i, (&span, &rect)) in spans.iter().zip(expected_rects.iter()).enumerate() {
        let center = rect.center();
        let hit = doc_index
            .backward_lookup(0, center, 18.0, &resolver)
            .unwrap()
            .expect("center click must hit glyph run");
        assert_eq!(hit.span, span, "item {i} span mismatch");
        assert_eq!(hit.confidence, MatchConfidence::Exact);
        assert_eq!(hit.pdf_rect, rect);
        assert_eq!(hit.location.byte_offset, ranges[i].start);

        let by_offset = doc_index.forward_lookup(file_id, ranges[i].start, &resolver);
        assert_eq!(by_offset.len(), 1);
        assert_eq!(by_offset[0].page_index, 0);
        assert_eq!(by_offset[0].rect, rect);
        assert_eq!(by_offset[0].confidence, MatchConfidence::Exact);

        let lc = line_index.offset_to_line_col(ranges[i].start).unwrap();
        let by_lc = doc_index
            .forward_lookup_line_col(file_id, lc.line, lc.col_utf8, &resolver)
            .unwrap();
        assert_eq!(by_lc, by_offset);
    }
}

#[test]
fn whitespace_fallback_and_non_visual_span_fallback() {
    let (resources, font_id, _) = sample_resources();
    let file_id = FileId::from_raw(2);

    // Layout:
    //   para [0..40]: visual paragraph
    //     child label [10..25]: non-visual (\label{sec:a})
    //   comment [41..60]: non-visual top-level comment (% note)
    //   next_para [61..90]: visual paragraph on line below
    //   trailing [95..110]: outside any span (top-level whitespace)
    let source = concat!(
        "Paragraph \\label{sec:a} more text here.\n",
        "% standalone comment\n",
        "Next visual paragraph line.\n",
        "   "
    );
    let label_start = source.find("\\label").unwrap();
    let label_end = label_start + "\\label{sec:a}".len();
    let para_end = source.find('\n').unwrap();
    let comment_start = para_end + 1;
    let comment_end = comment_start + "% standalone comment".len();
    let next_start = comment_end + 1;
    let next_end = next_start + "Next visual paragraph line.".len();

    let roots = vec![
        SpanNodeInput::branch(
            ByteRange::new(0, para_end).unwrap(),
            vec![SpanNodeInput::leaf(
                ByteRange::new(label_start, label_end).unwrap(),
            )],
        ),
        SpanNodeInput::leaf(ByteRange::new(comment_start, comment_end).unwrap()),
        SpanNodeInput::leaf(ByteRange::new(next_start, next_end).unwrap()),
    ];

    let line_index = LineIndex::new(source);
    let span_table = SpanTable::from_tree(file_id, &roots).unwrap();
    let para_span = span_table.entries()[0].span_id;
    let next_span = span_table.entries()[3].span_id;

    let rect_line1 = Rect::new(72.0, 100.0, 200.0, 12.0).unwrap();
    let rect_line2 = Rect::new(72.0, 130.0, 200.0, 12.0).unwrap();

    let page = PageScene::new(
        0,
        Size::US_LETTER,
        vec![
            make_glyph_item(
                ItemId::from_raw(1),
                rect_line1,
                para_span,
                font_id,
                "Paragraph",
                None,
            ),
            make_glyph_item(
                ItemId::from_raw(2),
                rect_line2,
                next_span,
                font_id,
                "Next",
                None,
            ),
        ],
        &resources,
    )
    .unwrap();

    let mut doc_index = DocumentSpatialIndex::new();
    doc_index.update_page(&page).unwrap();
    let resolver = (&span_table, &line_index);

    // Margin click 10 pt left of line 1 (within 18 pt search radius) -> Nearest line 1.
    let margin_hit = doc_index
        .backward_lookup(0, Point::new(62.0, 106.0).unwrap(), 18.0, &resolver)
        .unwrap()
        .expect("margin click within radius should match nearest line");
    assert_eq!(margin_hit.span, para_span);
    assert_eq!(margin_hit.confidence, MatchConfidence::Nearest);
    assert_eq!(margin_hit.pdf_rect, rect_line1);

    // Inter-line click closer to line 2 (y=124 -> 6 pt from line 2, 12 pt from line 1).
    let between_hit = doc_index
        .backward_lookup(0, Point::new(120.0, 124.0).unwrap(), 18.0, &resolver)
        .unwrap()
        .expect("inter-line click within radius should match line 2");
    assert_eq!(between_hit.span, next_span);
    assert_eq!(between_hit.confidence, MatchConfidence::Nearest);

    // Far click outside radius -> None.
    assert!(
        doc_index
            .backward_lookup(0, Point::new(500.0, 600.0).unwrap(), 18.0, &resolver)
            .unwrap()
            .is_none()
    );

    // Forward lookup on `\label{...}` (no visual item) walks up to enclosing `para_span`.
    let label_locs = doc_index.forward_lookup(file_id, label_start + 2, &resolver);
    assert_eq!(label_locs.len(), 1);
    assert_eq!(label_locs[0].rect, rect_line1);
    assert_eq!(label_locs[0].confidence, MatchConfidence::Enclosing);

    // Forward lookup on standalone comment (no visual parent) falls back to NearestSibling.
    let comment_locs = doc_index.forward_lookup(file_id, comment_start + 1, &resolver);
    assert_eq!(comment_locs.len(), 1);
    assert_eq!(comment_locs[0].confidence, MatchConfidence::NearestSibling);
    assert_eq!(comment_locs[0].rect, rect_line1);

    // Forward lookup near end of comment is closer to `next_span` (distance 1 vs 20).
    let comment_end_locs = doc_index.forward_lookup(file_id, comment_end - 1, &resolver);
    assert_eq!(comment_end_locs.len(), 1);
    assert_eq!(
        comment_end_locs[0].confidence,
        MatchConfidence::NearestSibling
    );
    assert_eq!(comment_end_locs[0].rect, rect_line2);

    // Forward lookup in trailing whitespace outside every span falls back to NearestSibling.
    let ws_locs = doc_index.forward_lookup(file_id, source.len() - 1, &resolver);
    assert_eq!(ws_locs.len(), 1);
    assert_eq!(ws_locs[0].confidence, MatchConfidence::NearestSibling);
    assert_eq!(ws_locs[0].rect, rect_line2);

    // Empty page & out-of-bounds page return None / empty safely.
    let empty_page = PageScene::new(1, Size::US_LETTER, vec![], &resources).unwrap();
    doc_index.update_page(&empty_page).unwrap();
    assert!(
        doc_index
            .backward_lookup(1, Point::new(100.0, 100.0).unwrap(), 50.0, &resolver)
            .unwrap()
            .is_none()
    );
    assert!(
        doc_index
            .backward_lookup(99, Point::new(100.0, 100.0).unwrap(), 50.0, &resolver)
            .unwrap()
            .is_none()
    );
}

#[test]
fn nested_group_transform_clip_priority_and_degenerate_rules() {
    let (resources, font_id, _) = sample_resources();
    let file_id = FileId::from_raw(3);
    let span_table = SpanTable::from_ranges(
        file_id,
        &[
            ByteRange::new(0, 10).unwrap(),
            ByteRange::new(10, 20).unwrap(),
            ByteRange::new(20, 30).unwrap(),
            ByteRange::new(30, 40).unwrap(),
            ByteRange::new(40, 50).unwrap(),
        ],
    )
    .unwrap();
    let s_group = span_table.entries()[0].span_id;
    let s_frame = span_table.entries()[1].span_id;
    let s_text = span_table.entries()[2].span_id;
    let s_clipped = span_table.entries()[3].span_id;
    let s_rule = span_table.entries()[4].span_id;

    // Outer group: translate (100, 100). Inner group: scale (2.0, 2.0) + clip [0..100, 0..50].
    let local_frame = Rect::new(0.0, 0.0, 80.0, 40.0).unwrap();
    let local_text = Rect::new(10.0, 10.0, 30.0, 12.0).unwrap();
    let local_outside_clip = Rect::new(120.0, 10.0, 20.0, 12.0).unwrap();

    let inner_group = SceneItem::group(
        ItemId::from_raw(20),
        s_group,
        None,
        GroupItem {
            transform: Transform2D::scale(2.0, 2.0).unwrap(),
            clip: Some(vec![
                PathCmd::MoveTo(Point::new(0.0, 0.0).unwrap()),
                PathCmd::LineTo(Point::new(100.0, 0.0).unwrap()),
                PathCmd::LineTo(Point::new(100.0, 50.0).unwrap()),
                PathCmd::LineTo(Point::new(0.0, 50.0).unwrap()),
                PathCmd::Close,
            ]),
            clip_rule: hlx_scene::FillRule::NonZero,
            opacity: 1.0,
            compositing: Default::default(),
            children: vec![
                make_rect_path(ItemId::from_raw(21), local_frame, s_frame, 1.0, None),
                make_glyph_item(
                    ItemId::from_raw(22),
                    local_text,
                    s_text,
                    font_id,
                    "Hi",
                    None,
                ),
                make_glyph_item(
                    ItemId::from_raw(23),
                    local_outside_clip,
                    s_clipped,
                    font_id,
                    "No",
                    None,
                ),
            ],
        },
    )
    .unwrap();

    let outer_group = SceneItem::group(
        ItemId::from_raw(10),
        SpanId::DETACHED, // Detached outer group should be skipped by default.
        None,
        GroupItem {
            transform: Transform2D::translate(100.0, 100.0).unwrap(),
            clip: None,
            clip_rule: hlx_scene::FillRule::NonZero,
            opacity: 1.0,
            compositing: Default::default(),
            children: vec![inner_group],
        },
    )
    .unwrap();

    // Degenerate zero-height horizontal rules (stroke 0 and stroke 1.5).
    let zero_rule_rect = Rect::new(50.0, 300.0, 200.0, 0.0).unwrap();
    let zero_rule = SceneItem::new(
        ItemId::from_raw(30),
        zero_rule_rect,
        s_rule,
        None,
        SceneKind::Path(PathItem {
            commands: vec![
                PathCmd::MoveTo(Point::new(50.0, 300.0).unwrap()),
                PathCmd::LineTo(Point::new(250.0, 300.0).unwrap()),
            ],
            fill: None,
            stroke: Some(StrokeStyle::solid(Color::BLACK, 0.0).unwrap()),
        }),
    )
    .unwrap();

    // Detached artifact item and detached tagged heading item.
    let detached_artifact = make_glyph_item(
        ItemId::from_raw(40),
        Rect::new(50.0, 400.0, 50.0, 10.0).unwrap(),
        SpanId::DETACHED,
        font_id,
        "1",
        Some(StructTag::Artifact),
    );
    let detached_heading = make_glyph_item(
        ItemId::from_raw(41),
        Rect::new(50.0, 420.0, 80.0, 14.0).unwrap(),
        SpanId::DETACHED,
        font_id,
        "T",
        Some(StructTag::Heading(1)),
    );

    let page = PageScene::new(
        0,
        Size::US_LETTER,
        vec![outer_group, zero_rule, detached_artifact, detached_heading],
        &resources,
    )
    .unwrap();

    let idx = PageSpatialIndex::from_page(&page).unwrap();

    // Text local (10..40, 10..22) -> scaled x2 (20..80, 20..44) -> translated +(100,100) = (120..180, 120..144).
    let expected_text_bbox = Rect::new(120.0, 120.0, 60.0, 24.0).unwrap();
    let hit_text = idx
        .query_point(expected_text_bbox.center(), 10.0)
        .unwrap()
        .expect("should hit transformed glyph run");
    assert_eq!(hit_text.entry.span, s_text);
    assert_eq!(hit_text.entry.kind_priority, PRIORITY_GLYPH_RUN);
    assert_eq!(hit_text.entry.depth, 2);
    assert_eq!(hit_text.entry.bbox, expected_text_bbox);
    assert_eq!(hit_text.confidence, MatchConfidence::Exact);

    // Frame outside text: (220, 160) is inside transformed frame (100..260, 100..180).
    let hit_frame = idx
        .query_point(Point::new(220.0, 160.0).unwrap(), 10.0)
        .unwrap()
        .expect("should hit transformed frame path");
    assert_eq!(hit_frame.entry.span, s_frame);
    assert_eq!(hit_frame.entry.kind_priority, PRIORITY_PATH);
    const {
        assert!(PRIORITY_GLYPH_RUN > PRIORITY_PATH && PRIORITY_PATH > PRIORITY_GROUP);
    }

    // Clipped child must not be indexed at all.
    assert!(idx.rects_for_span(s_clipped).is_empty());

    // Degenerate zero-height horizontal rule is safely indexed and hit-testable.
    let hit_rule = idx
        .query_point(Point::new(150.0, 300.0).unwrap(), 5.0)
        .unwrap()
        .expect("degenerate rule must be hit-testable");
    assert_eq!(hit_rule.entry.span, s_rule);
    assert_eq!(hit_rule.entry.bbox, zero_rule_rect);

    // Detached items skipped by default.
    assert!(
        idx.query_point(Point::new(70.0, 405.0).unwrap(), 1.0)
            .unwrap()
            .is_none()
    );
    assert!(
        idx.query_point(Point::new(70.0, 425.0).unwrap(), 1.0)
            .unwrap()
            .is_none()
    );

    // When `include_detached_tagged` is enabled, non-Artifact detached items are indexed while
    // Artifacts remain skipped.
    let idx_tagged = PageSpatialIndex::from_page_with_options(
        &page,
        IndexOptions {
            include_detached_tagged: true,
        },
    )
    .unwrap();
    assert!(
        idx_tagged
            .query_point(Point::new(70.0, 405.0).unwrap(), 1.0)
            .unwrap()
            .is_none()
    );
    let tagged_hit = idx_tagged
        .query_point(Point::new(70.0, 425.0).unwrap(), 1.0)
        .unwrap()
        .expect("detached heading should be indexed when enabled");
    assert_eq!(tagged_hit.entry.item_id, ItemId::from_raw(41));
}

#[test]
fn document_index_incremental_update_insert_remove_truncate() {
    let (resources, font_id, _) = sample_resources();
    let f1 = FileId::from_raw(1);
    let f2 = FileId::from_raw(2);
    let t1 = SpanTable::from_ranges(
        f1,
        &[
            ByteRange::new(0, 5).unwrap(),
            ByteRange::new(6, 11).unwrap(),
        ],
    )
    .unwrap();
    let t2 = SpanTable::from_ranges(f2, &[ByteRange::new(0, 5).unwrap()]).unwrap();
    let l1 = LineIndex::new("alpha beta ");
    let l2 = LineIndex::new("gamma");
    let s1 = t1.entries()[0].span_id;
    let s2 = t1.entries()[1].span_id;
    let s3 = t2.entries()[0].span_id;

    let mut resolver = BTreeMap::new();
    resolver.insert(f1, (t1, l1));
    resolver.insert(f2, (t2, l2));

    let p0 = PageScene::new(
        0,
        Size::US_LETTER,
        vec![make_glyph_item(
            ItemId::from_raw(1),
            Rect::new(50.0, 50.0, 40.0, 10.0).unwrap(),
            s1,
            font_id,
            "a",
            None,
        )],
        &resources,
    )
    .unwrap();
    let p1 = PageScene::new(
        1,
        Size::US_LETTER,
        vec![make_glyph_item(
            ItemId::from_raw(2),
            Rect::new(50.0, 70.0, 40.0, 10.0).unwrap(),
            s2,
            font_id,
            "b",
            None,
        )],
        &resources,
    )
    .unwrap();
    let p2 = PageScene::new(
        2,
        Size::US_LETTER,
        vec![make_glyph_item(
            ItemId::from_raw(3),
            Rect::new(50.0, 90.0, 40.0, 10.0).unwrap(),
            s3,
            font_id,
            "g",
            None,
        )],
        &resources,
    )
    .unwrap();

    let mut doc = DocumentSpatialIndex::from_pages(&[p0, p1.clone(), p2.clone()]).unwrap();
    assert_eq!(doc.page_count(), 3);
    assert_eq!(doc.pages_for_span(s1), &[0]);
    assert_eq!(doc.pages_for_span(s2), &[1]);
    assert_eq!(doc.pages_for_span(s3), &[2]);

    // Update page 1 to replace s2 with s1 (now s1 spans pages 0 and 1, s2 is gone).
    let p1_new = PageScene::new(
        1,
        Size::US_LETTER,
        vec![make_glyph_item(
            ItemId::from_raw(2),
            Rect::new(80.0, 80.0, 40.0, 10.0).unwrap(),
            s1,
            font_id,
            "a",
            None,
        )],
        &resources,
    )
    .unwrap();
    doc.update_page(&p1_new).unwrap();
    assert_eq!(doc.pages_for_span(s1), &[0, 1]);
    assert!(doc.pages_for_span(s2).is_empty());
    assert_eq!(doc.pages_for_span(s3), &[2]);

    // Insert a page at index 1 -> s3 shifts from page 2 to page 3.
    let p_inserted = PageScene::new(
        0,
        Size::US_LETTER,
        vec![make_glyph_item(
            ItemId::from_raw(99),
            Rect::new(60.0, 60.0, 40.0, 10.0).unwrap(),
            s2,
            font_id,
            "b",
            None,
        )],
        &resources,
    )
    .unwrap();
    doc.insert_page(1, &p_inserted).unwrap();
    assert_eq!(doc.page_count(), 4);
    assert_eq!(doc.pages_for_span(s1), &[0, 2]);
    assert_eq!(doc.pages_for_span(s2), &[1]);
    assert_eq!(doc.pages_for_span(s3), &[3]);
    assert_eq!(doc.page(3).unwrap().page_index(), 3);

    // Multi-file forward lookup works via BTreeMap resolver.
    let f2_locs = doc.forward_lookup(f2, 0, &resolver);
    assert_eq!(f2_locs.len(), 1);
    assert_eq!(f2_locs[0].page_index, 3);

    // Remove page 1 -> s2 disappears, s1 moves back to [0, 1], s3 back to [2].
    let removed = doc.remove_page(1).unwrap();
    assert_eq!(removed.page_index(), 1);
    assert_eq!(doc.page_count(), 3);
    assert_eq!(doc.pages_for_span(s1), &[0, 1]);
    assert!(doc.pages_for_span(s2).is_empty());
    assert_eq!(doc.pages_for_span(s3), &[2]);

    // Truncate to 1 page -> drops pages 1 and 2 cleanly.
    doc.truncate_pages(1);
    assert_eq!(doc.page_count(), 1);
    assert_eq!(doc.pages_for_span(s1), &[0]);
    assert!(doc.pages_for_span(s3).is_empty());

    // Out-of-order update_page pads intermediate indices with empty pages.
    let p5 = PageScene::new(5, Size::US_LETTER, p2.items, &resources).unwrap();
    doc.update_page(&p5).unwrap();
    assert_eq!(doc.page_count(), 6);
    assert!(doc.page(3).unwrap().is_empty());
    assert_eq!(doc.pages_for_span(s3), &[5]);

    // Out-of-bounds insert/remove return typed errors.
    assert!(matches!(
        doc.insert_page(10, &p1),
        Err(SpatialError::PageIndexOutOfBounds { .. })
    ));
    assert!(matches!(
        doc.remove_page(10),
        Err(SpatialError::PageIndexOutOfBounds { .. })
    ));
}

#[test]
fn same_line_rect_coalescing() {
    let rects = vec![
        Rect::new(100.0, 200.0, 20.0, 10.0).unwrap(),
        Rect::new(122.0, 200.5, 25.0, 10.0).unwrap(),
        Rect::new(200.0, 200.0, 15.0, 10.0).unwrap(), // gap > 4 pt -> separate band
        Rect::new(100.0, 218.0, 30.0, 10.0).unwrap(), // next line
    ];
    let merged = coalesce_same_line_rects(&rects, 2.0, 4.0);
    assert_eq!(merged.len(), 3);
    assert_eq!(merged[0], Rect::new(100.0, 200.0, 47.0, 10.5).unwrap());
    assert_eq!(merged[1], rects[2]);
    assert_eq!(merged[2], rects[3]);

    // Verify ForwardLookupOptions::coalesced() flag works end-to-end.
    let (resources, font_id, _) = sample_resources();
    let file_id = FileId::from_raw(1);
    let table = SpanTable::from_ranges(file_id, &[ByteRange::new(0, 10).unwrap()]).unwrap();
    let index = LineIndex::new("hello word");
    let span = table.entries()[0].span_id;
    let page = PageScene::new(
        0,
        Size::US_LETTER,
        vec![
            make_glyph_item(ItemId::from_raw(1), rects[0], span, font_id, "hel", None),
            make_glyph_item(ItemId::from_raw(2), rects[1], span, font_id, "lo", None),
        ],
        &resources,
    )
    .unwrap();
    let mut doc = DocumentSpatialIndex::new();
    doc.update_page(&page).unwrap();

    let raw = doc.forward_lookup(file_id, 0, &(&table, &index));
    assert_eq!(raw.len(), 2);
    let coalesced = doc.forward_lookup_with_options(
        file_id,
        0,
        &(&table, &index),
        ForwardLookupOptions::coalesced(),
    );
    assert_eq!(coalesced.len(), 1);
    assert_eq!(coalesced[0].rect, merged[0]);
}

#[test]
fn dirty_rect_precision_and_edge_cases() {
    let (resources, font_id, _) = sample_resources();
    let page_size = Size::US_LETTER;
    let page_area = page_size.area();
    let span = SpanId::new(FileId::from_raw(1), 1).unwrap();

    let mut old_items = Vec::with_capacity(40);
    for line in 0..40 {
        let y = 50.0 + line as f64 * 16.0;
        let rect = Rect::new(72.0, y, 468.0, 12.0).unwrap();
        old_items.push(make_glyph_item(
            ItemId::from_raw(line as u64 + 1),
            rect,
            span,
            font_id,
            "word",
            None,
        ));
    }

    let old_page = PageScene::new(0, page_size, old_items.clone(), &resources).unwrap();

    // 1. Identical visual_hash returns empty Vec immediately.
    assert!(
        compute_dirty_rects(&old_page, &old_page, DEFAULT_DIRTY_PADDING_PT)
            .unwrap()
            .is_empty()
    );

    // 2. Editing 1 word on line 12 produces a tight dirty rect (< 10% of page area).
    let mut new_items = old_items;
    let line12_rect = Rect::new(72.0, 50.0 + 12.0 * 16.0, 468.0, 12.0).unwrap();
    new_items[12] = make_glyph_item(
        ItemId::from_raw(13),
        line12_rect,
        span,
        font_id,
        "EDIT",
        None,
    );
    let new_page = PageScene::new(0, page_size, new_items, &resources).unwrap();

    let dirty = compute_dirty_rects(&old_page, &new_page, DEFAULT_DIRTY_PADDING_PT).unwrap();
    assert_eq!(dirty.len(), 1);
    assert!(dirty[0].contains_rect(&line12_rect));
    let dirty_area_ratio = dirty[0].area() / page_area;
    assert!(
        dirty_area_ratio < 0.10,
        "expected dirty area < 10% of page, got {:.2}%",
        dirty_area_ratio * 100.0
    );

    // 3. Different page size returns full new page rect.
    let a4_page = PageScene::new(0, Size::A4, old_page.items.clone(), &resources).unwrap();
    assert_eq!(
        compute_dirty_rects(&old_page, &a4_page, 2.0).unwrap(),
        vec![Size::A4.to_rect()]
    );

    // 4. Editing > 65% of page area collapses to single full-page rect.
    let big_old = PageScene::new(
        0,
        page_size,
        vec![make_rect_path(
            ItemId::from_raw(1),
            Rect::new(20.0, 20.0, 560.0, 620.0).unwrap(),
            span,
            1.0,
            None,
        )],
        &resources,
    )
    .unwrap();
    let big_new = PageScene::new(
        0,
        page_size,
        vec![make_rect_path(
            ItemId::from_raw(1),
            Rect::new(20.0, 20.0, 560.0, 640.0).unwrap(),
            span,
            1.0,
            None,
        )],
        &resources,
    )
    .unwrap();
    assert_eq!(
        compute_dirty_rects(&big_old, &big_new, 2.0).unwrap(),
        vec![page_size.to_rect()]
    );

    // 5. Editing one leaf inside a full-page GroupItem stays localized (not full page).
    let leaf_a = make_glyph_item(
        ItemId::from_raw(100),
        Rect::new(50.0, 50.0, 60.0, 12.0).unwrap(),
        span,
        font_id,
        "aaa",
        None,
    );
    let leaf_b_old = make_glyph_item(
        ItemId::from_raw(101),
        Rect::new(50.0, 700.0, 60.0, 12.0).unwrap(),
        span,
        font_id,
        "bbb",
        None,
    );
    let leaf_b_new = make_glyph_item(
        ItemId::from_raw(101),
        Rect::new(50.0, 700.0, 60.0, 12.0).unwrap(),
        span,
        font_id,
        "ccc",
        None,
    );
    let grp_old = SceneItem::group(
        ItemId::from_raw(99),
        span,
        None,
        GroupItem {
            transform: Transform2D::IDENTITY,
            clip: None,
            clip_rule: hlx_scene::FillRule::NonZero,
            opacity: 1.0,
            compositing: Default::default(),
            children: vec![leaf_a.clone(), leaf_b_old],
        },
    )
    .unwrap();
    let grp_new = SceneItem::group(
        ItemId::from_raw(99),
        span,
        None,
        GroupItem {
            transform: Transform2D::IDENTITY,
            clip: None,
            clip_rule: hlx_scene::FillRule::NonZero,
            opacity: 1.0,
            compositing: Default::default(),
            children: vec![leaf_a, leaf_b_new],
        },
    )
    .unwrap();
    let page_grp_old = PageScene::new(0, page_size, vec![grp_old], &resources).unwrap();
    let page_grp_new = PageScene::new(0, page_size, vec![grp_new], &resources).unwrap();
    let grp_dirty = compute_dirty_rects(&page_grp_old, &page_grp_new, 2.0).unwrap();
    assert_eq!(grp_dirty.len(), 1);
    assert!(grp_dirty[0].area() / page_area < 0.05);

    // 6. Overlapping dirty rects merge into pairwise-disjoint set; off-page items discarded.
    let ov_old = PageScene::new(
        0,
        page_size,
        vec![
            make_glyph_item(
                ItemId::from_raw(1),
                Rect::new(100.0, 100.0, 40.0, 10.0).unwrap(),
                span,
                font_id,
                "a",
                None,
            ),
            make_glyph_item(
                ItemId::from_raw(2),
                Rect::new(138.0, 102.0, 40.0, 10.0).unwrap(),
                span,
                font_id,
                "b",
                None,
            ),
            make_glyph_item(
                ItemId::from_raw(3),
                Rect::new(900.0, 900.0, 20.0, 10.0).unwrap(),
                span,
                font_id,
                "off",
                None,
            ),
        ],
        &resources,
    )
    .unwrap();
    let ov_new = PageScene::new(0, page_size, vec![], &resources).unwrap();
    let ov_dirty = compute_dirty_rects(&ov_old, &ov_new, 2.0).unwrap();
    assert_eq!(ov_dirty.len(), 1);
    assert_eq!(ov_dirty[0], Rect::new(98.0, 98.0, 82.0, 16.0).unwrap());

    // 7. Invalid inputs return typed errors instead of panicking.
    assert!(matches!(
        compute_dirty_rects(&old_page, &new_page, -1.0),
        Err(SpatialError::InvalidGeometry { .. })
    ));
    assert!(matches!(
        compute_dirty_rects(&old_page, &new_page, f64::NAN),
        Err(SpatialError::InvalidGeometry { .. })
    ));
    let mut doc = DocumentSpatialIndex::new();
    let empty_table = SpanTable::new(FileId::from_raw(1)).unwrap();
    let empty_lines = LineIndex::new("");
    assert!(matches!(
        doc.backward_lookup(
            0,
            Point {
                x: f64::NAN,
                y: 0.0
            },
            10.0,
            &(&empty_table, &empty_lines)
        ),
        Err(SpatialError::Scene(
            hlx_scene::SceneError::InvalidGeometry { .. }
        ))
    ));
    assert!(matches!(
        doc.backward_lookup(0, Point::ZERO, -5.0, &(&empty_table, &empty_lines)),
        Err(SpatialError::InvalidGeometry { .. })
    ));

    // 8. Excessive group nesting returns NestingTooDeep.
    let mut nested = make_glyph_item(
        ItemId::from_raw(1),
        Rect::new(0.0, 0.0, 10.0, 10.0).unwrap(),
        span,
        font_id,
        "x",
        None,
    );
    for d in 0..=(MAX_GROUP_DEPTH + 1) {
        nested = SceneItem {
            id: ItemId::from_raw(1000 + d as u64),
            bbox: Rect::new(0.0, 0.0, 10.0, 10.0).unwrap(),
            span,
            struct_tag: None,
            kind: SceneKind::Group(GroupItem {
                transform: Transform2D::IDENTITY,
                clip: None,
                clip_rule: hlx_scene::FillRule::NonZero,
                opacity: 1.0,
                compositing: Default::default(),
                children: vec![nested],
            }),
        };
    }
    let deep_page = PageScene {
        page_index: 0,
        size: page_size,
        visual_hash: hlx_scene::SceneHash([1u8; 32]),
        pdf_hash: hlx_scene::SceneHash([1u8; 32]),
        items: vec![nested],
        form_fields: Vec::new(),
    };
    assert!(matches!(
        PageSpatialIndex::from_page(&deep_page),
        Err(SpatialError::NestingTooDeep { .. })
    ));
    doc.clear();
    assert!(doc.is_empty());
}

#[test]
fn performance_2000_item_rebuild_and_queries() {
    let (resources, font_id, image_id) = sample_resources();
    let file_id = FileId::from_raw(1);
    let count = 2_000usize;
    let mut source = String::with_capacity(count * 2);
    let mut ranges = Vec::with_capacity(count);
    for _ in 0..count {
        let start = source.len();
        source.push('x');
        ranges.push(ByteRange::new(start, start + 1).unwrap());
        source.push(' ');
    }
    let line_index = LineIndex::new(&source);
    let span_table = SpanTable::from_ranges(file_id, &ranges).unwrap();
    let spans: Vec<SpanId> = span_table.entries().iter().map(|e| e.span_id).collect();

    let mut items = Vec::with_capacity(count);
    for (i, &span) in spans.iter().enumerate() {
        let col = (i % 40) as f64;
        let row = (i / 40) as f64;
        let rect = Rect::new(20.0 + col * 14.0, 20.0 + row * 14.0, 12.0, 10.0).unwrap();
        let item = if i == count - 1 {
            SceneItem::new(
                ItemId::from_raw(i as u64 + 1),
                rect,
                span,
                None,
                SceneKind::Image(ImageItem {
                    image_id,
                    dest_rect: rect,
                    transform: Transform2D::IDENTITY,
                }),
            )
            .unwrap()
        } else {
            make_glyph_item(
                ItemId::from_raw(i as u64 + 1),
                rect,
                span,
                font_id,
                "x",
                None,
            )
        };
        items.push(item);
    }

    let page = PageScene::new(0, Size::US_LETTER, items, &resources).unwrap();

    // Warm up once, then average 10 rebuilds.
    let mut doc = DocumentSpatialIndex::new();
    doc.update_page(&page).unwrap();

    let iters = 10u32;
    let start = Instant::now();
    for _ in 0..iters {
        let _idx = PageSpatialIndex::from_page(&page).unwrap();
    }
    let avg_rebuild = start.elapsed() / iters;

    let query_iters = 100u32;
    let resolver = (&span_table, &line_index);
    let mid_span = spans[count / 2];
    let mid_offset = ranges[count / 2].start;
    let mid_point = page.items[count / 2].bbox.center();

    let fwd_start = Instant::now();
    for _ in 0..query_iters {
        let locs = doc.forward_lookup(file_id, mid_offset, &resolver);
        assert_eq!(locs.len(), 1);
    }
    let avg_fwd = fwd_start.elapsed() / query_iters;

    let bwd_start = Instant::now();
    for _ in 0..query_iters {
        let hit = doc
            .backward_lookup(0, mid_point, 18.0, &resolver)
            .unwrap()
            .unwrap();
        assert_eq!(hit.span, mid_span);
    }
    let avg_bwd = bwd_start.elapsed() / query_iters;

    eprintln!(
        "2000-item perf: rebuild={avg_rebuild:?}, forward_lookup={avg_fwd:?}, backward_lookup={avg_bwd:?}"
    );

    #[cfg(not(debug_assertions))]
    {
        assert!(
            avg_rebuild.as_micros() < 1_000,
            "expected rebuild < 1 ms in release, got {avg_rebuild:?}"
        );
        assert!(
            avg_fwd.as_micros() < 50,
            "expected forward_lookup < 50 us in release, got {avg_fwd:?}"
        );
        assert!(
            avg_bwd.as_micros() < 50,
            "expected backward_lookup < 50 us in release, got {avg_bwd:?}"
        );
    }
}

#[test]
fn a_changed_layer_is_dirty_beside_other_changes() {
    let (resources, font_id, _) = sample_resources();
    let page = |opacity, child_opacity, compositing, text: &str| {
        let leaf = |id, x, text: &str| {
            let area = Rect::new(x, 100.0, 20.0, 10.0).unwrap();
            make_glyph_item(
                ItemId::from_raw(id),
                area,
                SpanId::DETACHED,
                font_id,
                text,
                None,
            )
        };
        let group = |id, opacity, compositing, children| {
            let group = GroupItem {
                transform: Transform2D::IDENTITY,
                clip: None,
                clip_rule: hlx_scene::FillRule::NonZero,
                opacity,
                compositing,
                children,
            };
            SceneItem::group(ItemId::from_raw(id), SpanId::DETACHED, None, group).unwrap()
        };
        let children = [leaf(1, 50.0, "a"), leaf(2, 60.0, "b")]
            .into_iter()
            .zip([11, 12]);
        let children =
            children.map(|(leaf, id)| group(id, child_opacity, Compositing::default(), vec![leaf]));
        let layer = group(3, opacity, compositing, children.collect());
        let size = Size::new(612.0, 792.0).unwrap();
        PageScene::new(0, size, vec![layer, leaf(4, 500.0, text)], &resources).unwrap()
    };
    let default = Compositing::default();
    let old = page(0.5, 1.0, default, "old");
    let covers = |new: &PageScene, x: f64| {
        let dirty = compute_dirty_rects(&old, new, 2.0).unwrap();
        dirty
            .iter()
            .any(|rect| rect.min_x() < x && rect.max_x() > x)
    };
    let other = page(0.5, 1.0, default, "new");
    assert!(covers(&other, 505.0) && !covers(&other, 55.0));
    let multiply = Compositing {
        blend_mode: BlendMode::Multiply,
        ..default
    };
    let knockout = Compositing {
        knockout: true,
        ..default
    };
    for new in [
        page(0.5, 1.0, multiply, "new"),
        page(0.5, 1.0, knockout, "new"),
        page(1.0, 0.5, default, "new"),
    ] {
        assert!(covers(&new, 505.0) && covers(&new, 55.0));
    }
}
