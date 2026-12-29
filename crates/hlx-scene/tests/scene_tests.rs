#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::f64::consts::FRAC_PI_2;

use hlx_scene::{
    BlendMode, Color, Compositing, ContentHash, DocumentDiff, DocumentScene, FileId, FillRule,
    FillStyle, FontDescriptor, FontId, FontStyle, GlyphRun, GroupItem, ImageDescriptor,
    ImageFormat, ImageId, ImageItem, ItemId, LineCap, LineJoin, LinkAnnotation, LinkTarget,
    MAX_GROUP_DEPTH, PageScene, PathCmd, PathItem, Point, PositionedGlyph, Rect, ResourceRegistry,
    SceneError, SceneItem, SceneKind, Size, SpanId, StrokeStyle, StructTag, Transform2D,
    canonicalize_f64, compute_page_hash, compute_page_hashes, diff_documents, path_bounds,
    to_pdf_coords,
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
            intrinsic_size: Size::new(320.0, 200.0).unwrap(),
            content_hash: ContentHash::hash_bytes(b"figure1.png"),
        })
        .unwrap();
    (reg, font_id, image_id)
}

fn make_span(file: u32, node: u64) -> SpanId {
    SpanId::new(FileId::from_raw(file), node).unwrap()
}

fn make_glyph_run_item(
    id: u64,
    span: SpanId,
    font: FontId,
    text: &str,
    origin: Point,
    struct_tag: Option<StructTag>,
) -> SceneItem {
    let glyphs: Vec<PositionedGlyph> = text
        .chars()
        .enumerate()
        .map(|(i, ch)| PositionedGlyph {
            glyph_id: (i as u32) + 10,
            x_advance: 5.5,
            x_offset: 0.0,
            y_offset: 0.0,
            unicode_cluster: ch.to_string(),
        })
        .collect();
    let width = (glyphs.len() as f64) * 5.5;
    let bbox = Rect::new(origin.x, origin.y - 8.0, width, 10.0).unwrap();
    SceneItem::new(
        ItemId::from_raw(id),
        bbox,
        span,
        struct_tag,
        SceneKind::GlyphRun(GlyphRun {
            font,
            font_size_pt: 10.0,
            color: Color::BLACK,
            origin,
            glyphs,
        }),
    )
    .unwrap()
}

fn make_text_page(
    page_index: u32,
    font: FontId,
    resources: &ResourceRegistry,
    text: &str,
) -> PageScene {
    let item = make_glyph_run_item(
        100 + u64::from(page_index),
        make_span(1, 1 + u64::from(page_index)),
        font,
        text,
        Point::new(72.0, 72.0).unwrap(),
        Some(StructTag::Paragraph),
    );
    PageScene::new(page_index, Size::US_LETTER, vec![item], resources).unwrap()
}

fn build_complex_page(resources: &ResourceRegistry, font: FontId, image: ImageId) -> PageScene {
    let span = make_span(2, 42);
    let glyph_item = make_glyph_run_item(
        1,
        span,
        font,
        "Hello, λ!",
        Point::new(72.0, 100.0).unwrap(),
        Some(StructTag::Heading(1)),
    );
    let formula_item = make_glyph_run_item(
        2,
        make_span(2, 43),
        font,
        "E=mc²",
        Point::new(72.0, 130.0).unwrap(),
        Some(StructTag::Formula {
            alt_latex: "E = mc^2".to_owned(),
        }),
    );
    let path_item = SceneItem::new(
        ItemId::from_raw(3),
        Rect::new(72.0, 150.0, 200.0, 40.0).unwrap(),
        make_span(2, 44),
        Some(StructTag::Table),
        SceneKind::Path(PathItem {
            commands: vec![
                PathCmd::MoveTo(Point::new(72.0, 150.0).unwrap()),
                PathCmd::LineTo(Point::new(272.0, 150.0).unwrap()),
                PathCmd::CubicTo {
                    ctrl1: Point::new(272.0, 170.0).unwrap(),
                    ctrl2: Point::new(250.0, 190.0).unwrap(),
                    to: Point::new(220.0, 190.0).unwrap(),
                },
                PathCmd::Close,
            ],
            fill: Some(FillStyle {
                color: Color::cmyk(0.1, 0.2, 0.3, 0.0).unwrap(),
                rule: FillRule::EvenOdd,
            }),
            stroke: Some(StrokeStyle {
                color: Color::gray(0.25).unwrap(),
                width: 1.25,
                line_cap: LineCap::Round,
                line_join: LineJoin::Bevel,
                miter_limit: 4.0,
                dash_array: vec![3.0, 2.0],
                dash_phase: 0.5,
            }),
        }),
    )
    .unwrap();
    let image_item = SceneItem::new(
        ItemId::from_raw(4),
        Rect::new(72.0, 210.0, 160.0, 100.0).unwrap(),
        make_span(2, 45),
        Some(StructTag::Figure {
            alt_text: "Sample diagram".to_owned(),
        }),
        SceneKind::Image(ImageItem {
            image_id: image,
            dest_rect: Rect::new(0.0, 0.0, 160.0, 100.0).unwrap(),
            transform: Transform2D::translate(72.0, 210.0).unwrap(),
        }),
    )
    .unwrap();
    let link_internal = SceneItem::new(
        ItemId::from_raw(5),
        Rect::new(72.0, 320.0, 100.0, 14.0).unwrap(),
        make_span(2, 46),
        Some(StructTag::List),
        SceneKind::LinkAnnotation(LinkAnnotation {
            rect: Rect::new(72.0, 320.0, 100.0, 14.0).unwrap(),
            target: LinkTarget::InternalPage {
                page: 3,
                y_pt: 144.0,
            },
            border: None,
        }),
    )
    .unwrap();
    let link_named = SceneItem::new(
        ItemId::from_raw(6),
        Rect::new(72.0, 340.0, 100.0, 14.0).unwrap(),
        make_span(2, 47),
        Some(StructTag::ListItem),
        SceneKind::LinkAnnotation(LinkAnnotation {
            rect: Rect::new(72.0, 340.0, 100.0, 14.0).unwrap(),
            target: LinkTarget::NamedDest("sec:intro".to_owned()),
            border: None,
        }),
    )
    .unwrap();
    let link_external = SceneItem::new(
        ItemId::from_raw(7),
        Rect::new(72.0, 360.0, 120.0, 14.0).unwrap(),
        make_span(2, 48),
        Some(StructTag::Artifact),
        SceneKind::LinkAnnotation(LinkAnnotation {
            rect: Rect::new(72.0, 360.0, 120.0, 14.0).unwrap(),
            target: LinkTarget::ExternalUri("https://example.org/spec".to_owned()),
            border: None,
        }),
    )
    .unwrap();

    let inner_child = make_glyph_run_item(
        8,
        make_span(2, 49),
        font,
        "Group",
        Point::new(10.0, 20.0).unwrap(),
        Some(StructTag::Paragraph),
    );
    let inner_group = SceneItem::group(
        ItemId::from_raw(9),
        make_span(2, 50),
        None,
        GroupItem {
            transform: Transform2D::scale(1.5, 1.5).unwrap(),
            clip: Some(vec![
                PathCmd::MoveTo(Point::new(0.0, 0.0).unwrap()),
                PathCmd::LineTo(Point::new(100.0, 0.0).unwrap()),
                PathCmd::LineTo(Point::new(100.0, 50.0).unwrap()),
                PathCmd::LineTo(Point::new(0.0, 50.0).unwrap()),
                PathCmd::Close,
            ]),
            clip_rule: hlx_scene::FillRule::NonZero,
            opacity: 0.75,
            compositing: Default::default(),
            children: vec![inner_child],
        },
    )
    .unwrap();
    let outer_group = SceneItem::group(
        ItemId::from_raw(10),
        make_span(2, 51),
        Some(StructTag::Figure {
            alt_text: "Nested group".to_owned(),
        }),
        GroupItem {
            transform: Transform2D::translate(50.0, 400.0).unwrap(),
            clip: None,
            clip_rule: hlx_scene::FillRule::NonZero,
            opacity: 0.9,
            compositing: Default::default(),
            children: vec![inner_group],
        },
    )
    .unwrap();

    PageScene::new(
        0,
        Size::A4,
        vec![
            glyph_item,
            formula_item,
            path_item,
            image_item,
            link_internal,
            link_named,
            link_external,
            outer_group,
        ],
        resources,
    )
    .unwrap()
}

// ---------------------------------------------------------------------------
// 1. Hash stability, float canonicalization, and geometry validation
// ---------------------------------------------------------------------------

#[test]
fn hash_stability_neg_zero_and_subquantum_jitter() {
    let (resources, font, image) = sample_resources();

    let build_with = |z: f64, z32: f32, jitter: f64| -> PageScene {
        let span = make_span(1, 1);
        let glyph = SceneItem::new(
            ItemId::from_raw(1),
            Rect::new(z + jitter, z + jitter, 10.0, 10.0).unwrap(),
            span,
            Some(StructTag::Paragraph),
            SceneKind::GlyphRun(GlyphRun {
                font,
                font_size_pt: 12.0,
                color: Color::cmyk(z32, 0.5, z32, 1.0).unwrap(),
                origin: Point::new(z + jitter, 12.0 + jitter).unwrap(),
                glyphs: vec![PositionedGlyph {
                    glyph_id: 42,
                    x_advance: 6.0,
                    x_offset: z32,
                    y_offset: z32,
                    unicode_cluster: "A".to_owned(),
                }],
            }),
        )
        .unwrap();
        let path = SceneItem::new(
            ItemId::from_raw(2),
            Rect::new(z, z, 20.0, 10.0).unwrap(),
            span,
            None,
            SceneKind::Path(PathItem {
                commands: vec![
                    PathCmd::MoveTo(Point::new(z + jitter, z).unwrap()),
                    PathCmd::LineTo(Point::new(20.0 + jitter, 10.0 + jitter).unwrap()),
                ],
                fill: Some(FillStyle {
                    color: Color::gray(z32).unwrap(),
                    rule: FillRule::NonZero,
                }),
                stroke: Some(StrokeStyle {
                    color: Color::BLACK,
                    width: 1.0 + jitter,
                    line_cap: LineCap::Butt,
                    line_join: LineJoin::Miter,
                    miter_limit: 4.0,
                    dash_array: vec![z + jitter, 2.0],
                    dash_phase: z + jitter,
                }),
            }),
        )
        .unwrap();
        let img = SceneItem::new(
            ItemId::from_raw(3),
            Rect::new(z, z, 40.0, 30.0).unwrap(),
            span,
            None,
            SceneKind::Image(ImageItem {
                image_id: image,
                dest_rect: Rect::new(z + jitter, z, 40.0, 30.0).unwrap(),
                transform: Transform2D::from_components(1.0, z, z, 1.0, z + jitter, z).unwrap(),
            }),
        )
        .unwrap();
        let link = SceneItem::new(
            ItemId::from_raw(4),
            Rect::new(z, z, 10.0, 10.0).unwrap(),
            span,
            None,
            SceneKind::LinkAnnotation(LinkAnnotation {
                rect: Rect::new(z + jitter, z, 10.0, 10.0).unwrap(),
                target: LinkTarget::InternalPage {
                    page: 0,
                    y_pt: z + jitter,
                },
                border: None,
            }),
        )
        .unwrap();
        let group = SceneItem::group(
            ItemId::from_raw(5),
            span,
            None,
            GroupItem {
                transform: Transform2D::from_components(1.0, z, z, 1.0, z, z + jitter).unwrap(),
                clip: Some(vec![
                    PathCmd::MoveTo(Point::new(z, z).unwrap()),
                    PathCmd::LineTo(Point::new(50.0, 50.0).unwrap()),
                ]),
                clip_rule: hlx_scene::FillRule::NonZero,
                opacity: 1.0,
                compositing: Default::default(),
                children: vec![glyph, path, img, link],
            },
        )
        .unwrap();
        PageScene::new(
            0,
            Size::new(612.0 + jitter, 792.0).unwrap(),
            vec![group],
            &resources,
        )
        .unwrap()
    };

    let pos = build_with(0.0, 0.0, 0.0);
    let neg = build_with(-0.0, -0.0, 0.0);
    let jittered = build_with(-0.0, -0.0, 1e-12);

    assert_eq!(pos.visual_hash, neg.visual_hash);
    assert_eq!(pos.pdf_hash, neg.pdf_hash);
    assert_eq!(pos.visual_hash, jittered.visual_hash);
    assert_eq!(pos.pdf_hash, jittered.pdf_hash);
    assert_eq!(compute_page_hash(&pos, &resources).unwrap(), pos.pdf_hash);
    assert_eq!(canonicalize_f64(-0.0).unwrap().to_bits(), 0.0f64.to_bits());
}

#[test]
fn invalid_geometry_and_metadata_are_rejected() {
    let (resources, font, image) = sample_resources();
    assert!(matches!(
        canonicalize_f64(f64::NAN),
        Err(SceneError::InvalidGeometry { .. })
    ));
    assert!(matches!(
        Point::new(f64::INFINITY, 0.0),
        Err(SceneError::InvalidGeometry { .. })
    ));
    assert!(matches!(
        Point::new(0.0, f64::NEG_INFINITY),
        Err(SceneError::InvalidGeometry { .. })
    ));
    assert!(matches!(
        Size::new(-1.0, 10.0),
        Err(SceneError::InvalidGeometry { .. })
    ));
    assert!(matches!(
        Size::new(f64::NAN, 10.0),
        Err(SceneError::InvalidGeometry { .. })
    ));
    assert!(matches!(
        Rect::new(0.0, 0.0, -5.0, 10.0),
        Err(SceneError::InvalidGeometry { .. })
    ));
    assert!(matches!(
        Rect::new(1e308, 0.0, 1e308, 10.0),
        Err(SceneError::InvalidGeometry { .. })
    ));
    assert!(matches!(
        Rect::ZERO.inflate(f64::NAN),
        Err(SceneError::InvalidGeometry { .. })
    ));
    assert!(matches!(
        Transform2D::from_components(1.0, 0.0, 0.0, 1.0, f64::INFINITY, 0.0),
        Err(SceneError::InvalidGeometry { .. })
    ));
    assert!(matches!(
        Transform2D::rotate(f64::NAN),
        Err(SceneError::InvalidGeometry { .. })
    ));
    assert!(matches!(
        Color::cmyk(1.1, 0.0, 0.0, 0.0),
        Err(SceneError::InvalidGeometry { .. })
    ));
    assert!(matches!(
        Color::cmyk(f32::NAN, 0.0, 0.0, 0.0),
        Err(SceneError::InvalidGeometry { .. })
    ));
    assert!(matches!(
        Color::gray(-0.1),
        Err(SceneError::InvalidGeometry { .. })
    ));
    assert!(matches!(
        StrokeStyle::solid(Color::BLACK, -1.0),
        Err(SceneError::InvalidGeometry { .. })
    ));
    assert!(matches!(
        StrokeStyle {
            color: Color::BLACK,
            width: 1.0,
            line_cap: LineCap::Butt,
            line_join: LineJoin::Miter,
            miter_limit: 0.5,
            dash_array: vec![],
            dash_phase: 0.0,
        }
        .validate(),
        Err(SceneError::InvalidGeometry { .. })
    ));
    assert!(matches!(
        StrokeStyle {
            color: Color::BLACK,
            width: 1.0,
            line_cap: LineCap::Butt,
            line_join: LineJoin::Miter,
            miter_limit: 4.0,
            dash_array: vec![1.0, f64::INFINITY],
            dash_phase: 0.0,
        }
        .validate(),
        Err(SceneError::InvalidGeometry { .. })
    ));
    assert!(matches!(
        LinkTarget::InternalPage {
            page: 0,
            y_pt: -1.0,
        }
        .validate(),
        Err(SceneError::InvalidGeometry { .. })
    ));
    assert!(matches!(
        LinkTarget::InternalPage {
            page: 0,
            y_pt: f64::NAN,
        }
        .validate(),
        Err(SceneError::InvalidGeometry { .. })
    ));
    assert!(matches!(
        StructTag::Heading(0).validate(),
        Err(SceneError::InvalidMetadata { .. })
    ));

    // Unknown resources rejected by PageScene::new.
    let bad_font_item = make_glyph_run_item(
        1,
        SpanId::DETACHED,
        FontId::from_raw(999),
        "x",
        Point::new(10.0, 20.0).unwrap(),
        None,
    );
    assert!(matches!(
        PageScene::new(0, Size::US_LETTER, vec![bad_font_item], &resources),
        Err(SceneError::UnknownFont { .. })
    ));

    let bad_image_item = SceneItem::new(
        ItemId::from_raw(1),
        Rect::new(0.0, 0.0, 10.0, 10.0).unwrap(),
        SpanId::DETACHED,
        None,
        SceneKind::Image(ImageItem {
            image_id: ImageId::from_raw(999),
            dest_rect: Rect::new(0.0, 0.0, 10.0, 10.0).unwrap(),
            transform: Transform2D::IDENTITY,
        }),
    )
    .unwrap();
    assert!(matches!(
        PageScene::new(0, Size::US_LETTER, vec![bad_image_item], &resources),
        Err(SceneError::UnknownImage { .. })
    ));

    // Group opacity out of bounds and bad font_size_pt.
    let bad_group = SceneItem::group(
        ItemId::from_raw(1),
        SpanId::DETACHED,
        None,
        GroupItem {
            transform: Transform2D::IDENTITY,
            clip: None,
            clip_rule: hlx_scene::FillRule::NonZero,
            opacity: 1.5,
            compositing: Default::default(),
            children: vec![],
        },
    );
    assert!(matches!(bad_group, Err(SceneError::InvalidGeometry { .. })));

    let bad_glyph_size = SceneItem::new(
        ItemId::from_raw(1),
        Rect::ZERO,
        SpanId::DETACHED,
        None,
        SceneKind::GlyphRun(GlyphRun {
            font,
            font_size_pt: 0.0,
            color: Color::BLACK,
            origin: Point::ZERO,
            glyphs: vec![],
        }),
    );
    assert!(matches!(
        bad_glyph_size,
        Err(SceneError::InvalidGeometry { .. })
    ));

    // Group bbox must enclose children.
    let child = SceneItem::new(
        ItemId::from_raw(2),
        Rect::new(10.0, 20.0, 30.0, 40.0).unwrap(),
        SpanId::DETACHED,
        None,
        SceneKind::Image(ImageItem {
            image_id: image,
            dest_rect: Rect::new(10.0, 20.0, 30.0, 40.0).unwrap(),
            transform: Transform2D::IDENTITY,
        }),
    )
    .unwrap();
    let too_small_group = SceneItem::new(
        ItemId::from_raw(3),
        Rect::new(0.0, 0.0, 10.0, 10.0).unwrap(),
        SpanId::DETACHED,
        None,
        SceneKind::Group(GroupItem {
            transform: Transform2D::IDENTITY,
            clip: None,
            clip_rule: hlx_scene::FillRule::NonZero,
            opacity: 1.0,
            compositing: Default::default(),
            children: vec![child],
        }),
    );
    assert!(matches!(
        too_small_group,
        Err(SceneError::InvalidGeometry { .. })
    ));

    // Deeply nested group rejected.
    let mut nested = SceneItem::group(
        ItemId::from_raw(1),
        SpanId::DETACHED,
        None,
        GroupItem {
            transform: Transform2D::IDENTITY,
            clip: None,
            clip_rule: hlx_scene::FillRule::NonZero,
            opacity: 1.0,
            compositing: Default::default(),
            children: vec![],
        },
    )
    .unwrap();
    for i in 0..=MAX_GROUP_DEPTH {
        nested = SceneItem {
            id: ItemId::from_raw((i + 2) as u64),
            bbox: Rect::ZERO,
            span: SpanId::DETACHED,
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
    assert!(matches!(
        nested.validate(None),
        Err(SceneError::NestingTooDeep { .. })
    ));

    // Resource descriptor validation.
    let mut reg = ResourceRegistry::new();
    assert!(matches!(
        reg.register_font(FontDescriptor {
            family_name: "Bad".to_owned(),
            postscript_name: "Bad".to_owned(),
            style: FontStyle::Normal,
            weight: 400,
            content_hash: ContentHash::hash_bytes(b"bad"),
            units_per_em: 0,
        }),
        Err(SceneError::InvalidMetadata { .. })
    ));
    assert!(matches!(
        reg.register_font(FontDescriptor {
            family_name: "Bad".to_owned(),
            postscript_name: "Bad".to_owned(),
            style: FontStyle::Normal,
            weight: 0,
            content_hash: ContentHash::hash_bytes(b"bad"),
            units_per_em: 1000,
        }),
        Err(SceneError::InvalidMetadata { .. })
    ));
}

#[test]
fn geometry_primitives_and_pdf_coord_conversion() {
    let h = 792.0;
    let p = Point::new(72.0, 100.0).unwrap();
    assert_eq!(
        to_pdf_coords(p, h).unwrap(),
        Point::new(72.0, 692.0).unwrap()
    );

    let r1 = Rect::new(10.0, 20.0, 100.0, 50.0).unwrap();
    let r2 = Rect::new(60.0, 40.0, 100.0, 60.0).unwrap();
    assert!(r1.intersects(&r2));
    assert_eq!(r1.union(&r2), Rect::new(10.0, 20.0, 150.0, 80.0).unwrap());
    assert_eq!(
        r1.intersection(&r2),
        Some(Rect::new(60.0, 40.0, 50.0, 30.0).unwrap())
    );
    assert!(r1.contains(Point::new(10.0, 20.0).unwrap()));
    assert!(!r1.contains(Point::new(111.0, 20.0).unwrap()));
    assert!(r1.union(&r2).contains_rect(&r1));
    assert_eq!(
        r1.inflate(5.0).unwrap(),
        Rect::new(5.0, 15.0, 110.0, 60.0).unwrap()
    );
    assert_eq!(
        r1.inflate(-100.0).unwrap(),
        Rect::new(60.0, 45.0, 0.0, 0.0).unwrap()
    );
    assert_eq!(
        r1.to_pdf_coords(h).unwrap(),
        Rect::new(10.0, 722.0, 100.0, 50.0).unwrap()
    );
    assert_eq!(r1.to_pdf_bbox(h).unwrap(), [10.0, 722.0, 110.0, 772.0]);

    // Transform2D composition and PDF conjugation identity: T_pdf(P_pdf) == (T(P))_pdf.
    let t = Transform2D::translate(30.0, 50.0)
        .unwrap()
        .multiply(&Transform2D::rotate(FRAC_PI_2).unwrap())
        .multiply(&Transform2D::scale(2.0, 3.0).unwrap());
    let t_pdf = t.to_pdf_coords(h).unwrap();
    let lhs = t_pdf.transform_point(p.to_pdf_coords(h).unwrap());
    let rhs = t.transform_point(p).to_pdf_coords(h).unwrap();
    assert!((lhs.x - rhs.x).abs() < 1e-9);
    assert!((lhs.y - rhs.y).abs() < 1e-9);

    // Cubic Bezier extrema in path_bounds exceed endpoints.
    let bounds = path_bounds(&[
        PathCmd::MoveTo(Point::new(0.0, 0.0).unwrap()),
        PathCmd::CubicTo {
            ctrl1: Point::new(0.0, 100.0).unwrap(),
            ctrl2: Point::new(100.0, 100.0).unwrap(),
            to: Point::new(100.0, 0.0).unwrap(),
        },
    ])
    .unwrap()
    .unwrap();
    assert!((bounds.min_x() - 0.0).abs() < 1e-9);
    assert!((bounds.max_x() - 100.0).abs() < 1e-9);
    assert!((bounds.min_y() - 0.0).abs() < 1e-9);
    assert!((bounds.max_y() - 75.0).abs() < 1e-9);

    // Group bbox respects clip and transform.
    let child = SceneItem::new(
        ItemId::from_raw(1),
        Rect::new(0.0, 0.0, 100.0, 100.0).unwrap(),
        SpanId::DETACHED,
        None,
        SceneKind::Path(PathItem {
            commands: vec![
                PathCmd::MoveTo(Point::new(0.0, 0.0).unwrap()),
                PathCmd::LineTo(Point::new(100.0, 100.0).unwrap()),
            ],
            fill: None,
            stroke: None,
        }),
    )
    .unwrap();
    let clipped = GroupItem {
        transform: Transform2D::translate(10.0, 20.0).unwrap(),
        clip: Some(vec![
            PathCmd::MoveTo(Point::new(20.0, 30.0).unwrap()),
            PathCmd::LineTo(Point::new(60.0, 70.0).unwrap()),
        ]),
        clip_rule: hlx_scene::FillRule::NonZero,
        opacity: 1.0,
        compositing: Default::default(),
        children: vec![child],
    };
    assert_eq!(
        clipped.compute_bbox().unwrap(),
        Rect::new(30.0, 50.0, 40.0, 40.0).unwrap()
    );

    // Completely clipped-out child yields Rect::ZERO.
    let disjoint_child = SceneItem::new(
        ItemId::from_raw(2),
        Rect::new(200.0, 200.0, 10.0, 10.0).unwrap(),
        SpanId::DETACHED,
        None,
        SceneKind::Path(PathItem {
            commands: vec![],
            fill: None,
            stroke: None,
        }),
    )
    .unwrap();
    let clipped_out = GroupItem {
        transform: Transform2D::IDENTITY,
        clip: Some(vec![
            PathCmd::MoveTo(Point::new(0.0, 0.0).unwrap()),
            PathCmd::LineTo(Point::new(10.0, 10.0).unwrap()),
        ]),
        clip_rule: hlx_scene::FillRule::NonZero,
        opacity: 1.0,
        compositing: Default::default(),
        children: vec![disjoint_child],
    };
    assert_eq!(clipped_out.compute_bbox().unwrap(), Rect::ZERO);
}

#[test]
fn resource_registry_deduplicates_fonts_and_images() {
    let mut reg = ResourceRegistry::new();
    let font_desc = FontDescriptor {
        family_name: "Inter".to_owned(),
        postscript_name: "Inter-Regular".to_owned(),
        style: FontStyle::Normal,
        weight: 400,
        content_hash: ContentHash::hash_bytes(b"inter-regular"),
        units_per_em: 2048,
    };
    let f0 = reg.register_font(font_desc.clone()).unwrap();
    let f0_dup = reg.register_font(font_desc).unwrap();
    assert_eq!(f0, f0_dup);
    assert_eq!(reg.font_count(), 1);

    let img_desc = ImageDescriptor {
        format: ImageFormat::Svg,
        intrinsic_size: Size::new(120.0, 80.0).unwrap(),
        content_hash: ContentHash::hash_bytes(b"<svg/>"),
    };
    let i0 = reg.register_image(img_desc.clone()).unwrap();
    let i0_dup = reg.register_image(img_desc).unwrap();
    assert_eq!(i0, i0_dup);
    assert_eq!(reg.image_count(), 1);
}

// ---------------------------------------------------------------------------
// 2. Diff precision test (50-page document, modify 1 GlyphRun on page 25)
// ---------------------------------------------------------------------------

#[test]
fn diff_precision_single_page_modification_in_50_pages() {
    let (resources, font, _) = sample_resources();
    let old_pages: Vec<PageScene> = (0..50)
        .map(|i| make_text_page(i, font, &resources, &format!("Page {i} content")))
        .collect();
    let mut new_pages = old_pages.clone();
    new_pages[25] = make_text_page(25, font, &resources, "Page 25 EDITED content");

    let old_doc = DocumentScene::new(old_pages, resources.clone()).unwrap();
    let new_doc = DocumentScene::new(new_pages, resources).unwrap();

    let diff = diff_documents(&old_doc, &new_doc);
    assert_eq!(diff.unchanged_pages.len(), 49);
    assert_eq!(diff.modified_pages.len(), 1);
    assert!(diff.inserted_pages.is_empty());
    assert!(diff.removed_pages.is_empty());
    assert!(diff.new_fonts.is_empty());
    assert!(diff.new_images.is_empty());

    let m = &diff.modified_pages[0];
    assert_eq!(m.page_index, 25);
    assert_eq!(m.old_page_index, 25);
    assert!(m.visual_changed);
    assert!(m.pdf_changed);
    assert_eq!(m.moved_items.len(), 1);
    assert_eq!(m.moved_items[0].id, ItemId::from_raw(125));
    assert!(diff.has_visual_changes());
    assert!(diff.has_pdf_changes());
}

#[test]
fn diff_detects_added_removed_modified_items_and_new_resources() {
    let (old_resources, font0, _img0) = sample_resources();
    let span = make_span(1, 1);

    let item_stay = make_glyph_run_item(
        1,
        span,
        font0,
        "stay",
        Point::new(10.0, 20.0).unwrap(),
        Some(StructTag::Paragraph),
    );
    let item_remove = make_glyph_run_item(
        2,
        span,
        font0,
        "gone",
        Point::new(10.0, 40.0).unwrap(),
        Some(StructTag::Paragraph),
    );
    let item_modify = make_glyph_run_item(
        3,
        span,
        font0,
        "aaaa",
        Point::new(10.0, 60.0).unwrap(),
        Some(StructTag::Paragraph),
    );
    let old_page = PageScene::new(
        0,
        Size::US_LETTER,
        vec![item_stay.clone(), item_remove, item_modify],
        &old_resources,
    )
    .unwrap();
    let old_doc = DocumentScene::new(vec![old_page], old_resources.clone()).unwrap();

    let mut new_resources = old_resources;
    let font1 = new_resources
        .register_font(FontDescriptor {
            family_name: "DejaVu Sans".to_owned(),
            postscript_name: "DejaVuSans".to_owned(),
            style: FontStyle::Normal,
            weight: 400,
            content_hash: ContentHash::hash_bytes(b"dejavusans.ttf"),
            units_per_em: 2048,
        })
        .unwrap();
    let img1 = new_resources
        .register_image(ImageDescriptor {
            format: ImageFormat::Jpeg,
            intrinsic_size: Size::new(50.0, 50.0).unwrap(),
            content_hash: ContentHash::hash_bytes(b"photo.jpg"),
        })
        .unwrap();

    let item_modify_new = make_glyph_run_item(
        3,
        span,
        font1,
        "bbbb",
        Point::new(10.0, 60.0).unwrap(),
        Some(StructTag::Paragraph),
    );
    let item_add = SceneItem::new(
        ItemId::from_raw(4),
        Rect::new(10.0, 80.0, 50.0, 50.0).unwrap(),
        span,
        None,
        SceneKind::Image(ImageItem {
            image_id: img1,
            dest_rect: Rect::new(10.0, 80.0, 50.0, 50.0).unwrap(),
            transform: Transform2D::IDENTITY,
        }),
    )
    .unwrap();
    let new_page = PageScene::new(
        0,
        Size::US_LETTER,
        vec![item_stay, item_modify_new, item_add],
        &new_resources,
    )
    .unwrap();
    let new_doc = DocumentScene::new(vec![new_page], new_resources).unwrap();

    let diff = diff_documents(&old_doc, &new_doc);
    assert_eq!(diff.modified_pages.len(), 1);
    let m = &diff.modified_pages[0];
    assert_eq!(m.added_items, vec![ItemId::from_raw(4)]);
    assert_eq!(m.removed_items, vec![ItemId::from_raw(2)]);
    assert_eq!(m.modified_items, vec![ItemId::from_raw(3)]);
    assert!(m.moved_items.is_empty());
    assert_eq!(diff.new_fonts, vec![font1]);
    assert_eq!(diff.new_images, vec![img1]);
}

// ---------------------------------------------------------------------------
// 3. Structural shift test (insert, remove, and combined edit)
// ---------------------------------------------------------------------------

#[test]
fn structural_shift_insert_remove_and_combined() {
    let (resources, font, _) = sample_resources();
    let base_pages: Vec<PageScene> = (0..20)
        .map(|i| make_text_page(i, font, &resources, &format!("Chapter page {i}")))
        .collect();
    let base_doc = DocumentScene::new(base_pages.clone(), resources.clone()).unwrap();

    // Insert a page at index 10.
    let mut inserted_pages = base_pages.clone();
    inserted_pages.insert(
        10,
        make_text_page(10, font, &resources, "Brand new inserted page"),
    );
    for (idx, page) in inserted_pages.iter_mut().enumerate() {
        page.page_index = idx as u32;
    }
    let inserted_doc = DocumentScene::new(inserted_pages, resources.clone()).unwrap();
    let ins_diff = diff_documents(&base_doc, &inserted_doc);
    assert_eq!(ins_diff.inserted_pages, vec![10]);
    assert!(ins_diff.removed_pages.is_empty());
    assert!(ins_diff.modified_pages.is_empty());
    assert_eq!(ins_diff.unchanged_pages.len(), 20);
    let expected_unchanged: Vec<u32> = (0..10).chain(11..21).collect();
    assert_eq!(ins_diff.unchanged_pages, expected_unchanged);

    // Remove page at index 10.
    let mut removed_pages = base_pages.clone();
    removed_pages.remove(10);
    for (idx, page) in removed_pages.iter_mut().enumerate() {
        page.page_index = idx as u32;
    }
    let removed_doc = DocumentScene::new(removed_pages, resources.clone()).unwrap();
    let rem_diff = diff_documents(&base_doc, &removed_doc);
    assert_eq!(rem_diff.removed_pages, vec![10]);
    assert!(rem_diff.inserted_pages.is_empty());
    assert!(rem_diff.modified_pages.is_empty());
    let expected_rem_unchanged: Vec<u32> = (0..19).collect();
    assert_eq!(rem_diff.unchanged_pages, expected_rem_unchanged);

    // Combined: insert at index 5 AND edit old page 10 (now at index 11).
    let mut combo_pages = base_pages;
    combo_pages.insert(5, make_text_page(5, font, &resources, "Inserted at 5"));
    combo_pages[11] = make_text_page(11, font, &resources, "Chapter page 10 MODIFIED");
    for (idx, page) in combo_pages.iter_mut().enumerate() {
        page.page_index = idx as u32;
    }
    let combo_doc = DocumentScene::new(combo_pages, resources).unwrap();
    let combo_diff = diff_documents(&base_doc, &combo_doc);
    assert_eq!(combo_diff.inserted_pages, vec![5]);
    assert!(combo_diff.removed_pages.is_empty());
    assert_eq!(combo_diff.modified_pages.len(), 1);
    assert_eq!(combo_diff.modified_pages[0].page_index, 11);
    assert_eq!(combo_diff.modified_pages[0].old_page_index, 10);
    assert_eq!(combo_diff.unchanged_pages.len(), 19);
}

#[test]
fn document_scene_rejects_non_contiguous_page_indices() {
    let (resources, font, _) = sample_resources();
    let p0 = make_text_page(0, font, &resources, "p0");
    let p2 = make_text_page(2, font, &resources, "p2");
    assert!(matches!(
        DocumentScene::new(vec![p0, p2], resources),
        Err(SceneError::InvalidPageOrder {
            expected: 1,
            found: 2,
        })
    ));
}

// ---------------------------------------------------------------------------
// 4. Visual vs. PDF hash separation test
// ---------------------------------------------------------------------------

#[test]
fn visual_and_pdf_hash_separation() {
    let (resources, font, _) = sample_resources();
    let base_item = make_glyph_run_item(
        1,
        make_span(1, 1),
        font,
        "Hello",
        Point::new(72.0, 72.0).unwrap(),
        Some(StructTag::Paragraph),
    );
    let base_page =
        PageScene::new(0, Size::US_LETTER, vec![base_item.clone()], &resources).unwrap();

    // Change only StructTag.
    let mut heading_item = base_item.clone();
    heading_item.struct_tag = Some(StructTag::Heading(1));
    let heading_page = PageScene::new(0, Size::US_LETTER, vec![heading_item], &resources).unwrap();
    assert_eq!(base_page.visual_hash, heading_page.visual_hash);
    assert_ne!(base_page.pdf_hash, heading_page.pdf_hash);

    let diff = diff_documents(
        &DocumentScene::new(vec![base_page.clone()], resources.clone()).unwrap(),
        &DocumentScene::new(vec![heading_page], resources.clone()).unwrap(),
    );
    assert_eq!(diff.modified_pages.len(), 1);
    assert!(!diff.modified_pages[0].visual_changed);
    assert!(diff.modified_pages[0].pdf_changed);
    assert!(!diff.has_visual_changes());
    assert!(diff.has_pdf_changes());

    // Add a top-level LinkAnnotation.
    let link_item = SceneItem::new(
        ItemId::from_raw(2),
        Rect::new(72.0, 64.0, 40.0, 12.0).unwrap(),
        make_span(1, 2),
        None,
        SceneKind::LinkAnnotation(LinkAnnotation {
            rect: Rect::new(72.0, 64.0, 40.0, 12.0).unwrap(),
            target: LinkTarget::ExternalUri("https://hotlatex.dev".to_owned()),
            border: None,
        }),
    )
    .unwrap();
    let linked_page = PageScene::new(
        0,
        Size::US_LETTER,
        vec![base_item.clone(), link_item.clone()],
        &resources,
    )
    .unwrap();
    assert_eq!(base_page.visual_hash, linked_page.visual_hash);
    assert_ne!(base_page.pdf_hash, linked_page.pdf_hash);

    // Add a LinkAnnotation inside a Group.
    let link_group = SceneItem::group(
        ItemId::from_raw(3),
        SpanId::DETACHED,
        None,
        GroupItem {
            transform: Transform2D::IDENTITY,
            clip: None,
            clip_rule: hlx_scene::FillRule::NonZero,
            opacity: 1.0,
            compositing: Default::default(),
            children: vec![link_item],
        },
    )
    .unwrap();
    let group_linked_page = PageScene::new(
        0,
        Size::US_LETTER,
        vec![base_item.clone(), link_group],
        &resources,
    )
    .unwrap();
    assert_eq!(base_page.visual_hash, group_linked_page.visual_hash);
    assert_ne!(base_page.pdf_hash, group_linked_page.pdf_hash);

    // Mutate only unicode_cluster.
    let mut unicode_item = base_item;
    if let SceneKind::GlyphRun(ref mut run) = unicode_item.kind {
        run.glyphs[0].unicode_cluster = "Ĥ".to_owned();
    }
    let unicode_page = PageScene::new(0, Size::US_LETTER, vec![unicode_item], &resources).unwrap();
    assert_eq!(base_page.visual_hash, unicode_page.visual_hash);
    assert_ne!(base_page.pdf_hash, unicode_page.pdf_hash);

    // Mutate font ContentHash under the same FontId: both hashes change & FontId listed in new_fonts.
    let mut updated_resources = resources.clone();
    let mut font_res = updated_resources.font(font).unwrap().clone();
    font_res.content_hash = ContentHash::hash_bytes(b"lmroman10-regular-v2.otf");
    updated_resources.insert_font(font_res).unwrap();
    let updated_hashes = compute_page_hashes(&base_page, &updated_resources).unwrap();
    assert_ne!(base_page.visual_hash, updated_hashes.visual_hash);
    assert_ne!(base_page.pdf_hash, updated_hashes.pdf_hash);

    let mut updated_page = base_page.clone();
    updated_page.recompute_hashes(&updated_resources).unwrap();
    let font_diff = diff_documents(
        &DocumentScene::new(vec![base_page], resources).unwrap(),
        &DocumentScene::new(vec![updated_page], updated_resources).unwrap(),
    );
    assert_eq!(font_diff.new_fonts, vec![font]);
    assert!(font_diff.has_visual_changes());
}

// ---------------------------------------------------------------------------
// 5. Serde round-trip test (self-contained binary tagged serializer/deserializer)
// ---------------------------------------------------------------------------

#[test]
fn serde_round_trip_complex_page_document_and_diff() {
    let (resources, font, image) = sample_resources();
    let page = build_complex_page(&resources, font, image);
    let doc = DocumentScene::new(vec![page.clone()], resources.clone()).unwrap();

    let mut modified_page = page.clone();
    modified_page.items.remove(0);
    modified_page.recompute_hashes(&resources).unwrap();
    let modified_doc = DocumentScene::new(vec![modified_page], resources).unwrap();
    let diff = diff_documents(&doc, &modified_doc);

    let page_bytes = test_serde::to_vec(&page).unwrap();
    let page_back: PageScene = test_serde::from_slice(&page_bytes).unwrap();
    assert_eq!(page, page_back);

    let doc_bytes = test_serde::to_vec(&doc).unwrap();
    let doc_back: DocumentScene = test_serde::from_slice(&doc_bytes).unwrap();
    assert_eq!(doc, doc_back);

    let diff_bytes = test_serde::to_vec(&diff).unwrap();
    let diff_back: DocumentDiff = test_serde::from_slice(&diff_bytes).unwrap();
    assert_eq!(diff, diff_back);
}

/// Self-contained, deterministic tagged binary codec implementing `serde::Serializer` and
/// `serde::Deserializer` so serde round-trip tests run without external crates.
mod test_serde {
    use std::fmt;

    use serde::de::{
        self, DeserializeSeed, EnumAccess, MapAccess, SeqAccess, VariantAccess, Visitor,
    };
    use serde::ser;
    use serde::{Deserialize, Serialize};

    const TAG_BOOL: u8 = 1;
    const TAG_I64: u8 = 2;
    const TAG_U64: u8 = 3;
    const TAG_F32: u8 = 4;
    const TAG_F64: u8 = 5;
    const TAG_CHAR: u8 = 6;
    const TAG_STR: u8 = 7;
    const TAG_BYTES: u8 = 8;
    const TAG_NONE: u8 = 9;
    const TAG_SOME: u8 = 10;
    const TAG_UNIT: u8 = 11;
    const TAG_SEQ: u8 = 12;
    const TAG_MAP: u8 = 13;
    const TAG_ENUM_UNIT: u8 = 14;
    const TAG_ENUM_NEWTYPE: u8 = 15;
    const TAG_ENUM_TUPLE: u8 = 16;
    const TAG_ENUM_STRUCT: u8 = 17;

    #[derive(Debug)]
    pub(super) struct CodecError(String);

    impl fmt::Display for CodecError {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str(&self.0)
        }
    }

    impl std::error::Error for CodecError {}

    impl ser::Error for CodecError {
        fn custom<T: fmt::Display>(msg: T) -> Self {
            Self(msg.to_string())
        }
    }

    impl de::Error for CodecError {
        fn custom<T: fmt::Display>(msg: T) -> Self {
            Self(msg.to_string())
        }
    }

    pub(super) fn to_vec<T: Serialize>(value: &T) -> Result<Vec<u8>, CodecError> {
        let mut ser = Encoder { out: Vec::new() };
        value.serialize(&mut ser)?;
        Ok(ser.out)
    }

    pub(super) fn from_slice<'a, T: Deserialize<'a>>(bytes: &'a [u8]) -> Result<T, CodecError> {
        let mut de = Decoder { input: bytes };
        let value = T::deserialize(&mut de)?;
        if !de.input.is_empty() {
            return Err(CodecError("trailing bytes".to_owned()));
        }
        Ok(value)
    }

    struct Encoder {
        out: Vec<u8>,
    }

    impl Encoder {
        fn write_u32(&mut self, v: u32) {
            self.out.extend_from_slice(&v.to_le_bytes());
        }

        fn write_str_raw(&mut self, s: &str) {
            self.write_u32(s.len() as u32);
            self.out.extend_from_slice(s.as_bytes());
        }
    }

    impl<'a> ser::Serializer for &'a mut Encoder {
        type Ok = ();
        type Error = CodecError;
        type SerializeSeq = SeqEncoder<'a>;
        type SerializeTuple = SeqEncoder<'a>;
        type SerializeTupleStruct = SeqEncoder<'a>;
        type SerializeTupleVariant = SeqEncoder<'a>;
        type SerializeMap = MapEncoder<'a>;
        type SerializeStruct = MapEncoder<'a>;
        type SerializeStructVariant = MapEncoder<'a>;

        fn serialize_bool(self, v: bool) -> Result<(), CodecError> {
            self.out.push(TAG_BOOL);
            self.out.push(u8::from(v));
            Ok(())
        }

        fn serialize_i8(self, v: i8) -> Result<(), CodecError> {
            self.serialize_i64(i64::from(v))
        }
        fn serialize_i16(self, v: i16) -> Result<(), CodecError> {
            self.serialize_i64(i64::from(v))
        }
        fn serialize_i32(self, v: i32) -> Result<(), CodecError> {
            self.serialize_i64(i64::from(v))
        }
        fn serialize_i64(self, v: i64) -> Result<(), CodecError> {
            self.out.push(TAG_I64);
            self.out.extend_from_slice(&v.to_le_bytes());
            Ok(())
        }

        fn serialize_u8(self, v: u8) -> Result<(), CodecError> {
            self.serialize_u64(u64::from(v))
        }
        fn serialize_u16(self, v: u16) -> Result<(), CodecError> {
            self.serialize_u64(u64::from(v))
        }
        fn serialize_u32(self, v: u32) -> Result<(), CodecError> {
            self.serialize_u64(u64::from(v))
        }
        fn serialize_u64(self, v: u64) -> Result<(), CodecError> {
            self.out.push(TAG_U64);
            self.out.extend_from_slice(&v.to_le_bytes());
            Ok(())
        }

        fn serialize_f32(self, v: f32) -> Result<(), CodecError> {
            self.out.push(TAG_F32);
            self.out.extend_from_slice(&v.to_bits().to_le_bytes());
            Ok(())
        }

        fn serialize_f64(self, v: f64) -> Result<(), CodecError> {
            self.out.push(TAG_F64);
            self.out.extend_from_slice(&v.to_bits().to_le_bytes());
            Ok(())
        }

        fn serialize_char(self, v: char) -> Result<(), CodecError> {
            self.out.push(TAG_CHAR);
            self.write_u32(v as u32);
            Ok(())
        }

        fn serialize_str(self, v: &str) -> Result<(), CodecError> {
            self.out.push(TAG_STR);
            self.write_str_raw(v);
            Ok(())
        }

        fn serialize_bytes(self, v: &[u8]) -> Result<(), CodecError> {
            self.out.push(TAG_BYTES);
            self.write_u32(v.len() as u32);
            self.out.extend_from_slice(v);
            Ok(())
        }

        fn serialize_none(self) -> Result<(), CodecError> {
            self.out.push(TAG_NONE);
            Ok(())
        }

        fn serialize_some<T: ?Sized + Serialize>(self, value: &T) -> Result<(), CodecError> {
            self.out.push(TAG_SOME);
            value.serialize(self)
        }

        fn serialize_unit(self) -> Result<(), CodecError> {
            self.out.push(TAG_UNIT);
            Ok(())
        }

        fn serialize_unit_struct(self, _name: &'static str) -> Result<(), CodecError> {
            self.serialize_unit()
        }

        fn serialize_unit_variant(
            self,
            _name: &'static str,
            _variant_index: u32,
            variant: &'static str,
        ) -> Result<(), CodecError> {
            self.out.push(TAG_ENUM_UNIT);
            self.write_str_raw(variant);
            Ok(())
        }

        fn serialize_newtype_struct<T: ?Sized + Serialize>(
            self,
            _name: &'static str,
            value: &T,
        ) -> Result<(), CodecError> {
            value.serialize(self)
        }

        fn serialize_newtype_variant<T: ?Sized + Serialize>(
            self,
            _name: &'static str,
            _variant_index: u32,
            variant: &'static str,
            value: &T,
        ) -> Result<(), CodecError> {
            self.out.push(TAG_ENUM_NEWTYPE);
            self.write_str_raw(variant);
            value.serialize(self)
        }

        fn serialize_seq(self, len: Option<usize>) -> Result<SeqEncoder<'a>, CodecError> {
            let count = len.ok_or_else(|| CodecError("sequence length required".to_owned()))?;
            self.out.push(TAG_SEQ);
            self.write_u32(count as u32);
            Ok(SeqEncoder { enc: self })
        }

        fn serialize_tuple(self, len: usize) -> Result<SeqEncoder<'a>, CodecError> {
            self.serialize_seq(Some(len))
        }

        fn serialize_tuple_struct(
            self,
            _name: &'static str,
            len: usize,
        ) -> Result<SeqEncoder<'a>, CodecError> {
            self.serialize_seq(Some(len))
        }

        fn serialize_tuple_variant(
            self,
            _name: &'static str,
            _variant_index: u32,
            variant: &'static str,
            len: usize,
        ) -> Result<SeqEncoder<'a>, CodecError> {
            self.out.push(TAG_ENUM_TUPLE);
            self.write_str_raw(variant);
            self.write_u32(len as u32);
            Ok(SeqEncoder { enc: self })
        }

        fn serialize_map(self, len: Option<usize>) -> Result<MapEncoder<'a>, CodecError> {
            let count = len.ok_or_else(|| CodecError("map length required".to_owned()))?;
            self.out.push(TAG_MAP);
            self.write_u32(count as u32);
            Ok(MapEncoder { enc: self })
        }

        fn serialize_struct(
            self,
            _name: &'static str,
            len: usize,
        ) -> Result<MapEncoder<'a>, CodecError> {
            self.serialize_map(Some(len))
        }

        fn serialize_struct_variant(
            self,
            _name: &'static str,
            _variant_index: u32,
            variant: &'static str,
            len: usize,
        ) -> Result<MapEncoder<'a>, CodecError> {
            self.out.push(TAG_ENUM_STRUCT);
            self.write_str_raw(variant);
            self.write_u32(len as u32);
            Ok(MapEncoder { enc: self })
        }
    }

    struct SeqEncoder<'a> {
        enc: &'a mut Encoder,
    }

    impl ser::SerializeSeq for SeqEncoder<'_> {
        type Ok = ();
        type Error = CodecError;
        fn serialize_element<T: ?Sized + Serialize>(
            &mut self,
            value: &T,
        ) -> Result<(), CodecError> {
            value.serialize(&mut *self.enc)
        }
        fn end(self) -> Result<(), CodecError> {
            Ok(())
        }
    }

    impl ser::SerializeTuple for SeqEncoder<'_> {
        type Ok = ();
        type Error = CodecError;
        fn serialize_element<T: ?Sized + Serialize>(
            &mut self,
            value: &T,
        ) -> Result<(), CodecError> {
            value.serialize(&mut *self.enc)
        }
        fn end(self) -> Result<(), CodecError> {
            Ok(())
        }
    }

    impl ser::SerializeTupleStruct for SeqEncoder<'_> {
        type Ok = ();
        type Error = CodecError;
        fn serialize_field<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), CodecError> {
            value.serialize(&mut *self.enc)
        }
        fn end(self) -> Result<(), CodecError> {
            Ok(())
        }
    }

    impl ser::SerializeTupleVariant for SeqEncoder<'_> {
        type Ok = ();
        type Error = CodecError;
        fn serialize_field<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), CodecError> {
            value.serialize(&mut *self.enc)
        }
        fn end(self) -> Result<(), CodecError> {
            Ok(())
        }
    }

    struct MapEncoder<'a> {
        enc: &'a mut Encoder,
    }

    impl ser::SerializeMap for MapEncoder<'_> {
        type Ok = ();
        type Error = CodecError;
        fn serialize_key<T: ?Sized + Serialize>(&mut self, key: &T) -> Result<(), CodecError> {
            key.serialize(&mut *self.enc)
        }
        fn serialize_value<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), CodecError> {
            value.serialize(&mut *self.enc)
        }
        fn end(self) -> Result<(), CodecError> {
            Ok(())
        }
    }

    impl ser::SerializeStruct for MapEncoder<'_> {
        type Ok = ();
        type Error = CodecError;
        fn serialize_field<T: ?Sized + Serialize>(
            &mut self,
            key: &'static str,
            value: &T,
        ) -> Result<(), CodecError> {
            ser::Serializer::serialize_str(&mut *self.enc, key)?;
            value.serialize(&mut *self.enc)
        }
        fn end(self) -> Result<(), CodecError> {
            Ok(())
        }
    }

    impl ser::SerializeStructVariant for MapEncoder<'_> {
        type Ok = ();
        type Error = CodecError;
        fn serialize_field<T: ?Sized + Serialize>(
            &mut self,
            key: &'static str,
            value: &T,
        ) -> Result<(), CodecError> {
            ser::Serializer::serialize_str(&mut *self.enc, key)?;
            value.serialize(&mut *self.enc)
        }
        fn end(self) -> Result<(), CodecError> {
            Ok(())
        }
    }

    struct Decoder<'de> {
        input: &'de [u8],
    }

    impl<'de> Decoder<'de> {
        fn read_bytes(&mut self, n: usize) -> Result<&'de [u8], CodecError> {
            if self.input.len() < n {
                return Err(CodecError("unexpected eof".to_owned()));
            }
            let (head, tail) = self.input.split_at(n);
            self.input = tail;
            Ok(head)
        }

        fn read_u8(&mut self) -> Result<u8, CodecError> {
            Ok(self.read_bytes(1)?[0])
        }

        fn read_u32(&mut self) -> Result<u32, CodecError> {
            let b = self.read_bytes(4)?;
            Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
        }

        fn read_u64(&mut self) -> Result<u64, CodecError> {
            let b = self.read_bytes(8)?;
            Ok(u64::from_le_bytes([
                b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
            ]))
        }

        fn read_i64(&mut self) -> Result<i64, CodecError> {
            let b = self.read_bytes(8)?;
            Ok(i64::from_le_bytes([
                b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
            ]))
        }

        fn read_str_raw(&mut self) -> Result<&'de str, CodecError> {
            let len = self.read_u32()? as usize;
            let bytes = self.read_bytes(len)?;
            std::str::from_utf8(bytes).map_err(|e| CodecError(e.to_string()))
        }

        fn expect_tag(&mut self, expected: u8) -> Result<(), CodecError> {
            let got = self.read_u8()?;
            if got != expected {
                return Err(CodecError(format!("expected tag {expected}, got {got}")));
            }
            Ok(())
        }
    }

    impl<'de> de::Deserializer<'de> for &mut Decoder<'de> {
        type Error = CodecError;

        fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, CodecError> {
            match self.read_u8()? {
                TAG_BOOL => visitor.visit_bool(self.read_u8()? != 0),
                TAG_I64 => visitor.visit_i64(self.read_i64()?),
                TAG_U64 => visitor.visit_u64(self.read_u64()?),
                TAG_F32 => visitor.visit_f32(f32::from_bits(self.read_u32()?)),
                TAG_F64 => visitor.visit_f64(f64::from_bits(self.read_u64()?)),
                TAG_CHAR => {
                    let ch = char::from_u32(self.read_u32()?)
                        .ok_or_else(|| CodecError("invalid char".to_owned()))?;
                    visitor.visit_char(ch)
                }
                TAG_STR => visitor.visit_borrowed_str(self.read_str_raw()?),
                TAG_BYTES => {
                    let len = self.read_u32()? as usize;
                    visitor.visit_borrowed_bytes(self.read_bytes(len)?)
                }
                TAG_NONE => visitor.visit_none(),
                TAG_SOME => visitor.visit_some(self),
                TAG_UNIT => visitor.visit_unit(),
                TAG_SEQ => {
                    let len = self.read_u32()? as usize;
                    visitor.visit_seq(SeqDecoder { dec: self, len })
                }
                TAG_MAP => {
                    let len = self.read_u32()? as usize;
                    visitor.visit_map(MapDecoder { dec: self, len })
                }
                other => Err(CodecError(format!("unexpected tag {other}"))),
            }
        }

        fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, CodecError> {
            match self.read_u8()? {
                TAG_NONE => visitor.visit_none(),
                TAG_SOME => visitor.visit_some(self),
                other => Err(CodecError(format!("expected option tag, got {other}"))),
            }
        }

        fn deserialize_newtype_struct<V: Visitor<'de>>(
            self,
            _name: &'static str,
            visitor: V,
        ) -> Result<V::Value, CodecError> {
            visitor.visit_newtype_struct(self)
        }

        fn deserialize_enum<V: Visitor<'de>>(
            self,
            _name: &'static str,
            _variants: &'static [&'static str],
            visitor: V,
        ) -> Result<V::Value, CodecError> {
            let tag = self.read_u8()?;
            let variant = self.read_str_raw()?;
            visitor.visit_enum(EnumDecoder {
                dec: self,
                tag,
                variant,
            })
        }

        fn deserialize_identifier<V: Visitor<'de>>(
            self,
            visitor: V,
        ) -> Result<V::Value, CodecError> {
            self.expect_tag(TAG_STR)?;
            visitor.visit_borrowed_str(self.read_str_raw()?)
        }

        serde::forward_to_deserialize_any! {
            bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string
            bytes byte_buf unit unit_struct seq tuple tuple_struct map struct ignored_any
        }
    }

    struct SeqDecoder<'a, 'de> {
        dec: &'a mut Decoder<'de>,
        len: usize,
    }

    impl<'de> SeqAccess<'de> for SeqDecoder<'_, 'de> {
        type Error = CodecError;
        fn next_element_seed<T: DeserializeSeed<'de>>(
            &mut self,
            seed: T,
        ) -> Result<Option<T::Value>, CodecError> {
            if self.len == 0 {
                return Ok(None);
            }
            self.len -= 1;
            seed.deserialize(&mut *self.dec).map(Some)
        }
    }

    struct MapDecoder<'a, 'de> {
        dec: &'a mut Decoder<'de>,
        len: usize,
    }

    impl<'de> MapAccess<'de> for MapDecoder<'_, 'de> {
        type Error = CodecError;
        fn next_key_seed<K: DeserializeSeed<'de>>(
            &mut self,
            seed: K,
        ) -> Result<Option<K::Value>, CodecError> {
            if self.len == 0 {
                return Ok(None);
            }
            self.len -= 1;
            seed.deserialize(&mut *self.dec).map(Some)
        }
        fn next_value_seed<V: DeserializeSeed<'de>>(
            &mut self,
            seed: V,
        ) -> Result<V::Value, CodecError> {
            seed.deserialize(&mut *self.dec)
        }
    }

    struct EnumDecoder<'a, 'de> {
        dec: &'a mut Decoder<'de>,
        tag: u8,
        variant: &'de str,
    }

    impl<'de> EnumAccess<'de> for EnumDecoder<'_, 'de> {
        type Error = CodecError;
        type Variant = Self;
        fn variant_seed<V: DeserializeSeed<'de>>(
            self,
            seed: V,
        ) -> Result<(V::Value, Self::Variant), CodecError> {
            let val = seed.deserialize(de::value::BorrowedStrDeserializer::new(self.variant))?;
            Ok((val, self))
        }
    }

    impl<'de> VariantAccess<'de> for EnumDecoder<'_, 'de> {
        type Error = CodecError;
        fn unit_variant(self) -> Result<(), CodecError> {
            if self.tag == TAG_ENUM_UNIT {
                Ok(())
            } else {
                Err(CodecError("expected unit variant".to_owned()))
            }
        }
        fn newtype_variant_seed<T: DeserializeSeed<'de>>(
            self,
            seed: T,
        ) -> Result<T::Value, CodecError> {
            if self.tag == TAG_ENUM_NEWTYPE {
                seed.deserialize(&mut *self.dec)
            } else {
                Err(CodecError("expected newtype variant".to_owned()))
            }
        }
        fn tuple_variant<V: Visitor<'de>>(
            self,
            _len: usize,
            visitor: V,
        ) -> Result<V::Value, CodecError> {
            if self.tag == TAG_ENUM_TUPLE {
                let len = self.dec.read_u32()? as usize;
                visitor.visit_seq(SeqDecoder { dec: self.dec, len })
            } else {
                Err(CodecError("expected tuple variant".to_owned()))
            }
        }
        fn struct_variant<V: Visitor<'de>>(
            self,
            _fields: &'static [&'static str],
            visitor: V,
        ) -> Result<V::Value, CodecError> {
            if self.tag == TAG_ENUM_STRUCT {
                let len = self.dec.read_u32()? as usize;
                visitor.visit_map(MapDecoder { dec: self.dec, len })
            } else {
                Err(CodecError("expected struct variant".to_owned()))
            }
        }
    }
}

#[test]
fn hashes_and_files_include_how_a_group_is_composited() {
    let page = |opacity, compositing| {
        let child = SceneItem::new(
            ItemId::from_raw(1),
            Rect::new(0.0, 0.0, 10.0, 10.0).unwrap(),
            SpanId::DETACHED,
            None,
            SceneKind::Path(PathItem {
                commands: vec![],
                fill: None,
                stroke: None,
            }),
        );
        let group = GroupItem {
            transform: Transform2D::IDENTITY,
            clip: None,
            clip_rule: FillRule::NonZero,
            opacity,
            compositing,
            children: vec![child.unwrap()],
        };
        let is_layer = group.is_layer();
        let item = SceneItem::group(ItemId::from_raw(2), SpanId::DETACHED, None, group).unwrap();
        let size = Size::new(100.0, 100.0).unwrap();
        let page = PageScene::new(0, size, vec![item], &ResourceRegistry::new()).unwrap();
        ((page.visual_hash, page.pdf_hash), is_layer)
    };
    let default = Compositing::default();
    let mut hashes = vec![];
    for blend_mode in BlendMode::ALL {
        let mode = Compositing {
            blend_mode,
            ..default
        };
        let (hash, is_layer) = page(1.0, mode);
        assert_eq!(is_layer, blend_mode != BlendMode::Normal);
        hashes.push(hash);
    }
    let [isolated, knockout] = [(true, false), (false, true)].map(|(isolated, knockout)| {
        let mode = Compositing {
            isolated,
            knockout,
            ..default
        };
        page(1.0, mode)
    });
    assert!(isolated.1 && knockout.1 && page(0.5, default).1);
    let grouped = page(
        1.0,
        Compositing {
            grouped: true,
            ..default
        },
    );
    assert!(
        !grouped.1,
        "nothing is different without an opacity or a blend mode"
    );
    hashes.extend([isolated.0, knockout.0, grouped.0]);
    hashes.sort();
    hashes.dedup();
    assert_eq!(hashes.len(), 19);
}
