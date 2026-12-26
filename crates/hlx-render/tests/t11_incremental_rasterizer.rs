#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use hlx_pdf_inc::{IncrementalPdfSession, PdfVersion};
use hlx_render::{
    DEFAULT_TILE_SIZE_PX, IncrementalPdfRenderer, PixelRect, RenderConfig, RenderError, Rotation,
    TileCache, TileKey, TiledPageSurface, dpi_to_zoom_bucket, highlight_rects_to_pixels,
    highlight_rects_to_pixels_rotated, scale_to_zoom_bucket, zoom_bucket_to_dpi,
};
use hlx_scene::{
    Color, ContentHash, DocumentScene, FillRule, FillStyle, FontDescriptor, FontId, FontStyle,
    GlyphRun, ItemId, LineCap, LineJoin, PageScene, PathCmd, PathItem, Point, PositionedGlyph,
    Rect, ResourceRegistry, SceneItem, SceneKind, Size, SpanId, StrokeStyle, diff_documents,
};
use hlx_spatial::{DEFAULT_DIRTY_PADDING_PT, compute_dirty_rects};

// ---------------------------------------------------------------------------
// Deterministic synthetic TTF builder with real visible glyph outlines
// ---------------------------------------------------------------------------

struct SimpleTtfBuilder {
    postscript_name: String,
    glyph_widths: Vec<u16>,
    /// `(unicode, gid)` mappings.
    bmp_mappings: Vec<(u16, u16)>,
}

impl SimpleTtfBuilder {
    fn sample(ps_name: &str) -> Self {
        Self {
            postscript_name: ps_name.to_string(),
            // GID 0: .notdef, 1: 'H', 2: 'e', 3: 'l', 4: 'o', 5: ' ', 6: 'A', 7: 'B'
            glyph_widths: vec![500, 620, 520, 300, 540, 260, 600, 600],
            bmp_mappings: vec![
                (b' ' as u16, 5),
                (b'A' as u16, 6),
                (b'B' as u16, 7),
                (b'H' as u16, 1),
                (b'e' as u16, 2),
                (b'l' as u16, 3),
                (b'o' as u16, 4),
            ],
        }
    }

    fn build(&self) -> Vec<u8> {
        let num_glyphs = self.glyph_widths.len() as u16;
        let mut tables: Vec<([u8; 4], Vec<u8>)> = Vec::new();

        // Build simple rectangular contours for every non-space glyph so hayro rasterizes real pixels.
        let mut glyf = Vec::new();
        let mut loca = Vec::with_capacity((self.glyph_widths.len() + 1) * 2);
        for (gid, &adv) in self.glyph_widths.iter().enumerate() {
            loca.extend_from_slice(&((glyf.len() / 2) as u16).to_be_bytes());
            if gid == 5 {
                // Space has no outline.
                continue;
            }
            let x_min: i16 = 40;
            let x_max: i16 = (adv as i16) - 40;
            let y_min: i16 = 0;
            let y_max: i16 = match gid {
                1 | 3 | 6 | 7 => 700,
                _ => 500,
            };
            // Simple glyph header: 1 contour, bbox.
            glyf.extend_from_slice(&1i16.to_be_bytes()); // numberOfContours
            glyf.extend_from_slice(&x_min.to_be_bytes());
            glyf.extend_from_slice(&y_min.to_be_bytes());
            glyf.extend_from_slice(&x_max.to_be_bytes());
            glyf.extend_from_slice(&y_max.to_be_bytes());
            glyf.extend_from_slice(&3u16.to_be_bytes()); // endPtsOfContours[0] = 3 (4 points)
            glyf.extend_from_slice(&0u16.to_be_bytes()); // instructionLength = 0
            // flags: 4 on-curve points (0x01)
            glyf.extend_from_slice(&[0x01, 0x01, 0x01, 0x01]);
            // x deltas: (x_min, +w, 0, -w)
            let w = x_max - x_min;
            let h = y_max - y_min;
            glyf.extend_from_slice(&x_min.to_be_bytes());
            glyf.extend_from_slice(&w.to_be_bytes());
            glyf.extend_from_slice(&0i16.to_be_bytes());
            glyf.extend_from_slice(&(-w).to_be_bytes());
            // y deltas: (y_min, 0, +h, 0)
            glyf.extend_from_slice(&y_min.to_be_bytes());
            glyf.extend_from_slice(&0i16.to_be_bytes());
            glyf.extend_from_slice(&h.to_be_bytes());
            glyf.extend_from_slice(&0i16.to_be_bytes());
            // Ensure even byte alignment for short loca format.
            if glyf.len() % 2 != 0 {
                glyf.push(0);
            }
        }
        loca.extend_from_slice(&((glyf.len() / 2) as u16).to_be_bytes());

        let mut head = vec![0u8; 54];
        head[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
        head[12..16].copy_from_slice(&0x5F0F_3CF5u32.to_be_bytes());
        head[18..20].copy_from_slice(&1000u16.to_be_bytes()); // unitsPerEm
        head[36..38].copy_from_slice(&0i16.to_be_bytes());
        head[38..40].copy_from_slice(&(-200i16).to_be_bytes());
        head[40..42].copy_from_slice(&700i16.to_be_bytes());
        head[42..44].copy_from_slice(&800i16.to_be_bytes());
        head[50..52].copy_from_slice(&0i16.to_be_bytes()); // indexToLocFormat = 0 (short)
        tables.push((*b"head", head));

        let mut hhea = vec![0u8; 36];
        hhea[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
        hhea[4..6].copy_from_slice(&800i16.to_be_bytes());
        hhea[6..8].copy_from_slice(&(-200i16).to_be_bytes());
        hhea[34..36].copy_from_slice(&num_glyphs.to_be_bytes());
        tables.push((*b"hhea", hhea));

        let mut maxp = vec![0u8; 32];
        maxp[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
        maxp[4..6].copy_from_slice(&num_glyphs.to_be_bytes());
        maxp[6..8].copy_from_slice(&4u16.to_be_bytes()); // maxPoints
        maxp[8..10].copy_from_slice(&1u16.to_be_bytes()); // maxContours
        tables.push((*b"maxp", maxp));

        let mut hmtx = Vec::with_capacity(self.glyph_widths.len() * 4);
        for &w in &self.glyph_widths {
            hmtx.extend_from_slice(&w.to_be_bytes());
            hmtx.extend_from_slice(&40i16.to_be_bytes());
        }
        tables.push((*b"hmtx", hmtx));
        tables.push((*b"loca", loca));
        tables.push((*b"glyf", glyf));

        let mut os2 = vec![0u8; 96];
        os2[0..2].copy_from_slice(&4u16.to_be_bytes());
        os2[68..70].copy_from_slice(&800i16.to_be_bytes());
        os2[70..72].copy_from_slice(&(-200i16).to_be_bytes());
        os2[88..90].copy_from_slice(&700i16.to_be_bytes());
        tables.push((*b"OS/2", os2));

        let mut post = vec![0u8; 32];
        post[0..4].copy_from_slice(&0x0003_0000u32.to_be_bytes());
        tables.push((*b"post", post));

        let mut ps_utf16 = Vec::new();
        for unit in self.postscript_name.encode_utf16() {
            ps_utf16.extend_from_slice(&unit.to_be_bytes());
        }
        let mut name = Vec::new();
        name.extend_from_slice(&0u16.to_be_bytes());
        name.extend_from_slice(&1u16.to_be_bytes());
        name.extend_from_slice(&18u16.to_be_bytes());
        name.extend_from_slice(&3u16.to_be_bytes());
        name.extend_from_slice(&1u16.to_be_bytes());
        name.extend_from_slice(&0x0409u16.to_be_bytes());
        name.extend_from_slice(&6u16.to_be_bytes());
        name.extend_from_slice(&(ps_utf16.len() as u16).to_be_bytes());
        name.extend_from_slice(&0u16.to_be_bytes());
        name.extend_from_slice(&ps_utf16);
        tables.push((*b"name", name));

        // Format 4 cmap subtable.
        let mut bmp = self.bmp_mappings.clone();
        bmp.sort_by_key(|&(cp, _)| cp);
        let seg_count = bmp.len() + 1;
        let seg_count_x2 = (seg_count * 2) as u16;
        let mut fmt4 = Vec::new();
        fmt4.extend_from_slice(&4u16.to_be_bytes());
        let fmt4_len = (16 + seg_count * 8) as u16;
        fmt4.extend_from_slice(&fmt4_len.to_be_bytes());
        fmt4.extend_from_slice(&0u16.to_be_bytes());
        fmt4.extend_from_slice(&seg_count_x2.to_be_bytes());
        fmt4.extend_from_slice(&2u16.to_be_bytes());
        fmt4.extend_from_slice(&0u16.to_be_bytes());
        fmt4.extend_from_slice(&(seg_count_x2.saturating_sub(2)).to_be_bytes());
        for &(cp, _) in &bmp {
            fmt4.extend_from_slice(&cp.to_be_bytes());
        }
        fmt4.extend_from_slice(&0xFFFFu16.to_be_bytes());
        fmt4.extend_from_slice(&0u16.to_be_bytes());
        for &(cp, _) in &bmp {
            fmt4.extend_from_slice(&cp.to_be_bytes());
        }
        fmt4.extend_from_slice(&0xFFFFu16.to_be_bytes());
        for &(cp, gid) in &bmp {
            let delta = (i32::from(gid) - i32::from(cp)) as i16;
            fmt4.extend_from_slice(&delta.to_be_bytes());
        }
        fmt4.extend_from_slice(&1i16.to_be_bytes());
        for _ in 0..seg_count {
            fmt4.extend_from_slice(&0u16.to_be_bytes());
        }

        let mut cmap = Vec::new();
        cmap.extend_from_slice(&0u16.to_be_bytes());
        cmap.extend_from_slice(&1u16.to_be_bytes());
        cmap.extend_from_slice(&3u16.to_be_bytes());
        cmap.extend_from_slice(&1u16.to_be_bytes());
        cmap.extend_from_slice(&12u32.to_be_bytes());
        cmap.extend_from_slice(&fmt4);
        tables.push((*b"cmap", cmap));

        tables.sort_by_key(|(tag, _)| *tag);
        let num_tables = tables.len() as u16;
        let header_size = 12 + (tables.len() * 16);
        let mut out = vec![0u8; header_size];
        out[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
        out[4..6].copy_from_slice(&num_tables.to_be_bytes());
        for (i, (tag, data)) in tables.iter().enumerate() {
            while !out.len().is_multiple_of(4) {
                out.push(0);
            }
            let offset = out.len() as u32;
            out.extend_from_slice(data);
            let len = data.len() as u32;
            let rec = 12 + i * 16;
            out[rec..rec + 4].copy_from_slice(tag);
            out[rec + 4..rec + 8].copy_from_slice(&0u32.to_be_bytes());
            out[rec + 8..rec + 12].copy_from_slice(&offset.to_be_bytes());
            out[rec + 12..rec + 16].copy_from_slice(&len.to_be_bytes());
        }
        out
    }
}

// ---------------------------------------------------------------------------
// Scene & PDF fixture helpers
// ---------------------------------------------------------------------------

fn register_test_font() -> (ResourceRegistry, FontId, ContentHash, Vec<u8>) {
    let ttf = SimpleTtfBuilder::sample("HlxRenderTest").build();
    let hash = ContentHash::hash_bytes(&ttf);
    let mut registry = ResourceRegistry::new();
    let font_id = registry
        .register_font(FontDescriptor {
            family_name: "HlxRenderTest".to_string(),
            postscript_name: "HlxRenderTest".to_string(),
            style: FontStyle::Normal,
            weight: 400,
            content_hash: hash,
            units_per_em: 1000,
        })
        .unwrap();
    (registry, font_id, hash, ttf)
}

fn rect_item(item_id: u64, rect: Rect, color: Color) -> SceneItem {
    let commands = vec![
        PathCmd::MoveTo(Point::new(rect.x, rect.y).unwrap()),
        PathCmd::LineTo(Point::new(rect.max_x(), rect.y).unwrap()),
        PathCmd::LineTo(Point::new(rect.max_x(), rect.max_y()).unwrap()),
        PathCmd::LineTo(Point::new(rect.x, rect.max_y()).unwrap()),
        PathCmd::Close,
    ];
    SceneItem::new(
        ItemId::from_raw(item_id),
        rect,
        SpanId::DETACHED,
        None,
        SceneKind::Path(PathItem {
            commands,
            fill: Some(FillStyle {
                color,
                rule: FillRule::NonZero,
            }),
            stroke: None,
        }),
    )
    .unwrap()
}

fn diagonal_stroke_item(item_id: u64, p0: Point, p1: Point, width: f64, color: Color) -> SceneItem {
    let min_x = p0.x.min(p1.x) - width;
    let min_y = p0.y.min(p1.y) - width;
    let max_x = p0.x.max(p1.x) + width;
    let max_y = p0.y.max(p1.y) + width;
    let bbox = Rect::from_min_max(min_x, min_y, max_x, max_y).unwrap();
    SceneItem::new(
        ItemId::from_raw(item_id),
        bbox,
        SpanId::DETACHED,
        None,
        SceneKind::Path(PathItem {
            commands: vec![PathCmd::MoveTo(p0), PathCmd::LineTo(p1)],
            fill: None,
            stroke: Some(StrokeStyle {
                color,
                width,
                line_cap: LineCap::Round,
                line_join: LineJoin::Round,
                miter_limit: 4.0,
                dash_array: Vec::new(),
                dash_phase: 0.0,
            }),
        }),
    )
    .unwrap()
}

fn curve_stroke_item(item_id: u64, color: Color) -> SceneItem {
    let commands = vec![
        PathCmd::MoveTo(Point::new(50.0, 200.0).unwrap()),
        PathCmd::CubicTo {
            ctrl1: Point::new(200.0, 50.0).unwrap(),
            ctrl2: Point::new(350.0, 500.0).unwrap(),
            to: Point::new(560.0, 380.0).unwrap(),
        },
    ];
    let bbox = Rect::from_min_max(45.0, 45.0, 565.0, 505.0).unwrap();
    SceneItem::new(
        ItemId::from_raw(item_id),
        bbox,
        SpanId::DETACHED,
        None,
        SceneKind::Path(PathItem {
            commands,
            fill: None,
            stroke: Some(StrokeStyle::solid(color, 3.5).unwrap()),
        }),
    )
    .unwrap()
}

fn glyph_line_item(
    item_id: u64,
    font_id: FontId,
    x: f64,
    y: f64,
    word: &str,
    color: Color,
) -> SceneItem {
    let mut glyphs = Vec::new();
    let size = 12.0_f32;
    let adv = size * 0.55;
    for ch in word.chars() {
        let gid = match ch {
            'H' => 1,
            'e' => 2,
            'l' => 3,
            'o' => 4,
            'A' => 6,
            'B' => 7,
            _ => 5,
        };
        glyphs.push(PositionedGlyph {
            glyph_id: gid,
            x_advance: adv,
            x_offset: 0.0,
            y_offset: 0.0,
            unicode_cluster: ch.to_string(),
        });
    }
    let width = (glyphs.len() as f64) * f64::from(adv);
    let bbox = Rect::new(
        x,
        y - f64::from(size),
        width.max(1.0),
        f64::from(size) * 1.2,
    )
    .unwrap();
    SceneItem::new(
        ItemId::from_raw(item_id),
        bbox,
        SpanId::DETACHED,
        None,
        SceneKind::GlyphRun(GlyphRun {
            font: font_id,
            font_size_pt: size,
            color,
            origin: Point::new(x, y).unwrap(),
            glyphs,
        }),
    )
    .unwrap()
}

fn make_session_and_registry() -> (IncrementalPdfSession, ResourceRegistry, FontId) {
    let (registry, font_id, hash, ttf) = register_test_font();
    let mut session = IncrementalPdfSession::new(PdfVersion::Pdf20, [0x42; 16]);
    session.provide_font_bytes(hash, ttf);
    (session, registry, font_id)
}

fn rich_page(
    page_index: u32,
    font_id: FontId,
    registry: &ResourceRegistry,
    line_text: &str,
    line_color: Color,
) -> PageScene {
    let items = vec![
        // Header banner crossing horizontal tile boundaries.
        rect_item(
            1,
            Rect::new(20.0, 20.0, 570.0, 28.0).unwrap(),
            Color::rgb8(38, 89, 166),
        ),
        // Small target line inside a single 256x256 tile region (at 150 DPI, 122.88pt = 256px).
        glyph_line_item(2, font_id, 40.0, 100.0, line_text, line_color),
        // Small accent marker next to the line.
        rect_item(3, Rect::new(40.0, 106.0, 30.0, 4.0).unwrap(), line_color),
        // Diagonal stroke intentionally crossing multiple vertical and horizontal tile seams.
        diagonal_stroke_item(
            4,
            Point::new(10.0, 10.0).unwrap(),
            Point::new(600.0, 780.0).unwrap(),
            2.25,
            Color::rgb8(217, 46, 31),
        ),
        // Cubic Bezier curve crossing tile seams at fractional coordinates.
        curve_stroke_item(5, Color::rgb8(26, 148, 71)),
        // Bottom-right block touching edge partial tiles.
        rect_item(
            6,
            Rect::new(500.0, 700.0, 95.0, 75.0).unwrap(),
            Color::rgb8(76, 51, 140),
        ),
    ];
    PageScene::new(page_index, Size::US_LETTER, items, registry).unwrap()
}

fn count_non_white_pixels(pixmap: &hlx_render::RgbaPixmap) -> usize {
    pixmap
        .pixels
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|px| px[0] != 255 || px[1] != 255 || px[2] != 255 || px[3] != 255)
        .count()
}

// ---------------------------------------------------------------------------
// Acceptance Criterion 1: Partial tile invalidation
// ---------------------------------------------------------------------------

#[test]
fn partial_tile_invalidation_updates_only_dirty_tiles_and_preserves_other_pages() {
    let (mut session, registry, font_id) = make_session_and_registry();

    let page0_v0 = rich_page(0, font_id, &registry, "Hello", Color::BLACK);
    let page1_v0 = rich_page(1, font_id, &registry, "World", Color::rgb8(0, 0, 204));
    let doc_v0 =
        DocumentScene::new(vec![page0_v0.clone(), page1_v0.clone()], registry.clone()).unwrap();
    session.initialize(&doc_v0, &registry).unwrap();
    let pdf_v0: Arc<[u8]> = Arc::from(session.full_bytes().to_vec());

    let mut renderer = IncrementalPdfRenderer::new(RenderConfig {
        tile_size_px: DEFAULT_TILE_SIZE_PX,
        default_dpi: 150.0,
        ..Default::default()
    })
    .unwrap();
    renderer.load_pdf(pdf_v0).unwrap();

    // Render all tiles on both pages at 150 DPI (1275 x 1650 px -> 5 x 7 = 35 tiles per page).
    let surf0 = renderer.page_surface(0).unwrap();
    let surf1 = renderer.page_surface(1).unwrap();
    assert_eq!(surf0.pixel_width, 1275);
    assert_eq!(surf0.pixel_height, 1650);
    assert_eq!(surf0.total_tiles(), 35);

    let keys0 = surf0.all_tile_keys();
    let keys1 = surf1.all_tile_keys();
    renderer.render_tiles(&keys0).unwrap();
    renderer.render_tiles(&keys1).unwrap();
    assert_eq!(renderer.cache().tile_count_for_page(0), 35);
    assert_eq!(renderer.cache().tile_count_for_page(1), 35);

    // Apply an incremental update modifying only 1 small line on page 0.
    let page0_v1 = rich_page(0, font_id, &registry, "ABBA", Color::rgb8(230, 26, 26));
    let doc_v1 = DocumentScene::new(vec![page0_v1.clone(), page1_v0], registry.clone()).unwrap();
    let dirty_rects = compute_dirty_rects(&page0_v0, &page0_v1, DEFAULT_DIRTY_PADDING_PT).unwrap();
    assert!(!dirty_rects.is_empty());

    let diff = diff_documents(&doc_v0, &doc_v1);
    session.apply_diff(&diff, &doc_v1, &registry).unwrap();
    let pdf_v1: Arc<[u8]> = Arc::from(session.full_bytes().to_vec());

    let invalidated = renderer
        .apply_invalidation(pdf_v1, &[(0, dirty_rects)])
        .unwrap();

    assert!(
        !invalidated.is_empty(),
        "expected at least one invalidated tile"
    );
    assert!(
        invalidated.len() * 5 <= surf0.total_tiles(),
        "expected <= 20% of page 0 tiles invalidated, got {}/{}",
        invalidated.len(),
        surf0.total_tiles()
    );
    assert!(
        invalidated.iter().all(|k| k.page_index == 0),
        "no tiles on unchanged page 1 may be invalidated"
    );
    assert_eq!(renderer.page_revision(0), 1);
    assert_eq!(renderer.page_revision(1), 0);
    assert_eq!(renderer.cache().tile_count_for_page(1), 35);
    assert_eq!(
        renderer.cache().tile_count_for_page(0),
        surf0.total_tiles() - invalidated.len()
    );

    // Untouched tiles on both pages remain O(1) cache hits.
    let hits_before = renderer.cache().hit_count();
    let misses_before = renderer.cache().miss_count();
    for key in &keys1 {
        let tile = renderer.render_tile(*key).unwrap();
        assert_eq!(tile.page_revision, 0);
    }
    assert_eq!(
        renderer.cache().hit_count() - hits_before,
        keys1.len() as u64
    );
    assert_eq!(renderer.cache().miss_count(), misses_before);
}

// ---------------------------------------------------------------------------
// Acceptance Criterion 2: Visual equivalence (1.0x, 1.25x, 1.5x, 150 DPI)
// ---------------------------------------------------------------------------

fn assert_pixels_exact(
    stitched: &hlx_render::RgbaPixmap,
    full: &hlx_render::RgbaPixmap,
    label: &str,
) {
    assert_eq!(stitched.width, full.width, "width mismatch for {label}");
    assert_eq!(stitched.height, full.height, "height mismatch for {label}");
    if stitched.pixels != full.pixels {
        let mut diffs = 0usize;
        let mut max_delta = 0u8;
        let mut samples = Vec::new();
        for y in 0..full.height {
            for x in 0..full.width {
                let s = stitched.pixel_at(x, y).unwrap();
                let f = full.pixel_at(x, y).unwrap();
                if s != f {
                    diffs += 1;
                    for i in 0..4 {
                        max_delta = max_delta.max(s[i].abs_diff(f[i]));
                    }
                    if samples.len() < 12 {
                        samples.push((x, y, s, f));
                    }
                }
            }
        }
        panic!(
            "pixel mismatch for {label}: {diffs}/{} pixels differ (max_delta={max_delta}), samples={samples:?}",
            full.width * full.height
        );
    }
}

#[test]
fn stitched_tiles_match_full_page_pixel_exact_after_incremental_update() {
    for dpi in [72.0_f32, 90.0_f32, 108.0_f32, 150.0_f32] {
        let (mut session, registry, font_id) = make_session_and_registry();

        let page0_v0 = rich_page(0, font_id, &registry, "Hello", Color::BLACK);
        let doc_v0 = DocumentScene::new(vec![page0_v0.clone()], registry.clone()).unwrap();
        session.initialize(&doc_v0, &registry).unwrap();
        let pdf_v0: Arc<[u8]> = Arc::from(session.full_bytes().to_vec());

        let mut renderer = IncrementalPdfRenderer::new(RenderConfig {
            tile_size_px: DEFAULT_TILE_SIZE_PX,
            default_dpi: dpi,
            ..Default::default()
        })
        .unwrap();
        renderer.load_pdf(pdf_v0).unwrap();

        // Warm all tiles at v0.
        let surf = renderer.page_surface(0).unwrap();
        renderer.render_tiles(&surf.all_tile_keys()).unwrap();

        // Modify page 0 incrementally and invalidate only dirty tiles.
        let page0_v1 = rich_page(0, font_id, &registry, "ABBA", Color::rgb8(230, 13, 64));
        let doc_v1 = DocumentScene::new(vec![page0_v1.clone()], registry.clone()).unwrap();
        let dirty_rects =
            compute_dirty_rects(&page0_v0, &page0_v1, DEFAULT_DIRTY_PADDING_PT).unwrap();
        let diff = diff_documents(&doc_v0, &doc_v1);
        session.apply_diff(&diff, &doc_v1, &registry).unwrap();
        let pdf_v1: Arc<[u8]> = Arc::from(session.full_bytes().to_vec());

        let invalidated = renderer
            .apply_invalidation(pdf_v1, &[(0, dirty_rects)])
            .unwrap();
        assert!(!invalidated.is_empty());

        // Re-render only the invalidated tiles, keeping untouched v0 tiles in cache.
        renderer.render_tiles(&invalidated).unwrap();

        // Stitch full page from mixed cached (v0) + refreshed (v1) tiles.
        let stitched = renderer.stitch_page(0).unwrap();
        let full_page = renderer.render_page(0, dpi).unwrap();

        assert!(
            count_non_white_pixels(&full_page) > 500,
            "expected visible non-white pixels at {dpi} DPI"
        );
        assert_pixels_exact(&stitched, &full_page, &format!("{dpi} DPI"));

        // Verify arbitrary region render matches the exact sub-rect of the full page.
        let clip_pt = Rect::new(35.0, 82.0, 140.0, 55.0).unwrap();
        let region = renderer.render_page_region(0, clip_pt, dpi).unwrap();
        assert!(!region.is_empty());
        for y in 0..region.height {
            for x in 0..region.width {
                assert_eq!(
                    region.pixel_at(x, y),
                    full_page.pixel_at(region.origin_x + x, region.origin_y + y),
                    "region pixel mismatch at ({x}, {y}) for {dpi} DPI"
                );
            }
        }
    }
}

#[test]
fn stitched_tiles_match_full_page_across_all_rotations() {
    let (mut session, registry, font_id) = make_session_and_registry();
    let doc = DocumentScene::new(
        vec![rich_page(0, font_id, &registry, "Hello", Color::BLACK)],
        registry.clone(),
    )
    .unwrap();
    session.initialize(&doc, &registry).unwrap();
    let pdf: Arc<[u8]> = Arc::from(session.full_bytes().to_vec());

    for rotation in [
        Rotation::Deg0,
        Rotation::Deg90,
        Rotation::Deg180,
        Rotation::Deg270,
    ] {
        let mut renderer = IncrementalPdfRenderer::new(RenderConfig {
            tile_size_px: DEFAULT_TILE_SIZE_PX,
            default_dpi: 108.0, // 1.5x fractional scaling
            rotation,
            ..Default::default()
        })
        .unwrap();
        renderer.load_pdf(Arc::clone(&pdf)).unwrap();

        let stitched = renderer.stitch_page(0).unwrap();
        let full = renderer.render_page(0, 108.0).unwrap();
        assert_pixels_exact(&stitched, &full, &format!("{rotation:?}"));
    }
}

// ---------------------------------------------------------------------------
// Acceptance Criterion 3: LRU memory bound
// ---------------------------------------------------------------------------

#[test]
fn lru_cache_respects_two_mib_budget_across_twenty_pages() {
    const BUDGET_BYTES: usize = 2 * 1024 * 1024;
    const ONE_TILE_BYTES: usize =
        (DEFAULT_TILE_SIZE_PX as usize) * (DEFAULT_TILE_SIZE_PX as usize) * 4;

    let (mut session, registry, font_id) = make_session_and_registry();
    let pages: Vec<PageScene> = (0..20)
        .map(|i| rich_page(i, font_id, &registry, "Hello", Color::BLACK))
        .collect();
    let doc = DocumentScene::new(pages, registry.clone()).unwrap();
    session.initialize(&doc, &registry).unwrap();
    let pdf: Arc<[u8]> = Arc::from(session.full_bytes().to_vec());

    let mut renderer = IncrementalPdfRenderer::new(RenderConfig {
        tile_size_px: DEFAULT_TILE_SIZE_PX,
        cache_budget_bytes: BUDGET_BYTES,
        default_dpi: 150.0,
        ..Default::default()
    })
    .unwrap();
    renderer.load_pdf(pdf).unwrap();

    for page_index in 0..20 {
        let surf = renderer.page_surface(page_index).unwrap();
        for key in surf.all_tile_keys() {
            let _ = renderer.render_tile(key).unwrap();
            assert!(
                renderer.cache().memory_bytes() <= BUDGET_BYTES + ONE_TILE_BYTES,
                "cache exceeded budget + 1 tile: {} > {}",
                renderer.cache().memory_bytes(),
                BUDGET_BYTES + ONE_TILE_BYTES
            );
        }
    }
    assert!(
        renderer.cache().eviction_count() > 0,
        "expected LRU evictions after rendering 20 pages into 2 MiB budget"
    );
}

// ---------------------------------------------------------------------------
// Acceptance Criterion 4 (Edge Case): Page count shrinkage
// ---------------------------------------------------------------------------

#[test]
fn page_count_shrinkage_evicts_removed_pages_and_keeps_remaining_pages() {
    let (mut session, registry, font_id) = make_session_and_registry();
    let pages_v0: Vec<PageScene> = (0..4)
        .map(|i| rich_page(i, font_id, &registry, "Hello", Color::BLACK))
        .collect();
    let doc_v0 = DocumentScene::new(pages_v0.clone(), registry.clone()).unwrap();
    session.initialize(&doc_v0, &registry).unwrap();
    let pdf_v0: Arc<[u8]> = Arc::from(session.full_bytes().to_vec());

    let mut renderer = IncrementalPdfRenderer::new(RenderConfig {
        tile_size_px: DEFAULT_TILE_SIZE_PX,
        default_dpi: 72.0,
        ..Default::default()
    })
    .unwrap();
    renderer.load_pdf(pdf_v0).unwrap();

    for page_index in 0..4 {
        let keys = renderer.page_surface(page_index).unwrap().all_tile_keys();
        renderer.render_tiles(&keys).unwrap();
    }
    let page0_count = renderer.cache().tile_count_for_page(0);
    let page1_count = renderer.cache().tile_count_for_page(1);
    assert!(page0_count > 0 && page1_count > 0);
    assert!(renderer.cache().tile_count_for_page(2) > 0);
    assert!(renderer.cache().tile_count_for_page(3) > 0);

    // Shrink document from 4 pages to 2 pages.
    let doc_v1 = DocumentScene::new(pages_v0[..2].to_vec(), registry.clone()).unwrap();
    let diff = diff_documents(&doc_v0, &doc_v1);
    session.apply_diff(&diff, &doc_v1, &registry).unwrap();
    let pdf_v1: Arc<[u8]> = Arc::from(session.full_bytes().to_vec());

    let invalidated = renderer.apply_invalidation(pdf_v1, &[]).unwrap();
    assert_eq!(renderer.page_count(), 2);
    assert_eq!(renderer.cache().tile_count_for_page(2), 0);
    assert_eq!(renderer.cache().tile_count_for_page(3), 0);
    assert!(invalidated.iter().all(|k| k.page_index >= 2));
    assert!(!invalidated.is_empty());

    // Surviving pages retain 100% of their cached tiles.
    assert_eq!(renderer.cache().tile_count_for_page(0), page0_count);
    assert_eq!(renderer.cache().tile_count_for_page(1), page1_count);

    // Requesting a removed page returns PageOutOfRange.
    let err = renderer
        .render_tile(TileKey {
            page_index: 2,
            zoom_bucket: renderer.active_zoom_bucket(),
            tile_x: 0,
            tile_y: 0,
        })
        .unwrap_err();
    assert!(matches!(
        err,
        RenderError::PageOutOfRange {
            page_index: 2,
            page_count: 2
        }
    ));
}

// ---------------------------------------------------------------------------
// Overlays, Zoom Buckets, LRU Semantics, and Error Handling
// ---------------------------------------------------------------------------

#[test]
fn highlight_rects_align_without_rounding_drift() {
    let rect = Rect::new(72.0, 144.0, 144.0, 72.0).unwrap();
    for (scale, expected) in [
        (1.0_f32, PixelRect::new(72, 144, 144, 72)),
        (1.25_f32, PixelRect::new(90, 180, 180, 90)),
        (1.5_f32, PixelRect::new(108, 216, 216, 108)),
        (2.0_f32, PixelRect::new(144, 288, 288, 144)),
        (3.0_f32, PixelRect::new(216, 432, 432, 216)),
    ] {
        let dpi = scale * 72.0;
        let out = highlight_rects_to_pixels(&[rect], dpi);
        assert_eq!(out, vec![expected], "mismatch at {scale}x ({dpi} DPI)");
    }

    // Invalid DPI returns empty without panicking; invalid rects are skipped.
    assert!(highlight_rects_to_pixels(&[rect], 0.0).is_empty());
    assert!(highlight_rects_to_pixels(&[rect], f32::NAN).is_empty());
    let bad_rect = Rect {
        x: f64::NAN,
        y: 0.0,
        width: 10.0,
        height: 10.0,
    };
    assert_eq!(highlight_rects_to_pixels(&[bad_rect, rect], 72.0).len(), 1);

    // Rotated helper maps coordinates cleanly.
    let rot = highlight_rects_to_pixels_rotated(&[rect], Size::US_LETTER, 72.0, Rotation::Deg90);
    assert_eq!(rot, vec![PixelRect::new(792 - 216, 72, 72, 144)]);
}

#[test]
fn zoom_change_keeps_pdf_and_invalidates_stale_inactive_zoom_tiles() {
    let (mut session, registry, font_id) = make_session_and_registry();
    let page0_v0 = rich_page(0, font_id, &registry, "Hello", Color::BLACK);
    let doc_v0 = DocumentScene::new(vec![page0_v0.clone()], registry.clone()).unwrap();
    session.initialize(&doc_v0, &registry).unwrap();
    let pdf_v0: Arc<[u8]> = Arc::from(session.full_bytes().to_vec());

    let mut renderer = IncrementalPdfRenderer::with_defaults();
    renderer.load_pdf(pdf_v0).unwrap();

    // Render all tiles at 1.0x (72 DPI).
    let keys_1x = renderer.page_surface(0).unwrap().all_tile_keys();
    renderer.render_tiles(&keys_1x).unwrap();

    // Switch to 1.5x (108 DPI) and render tiles there too.
    assert_eq!(renderer.set_scale(1.5).unwrap(), 1080);
    assert!((renderer.active_dpi() - 108.0).abs() < f32::EPSILON);
    let keys_15x = renderer.page_surface(0).unwrap().all_tile_keys();
    renderer.render_tiles(&keys_15x).unwrap();

    // Modify page 0 while 1.5x is active; inactive 1.0x tiles intersecting the dirty rect must also evict.
    let page0_v1 = rich_page(0, font_id, &registry, "ABBA", Color::rgb8(230, 26, 26));
    let doc_v1 = DocumentScene::new(vec![page0_v1.clone()], registry.clone()).unwrap();
    let dirty = compute_dirty_rects(&page0_v0, &page0_v1, DEFAULT_DIRTY_PADDING_PT).unwrap();
    let diff = diff_documents(&doc_v0, &doc_v1);
    session.apply_diff(&diff, &doc_v1, &registry).unwrap();
    let pdf_v1: Arc<[u8]> = Arc::from(session.full_bytes().to_vec());

    let invalidated = renderer.apply_invalidation(pdf_v1, &[(0, dirty)]).unwrap();
    assert!(
        invalidated.iter().any(|k| k.zoom_bucket == 720),
        "stale 1.0x tiles intersecting dirty rect must be evicted"
    );
    assert!(
        invalidated.iter().any(|k| k.zoom_bucket == 1080),
        "stale 1.5x tiles intersecting dirty rect must be evicted"
    );

    // Explicitly dropping inactive zoom buckets works.
    let evicted = renderer.evict_other_zoom_buckets();
    assert!(evicted.iter().all(|k| k.zoom_bucket != 1080));
}

#[test]
fn lru_eviction_order_and_zero_budget_behave_cleanly() {
    let make_tile = |page_index: u32, size_bytes: usize| {
        Arc::new(hlx_render::RgbaTile {
            key: TileKey {
                page_index,
                zoom_bucket: 720,
                tile_x: 0,
                tile_y: 0,
            },
            origin_x: 0,
            origin_y: 0,
            width: 1,
            height: 1,
            page_revision: 0,
            pixels: vec![0u8; size_bytes],
        })
    };

    let mut cache = TileCache::new(100);
    let t0 = make_tile(0, 40);
    let t1 = make_tile(1, 40);
    let t2 = make_tile(2, 40);
    let k0 = t0.key;
    let k1 = t1.key;
    let k2 = t2.key;

    cache.insert(t0);
    cache.insert(t1);
    // Touch t0 so t1 becomes LRU.
    assert!(cache.get(&k0).is_some());
    let evicted = cache.insert(t2);
    assert_eq!(evicted, vec![k1]);
    assert!(cache.contains(&k0));
    assert!(cache.contains(&k2));
    assert!(!cache.contains(&k1));
    assert_eq!(cache.memory_bytes(), 80);

    // Zero budget retains nothing.
    let mut zero = TileCache::new(0);
    zero.insert(make_tile(0, 16));
    assert!(zero.is_empty());
    assert_eq!(zero.memory_bytes(), 0);
}

#[test]
fn errors_are_typed_and_preserve_loaded_document_state() {
    let mut renderer = IncrementalPdfRenderer::with_defaults();
    assert!(matches!(
        renderer.render_page(0, 72.0),
        Err(RenderError::NoDocumentLoaded)
    ));
    assert!(matches!(
        RenderConfig {
            tile_size_px: 0,
            ..Default::default()
        }
        .validate(),
        Err(RenderError::InvalidTileSize { tile_size_px: 0 })
    ));
    assert!(matches!(
        dpi_to_zoom_bucket(0.0),
        Err(RenderError::InvalidDpi { .. })
    ));
    assert!(matches!(
        zoom_bucket_to_dpi(0),
        Err(RenderError::InvalidZoomBucket { zoom_bucket: 0 })
    ));
    assert_eq!(scale_to_zoom_bucket(2.0).unwrap(), 1440);

    let (mut session, registry, font_id) = make_session_and_registry();
    let doc = DocumentScene::new(
        vec![rich_page(0, font_id, &registry, "Hello", Color::BLACK)],
        registry.clone(),
    )
    .unwrap();
    session.initialize(&doc, &registry).unwrap();
    let pdf: Arc<[u8]> = Arc::from(session.full_bytes().to_vec());
    renderer.load_pdf(pdf).unwrap();

    // Corrupt PDF load fails without wiping the valid loaded PDF.
    assert!(matches!(
        renderer.load_pdf(Arc::from(b"not a pdf".to_vec())),
        Err(RenderError::PdfParseFailed { .. })
    ));
    assert_eq!(renderer.page_count(), 1);

    // Out-of-range tile and page errors.
    let surf = TiledPageSurface::new(0, Size::US_LETTER, 72.0, Rotation::Deg0, 256).unwrap();
    assert!(matches!(
        surf.tile_key(surf.tiles_x, 0),
        Err(RenderError::TileOutOfRange { .. })
    ));
    assert!(matches!(
        renderer.page_size_pt(5),
        Err(RenderError::PageOutOfRange {
            page_index: 5,
            page_count: 1
        })
    ));

    // Empty/out-of-bounds region returns an empty pixmap cleanly.
    let empty = renderer
        .render_page_region(0, Rect::new(900.0, 900.0, 50.0, 50.0).unwrap(), 72.0)
        .unwrap();
    assert!(empty.is_empty());
}
