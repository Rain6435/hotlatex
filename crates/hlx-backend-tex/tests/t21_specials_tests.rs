//! T21: colour, PDF-literal, hyperref and PDF-figure specials lowered from XDV streams.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fmt::Write as _;
use std::process::Command;
use std::sync::Arc;

use hlx_backend::{FontSlot, builtin_font_bytes};
use hlx_backend_tex::{
    TexAssetResolver, TexBridgeConfig, XdvBuilder, XdvTranslator, pt_to_sp, resolve_named_links,
};
use hlx_pdf_inc::{IncrementalPdfSession, PdfVersion};
use hlx_render::{IncrementalPdfRenderer, RgbaPixmap};
use hlx_scene::{
    Color, ContentHash, DocumentScene, FillRule, FillStyle, GlyphRun, GroupItem, ImageFormat,
    ImageItem, LineCap, LineJoin, LinkTarget, PageScene, PathCmd, PathItem, Point, Rect,
    ResourceRegistry, SceneItem, SceneKind, StrokeStyle, Transform2D, diff_documents,
};
use hlx_vfs::Vfs;

/// Real `xelatex -no-pdf` output of `fixtures/tikz_hyperref.tex` (TeX Live 2023).
const REAL_XDV: &[u8] = include_bytes!("fixtures/tikz_hyperref.xdv");
const REAL_FIGURE: &[u8] = include_bytes!("fixtures/fig.pdf");

/// Page height of the synthetic streams (US Letter).
const H: f64 = 792.0;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

struct Translated {
    pages: Vec<PageScene>,
    resources: ResourceRegistry,
    translator: XdvTranslator,
}

impl Translated {
    fn warnings(&self) -> Vec<&str> {
        self.translator
            .warnings()
            .iter()
            .map(|w| w.message.as_str())
            .collect()
    }
}

fn translate(xdv: &[u8], vfs: Option<&Vfs>) -> Translated {
    let mut translator = XdvTranslator::default();
    let mut resources = ResourceRegistry::new();
    let pages = translator
        .push_bytes(xdv, &mut resources, vfs)
        .expect("translate xdv");
    Translated {
        pages,
        resources,
        translator,
    }
}

fn builder() -> XdvBuilder {
    let mut xdv = XdvBuilder::new();
    xdv.preamble(7, "t21");
    xdv.define_native_font_v7(1, pt_to_sp(10.0), "TestFont", 0, None);
    xdv
}

/// Translates one page per slice of specials.
fn translate_specials(pages: &[&[&str]]) -> Translated {
    let mut xdv = builder();
    for (index, specials) in pages.iter().enumerate() {
        xdv.bop(index as i32 + 1);
        for special in *specials {
            xdv.special(special);
        }
        xdv.eop();
    }
    xdv.post();
    translate(&xdv.into_bytes(), None)
}

fn text(xdv: &mut XdvBuilder, content: &str) {
    let gids: Vec<u16> = content.bytes().map(u16::from).collect();
    let coords: Vec<(i32, i32)> = (0..gids.len())
        .map(|i| (pt_to_sp(5.0 * i as f64), 0))
        .collect();
    let width = pt_to_sp(5.0 * gids.len() as f64);
    xdv.text_and_glyphs(content, width, &coords, &gids);
}

fn walk<'a>(items: &'a [SceneItem], out: &mut Vec<&'a SceneItem>) {
    for item in items {
        out.push(item);
        if let SceneKind::Group(group) = &item.kind {
            walk(&group.children, out);
        }
    }
}

fn all_items(page: &PageScene) -> Vec<&SceneItem> {
    let mut out = Vec::new();
    walk(&page.items, &mut out);
    out
}

fn runs(page: &PageScene) -> Vec<&GlyphRun> {
    all_items(page)
        .into_iter()
        .filter_map(|item| match &item.kind {
            SceneKind::GlyphRun(run) => Some(run),
            _ => None,
        })
        .collect()
}

fn run_color(page: &PageScene, content: &str) -> Color {
    runs(page)
        .into_iter()
        .find(|run| run.unicode_text() == content)
        .unwrap_or_else(|| panic!("no glyph run `{content}`"))
        .color
}

fn links(page: &PageScene) -> Vec<(Rect, &LinkTarget)> {
    all_items(page)
        .into_iter()
        .filter_map(|item| match &item.kind {
            SceneKind::LinkAnnotation(link) => Some((link.rect, &link.target)),
            _ => None,
        })
        .collect()
}

fn image(page: &PageScene) -> &ImageItem {
    all_items(page)
        .into_iter()
        .find_map(|item| match &item.kind {
            SceneKind::Image(image) => Some(image),
            _ => None,
        })
        .expect("image item")
}

fn as_path(item: &SceneItem) -> &PathItem {
    match &item.kind {
        SceneKind::Path(path) => path,
        other => panic!("expected a path, got {other:?}"),
    }
}

fn as_group(item: &SceneItem) -> &GroupItem {
    match &item.kind {
        SceneKind::Group(group) => group,
        other => panic!("expected a group, got {other:?}"),
    }
}

/// Scene point of the PDF user-space point `(x, y)` on the page.
fn pt(x: f64, y: f64) -> Point {
    Point { x, y: H - y }
}

fn session(resources: &ResourceRegistry, images: &[&[u8]]) -> IncrementalPdfSession {
    let mut session = IncrementalPdfSession::new(PdfVersion::default(), [7; 16]);
    let font = builtin_font_bytes(FontSlot::ALL[0]);
    for resource in resources.fonts() {
        session.provide_font_bytes(resource.content_hash, font.to_vec());
    }
    for bytes in images {
        session.provide_image_bytes(ContentHash::hash_bytes(bytes), bytes.to_vec());
    }
    session
}

fn document(translated: &Translated) -> DocumentScene {
    DocumentScene {
        resources: translated.resources.clone(),
        pages: translated.pages.clone(),
        ..DocumentScene::default()
    }
}

fn build_pdf(translated: &Translated, images: &[&[u8]]) -> Vec<u8> {
    let mut session = session(&translated.resources, images);
    session
        .initialize(&document(translated), &translated.resources)
        .expect("initial PDF");
    session.full_bytes().to_vec()
}

fn qpdf_check(pdf: &[u8], name: &str) {
    let path = std::env::temp_dir().join(format!("hlx-t21-{}-{name}.pdf", std::process::id()));
    std::fs::write(&path, pdf).unwrap();
    let output = Command::new("qpdf")
        .arg("--check")
        .arg(&path)
        .output()
        .expect("qpdf must be installed");
    let _ = std::fs::remove_file(&path);
    let mut log = String::new();
    let _ = write!(
        log,
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.status.success(), "qpdf --check {name}: {log}");
    assert!(!log.contains("WARNING"), "qpdf --check {name}: {log}");
}

/// Renders page 1 at 72 dpi, so one pixel is one point.
fn render(pdf: Vec<u8>) -> RgbaPixmap {
    let mut renderer = IncrementalPdfRenderer::with_defaults();
    renderer.load_pdf(Arc::from(pdf)).expect("load");
    renderer.render_page(0, 72.0).expect("render")
}

/// Asserts the pixel at PDF user-space `(x, y)`.
#[track_caller]
fn assert_pixel(pixmap: &RgbaPixmap, x: f64, y: f64, expected: [u8; 3]) {
    let actual = pixmap.pixel_at(x as u32, (H - y) as u32).unwrap();
    let close = actual.iter().zip(expected).all(|(a, e)| a.abs_diff(e) <= 2);
    assert!(close, "pixel ({x}, {y}): {actual:?}, expected {expected:?}");
}

const WHITE: [u8; 3] = [255, 255, 255];

// ---------------------------------------------------------------------------
// §5.1 TikZ / PGF literals
// ---------------------------------------------------------------------------

#[test]
fn literals_lower_to_exact_groups_paths_colors_and_clips() {
    let translated = translate_specials(&[&[
        "pdf:code q",
        "pdf:code 0 1 -1 0 300 400 cm",
        "pdf:code 1 0 0 rg 0 0 1 RG 2 w 1 J 2 j 5 M [ 6 3 ] 1.5 d",
        "pdf:code 0 0 m 40 0 l",
        "pdf:code 40 20 30 40 0 40 c h",
        "pdf:code B",
        "pdf:code 10 10 50 20 re W n",
        "pdf:code 0 1 0 rg 0 0 100 100 re f",
        "pdf:code Q",
        "pdf:code 100 100 20 10 re f",
    ]]);
    assert_eq!(translated.warnings(), Vec::<&str>::new());
    let page = &translated.pages[0];
    assert_eq!(page.items.len(), 2);

    // The Y-up rotation about the page origin, conjugated into Y-down scene space.
    let group = as_group(&page.items[0]);
    assert_eq!(
        group.transform,
        Transform2D([0.0, -1.0, 1.0, 0.0, 300.0 - H, H - 400.0])
    );
    assert_eq!(group.clip, None);
    assert_eq!(group.children.len(), 2);
    // A user-space point must land where the PDF matrix sends it.
    assert_eq!(
        group.transform.transform_point(pt(40.0, 0.0)),
        pt(300.0, 440.0)
    );

    let path = as_path(&group.children[0]);
    assert_eq!(
        path.commands,
        vec![
            PathCmd::MoveTo(pt(0.0, 0.0)),
            PathCmd::LineTo(pt(40.0, 0.0)),
            PathCmd::CubicTo {
                ctrl1: pt(40.0, 20.0),
                ctrl2: pt(30.0, 40.0),
                to: pt(0.0, 40.0),
            },
            PathCmd::Close,
        ]
    );
    assert_eq!(
        path.fill,
        Some(FillStyle {
            color: Color::rgb8(255, 0, 0),
            rule: FillRule::NonZero,
        })
    );
    assert_eq!(
        path.stroke,
        Some(StrokeStyle {
            color: Color::rgb8(0, 0, 255),
            width: 2.0,
            line_cap: LineCap::Round,
            line_join: LineJoin::Bevel,
            miter_limit: 5.0,
            dash_array: vec![6.0, 3.0],
            dash_phase: 1.5,
        })
    );

    // `W n` clips only what follows it.
    let clipped = as_group(&group.children[1]);
    assert_eq!(clipped.transform, Transform2D::IDENTITY);
    assert_eq!(clipped.clip_rule, FillRule::NonZero);
    assert_eq!(
        clipped.clip,
        Some(vec![
            PathCmd::MoveTo(pt(10.0, 10.0)),
            PathCmd::LineTo(pt(60.0, 10.0)),
            PathCmd::LineTo(pt(60.0, 30.0)),
            PathCmd::LineTo(pt(10.0, 30.0)),
            PathCmd::Close,
        ])
    );
    assert_eq!(clipped.children.len(), 1);

    // `Q` restores the black fill and leaves the group.
    let after = as_path(&page.items[1]);
    assert_eq!(after.fill.unwrap().color, Color::BLACK);

    let pdf = build_pdf(&translated, &[]);
    qpdf_check(&pdf, "literals");
    let pixels = render(pdf);
    // Local (30, 20) -> page (280, 430): inside the clip.
    assert_pixel(&pixels, 280.0, 430.0, [0, 255, 0]);
    // Local (20, 35) -> page (265, 420): inside the shape, outside the clip.
    assert_pixel(&pixels, 265.5, 415.5, [255, 0, 0]);
    // Local (80, 80) -> page (220, 480): only covered by the clipped-away fill.
    assert_pixel(&pixels, 220.0, 480.0, WHITE);
    assert_pixel(&pixels, 110.0, 105.0, [0, 0, 0]);
}

#[test]
fn even_odd_fill_and_clip_keep_their_holes() {
    let ring = "100 100 90 90 re 130 130 30 30 re";
    let clip = format!(
        "pdf:code q 300 0 m {} W* n",
        ring.replace("100 100", "300 100")
    );
    let clip = clip.replace("130 130", "330 130");
    let fill = format!("pdf:code {ring} f*");
    let translated =
        translate_specials(&[&[&fill, &clip, "pdf:code 1 0 0 rg 300 100 90 90 re f Q"]]);
    let page = &translated.pages[0];
    assert_eq!(
        as_path(&page.items[0]).fill.unwrap().rule,
        FillRule::EvenOdd
    );
    assert_eq!(as_group(&page.items[1]).clip_rule, FillRule::EvenOdd);

    let pdf = build_pdf(&translated, &[]);
    qpdf_check(&pdf, "even-odd");
    let pixels = render(pdf);
    assert_pixel(&pixels, 110.0, 110.0, [0, 0, 0]);
    assert_pixel(&pixels, 145.0, 145.0, WHITE);
    assert_pixel(&pixels, 310.0, 110.0, [255, 0, 0]);
    assert_pixel(&pixels, 345.0, 145.0, WHITE);
}

#[test]
fn path_shorthands_gray_cmyk_and_paint_variants() {
    let translated = translate_specials(&[&[
        "pdf:code 0.5 g 0 0 m 10 10 20 0 v 30 10 40 0 y s",
        "pdf:code 1 0 0 0 k 0 1 0 0 K 0 0 10 10 re b*",
        "pdf:code 0 0 10 10 re n",
        "pdf:code 5 5 m n",
    ]]);
    let page = &translated.pages[0];
    assert_eq!(page.items.len(), 2);
    let curve = as_path(&page.items[0]);
    assert_eq!(
        curve.commands,
        vec![
            PathCmd::MoveTo(pt(0.0, 0.0)),
            PathCmd::CubicTo {
                ctrl1: pt(0.0, 0.0),
                ctrl2: pt(10.0, 10.0),
                to: pt(20.0, 0.0),
            },
            PathCmd::CubicTo {
                ctrl1: pt(30.0, 10.0),
                ctrl2: pt(40.0, 0.0),
                to: pt(40.0, 0.0),
            },
            PathCmd::Close,
        ]
    );
    assert_eq!(curve.fill, None);
    let boxed = as_path(&page.items[1]);
    assert_eq!(
        boxed.fill,
        Some(FillStyle {
            color: Color::cmyk(1.0, 0.0, 0.0, 0.0).unwrap(),
            rule: FillRule::EvenOdd,
        })
    );
    assert_eq!(
        boxed.stroke.as_ref().unwrap().color,
        Color::cmyk(0.0, 1.0, 0.0, 0.0).unwrap()
    );
}

#[test]
fn plain_literals_anchor_at_the_cursor_and_direct_ones_at_the_page() {
    let mut xdv = builder();
    xdv.bop(1);
    xdv.right4(pt_to_sp(28.0));
    xdv.down4(pt_to_sp(128.0));
    xdv.special("pdf:literal q 0 0 5 5 re f");
    xdv.right4(pt_to_sp(50.0));
    xdv.special("pdf:literal direct 0 0 5 5 re f");
    // The state saved above survives the cursor having moved.
    xdv.special("pdf:literal 0 0 5 5 re f Q");
    xdv.eop();
    let page = &translate(&xdv.into_bytes(), None).pages[0];
    let corner = |index: usize| {
        let b = page.items[index].bbox;
        (b.x.round(), b.max_y().round())
    };
    // The cursor starts one inch in and one inch down.
    assert_eq!(corner(0), (100.0, 200.0));
    assert_eq!(corner(1), (0.0, 792.0));
    assert_eq!(corner(2), (150.0, 200.0));
}

#[test]
fn transform_specials_move_tex_material() {
    let mut xdv = builder();
    xdv.bop(1);
    xdv.select_font(1);
    xdv.right4(pt_to_sp(28.0));
    xdv.down4(pt_to_sp(128.0));
    xdv.special("pdf:btrans rotate 90");
    text(&mut xdv, "ab");
    xdv.special("pdf:etrans");
    xdv.special("x:gsave");
    xdv.special("x:scale 2 2");
    text(&mut xdv, "cd");
    xdv.special("x:grestore");
    text(&mut xdv, "ef");
    xdv.eop();
    let translated = translate(&xdv.into_bytes(), None);
    let page = &translated.pages[0];
    assert_eq!(page.items.len(), 3);

    let rotated = page.items[0].bbox;
    assert!((rotated.height - 10.0).abs() < 0.01, "{rotated:?}");
    assert!((rotated.max_y() - 200.0).abs() < 0.01, "{rotated:?}");
    let scaled = page.items[1].bbox;
    assert!((scaled.width - 20.0).abs() < 0.01, "{scaled:?}");
    assert!((scaled.x - 110.0).abs() < 0.01, "{scaled:?}");
    assert!(matches!(page.items[2].kind, SceneKind::GlyphRun(_)));
}

#[test]
fn unsupported_operators_warn_once_and_keep_the_rest_of_the_page() {
    let translated = translate_specials(&[&[
        "pdf:code /Sh1 sh /GS0 gs 0 0 10 10 re f",
        "pdf:code /Sh2 sh 1 2 m 1 l",
        "pdf:code BT /F1 12 Tf (text) Tj ET 0 0 10 10 re f",
        "pdf:code BI /W 1 ID xx EI",
    ]]);
    assert_eq!(translated.pages[0].items.len(), 2);
    assert_eq!(
        translated.warnings(),
        vec![
            "ignored a gradient outside of a form",
            "ignored the unknown graphics state /GS0",
            "ignored PDF operator `l` with invalid operands",
            "ignored a PDF text object in a literal special",
            "ignored an inline image in a literal special",
        ]
    );
}

/// The PDF file of the only page of `xdv`, which must not cause warnings, with its pictures.
fn draw(mut xdv: XdvBuilder) -> (Vec<u8>, PageScene) {
    xdv.eop();
    xdv.post();
    let mut translator = XdvTranslator::default();
    let mut resources = ResourceRegistry::new();
    let mut resolver = TexAssetResolver::from_config(&TexBridgeConfig::default());
    let vfs = Vfs::new();
    let mut translated = translator
        .push_bytes_with_resolver(
            &xdv.into_bytes(),
            &mut resources,
            Some(&vfs),
            Some(&mut resolver),
        )
        .unwrap();
    assert_eq!(translator.warnings(), []);
    let page = translated.remove(0);

    let mut session = IncrementalPdfSession::new(PdfVersion::Pdf20, [7; 16]);
    for (&hash, bytes) in resolver.image_data() {
        session.provide_image_bytes(hash, bytes.to_vec());
    }
    let doc = DocumentScene {
        pages: vec![page],
        resources: resources.clone(),
        ..DocumentScene::default()
    };
    session.initialize(&doc, &resources).unwrap();
    (session.full_bytes().to_vec(), doc.pages[0].clone())
}

/// Gradients, patterns and soft masks become PDF figures; everything else stays in the scene.
#[test]
fn gradients_patterns_and_transparency_are_drawn() {
    let mut xdv = XdvBuilder::new();
    xdv.preamble(7, "gradients");
    xdv.bop(1);
    for special in [
        "pdf:obj @states <<>>",
        "pdf:obj @patterns <<>>",
        "pdf:put @resources <</ExtGState @states /Pattern @patterns /ColorSpace <</P [/Pattern /DeviceRGB]>>>>",
        "pdf:put @states <</half <</ca .5 /CA 1>>>>",
        "pdf:code q /half gs 1 0 0 rg 0 700 50 50 re f Q",
        // A red to blue gradient.
        "pdf:bxobj @shade width 50bp height 50bp",
        "pdf:put @resources <</Shading <</Sh <</ShadingType 2 /ColorSpace /DeviceRGB /Coords [0 0 50 0] /Function <</FunctionType 2 /Domain [0 1] /C0 [1 0 0] /C1 [0 0 1] /N 1>>>>>>>>",
        "pdf:code /Sh sh",
        "pdf:exobj",
        // A mask that hides the left half, whose coordinates start at the lower left corner.
        "pdf:bxobj @mask width 612bp height 792bp",
        "pdf:code 1 g 75 0 8.33333 300 re f",
        "pdf:exobj <</Group <</S /Transparency /CS /DeviceGray>>>>",
        "pdf:put @states <</masked <</SMask <</S /Luminosity /G @mask>>>>>>",
        "pdf:code q .5 0 0 .5 0 0 cm 2 0 0 2 0 0 cm 3 0 0 3 0 0 cm /masked gs 2 0 0 2 0 0 cm",
        "pdf:code 0 1 0 rg 33.33333 116.66667 8.33333 8.33333 re f Q",
        // A pattern of vertical stripes.
        "pdf:stream @stripes (0 0 4 8 re f) <</Type /Pattern /PatternType 1 /PaintType 2 /TilingType 1 /BBox [0 0 8 8] /XStep 8 /YStep 8 /Resources <<>>>>",
        "pdf:put @patterns <</stripes @stripes>>",
        "pdf:code /P cs 0 0 1 /stripes scn 300 700 50 50 re f",
    ] {
        xdv.special(special);
    }
    xdv.right4(pt_to_sp(28.0));
    xdv.down4(pt_to_sp(20.0));
    xdv.special("pdf:uxobj @shade");
    let (pdf, _) = draw(xdv);
    let pixmap = render(pdf);
    let at = |x: usize, y: usize| {
        let start = (y * pixmap.width as usize + x) * 4;
        [0, 1, 2].map(|i| pixmap.pixels[start + i])
    };
    let is_near = |color: [u8; 3], expected: [u8; 3]| {
        color.iter().zip(expected).all(|(a, b)| a.abs_diff(b) < 30)
    };
    assert!(is_near(at(25, 67), [255, 128, 128]), "{:?}", at(25, 67));
    assert!(is_near(at(103, 67), [240, 0, 15]), "{:?}", at(103, 67));
    assert!(is_near(at(147, 67), [15, 0, 240]), "{:?}", at(147, 67));
    assert_eq!(at(210, 67), [255; 3]);
    assert!(is_near(at(240, 67), [0, 255, 0]), "{:?}", at(240, 67));
    let stripes: Vec<bool> = (300..350)
        .map(|x| is_near(at(x, 67), [0, 0, 255]))
        .collect();
    let changes = stripes.windows(2).filter(|pair| pair[0] != pair[1]).count();
    assert!((11..=13).contains(&changes), "{stripes:?}");
}

#[test]
fn transparency_groups_are_one_picture_and_blend_modes_mix_colors() {
    let squares = "pdf:code 1 0 0 rg 0 0 20 20 re f 10 0 20 20 re f";
    let shading = "pdf:put @resources <</Shading <</Sh <</ShadingType 2 /ColorSpace /DeviceRGB \
                   /Coords [0 0 1 0] /Extend [true true] /Function <</FunctionType 2 /Domain [0 1] \
                   /C0 [1 0 0] /C1 [1 0 0] /N 1>>>>>>>>";
    let bounds = "width 50bp height 50bp";
    let group = "pdf:exobj <</Group <</S /Transparency /I true>>>>";
    let mut xdv = XdvBuilder::new();
    xdv.preamble(7, "groups");
    xdv.bop(1);
    // The lower left corner of a page of 612 by 792 bp is the origin of `pdf:code`.
    xdv.down4(pt_to_sp(700.0));
    for special in [
        "pdf:obj @states <<>>",
        "pdf:put @resources <</ExtGState @states>>",
        "pdf:put @states <</half <</ca .5 /CA .5>> /mix <</BM /Multiply>>>>",
        &format!("pdf:bxobj @group {bounds}"),
        squares,
        group,
        &format!("pdf:bxobj @plain {bounds}"),
        squares,
        "pdf:exobj",
        &format!("pdf:bxobj @shaded {bounds}"),
        shading,
        "pdf:code q 0 0 20 20 re W n /Sh sh Q 10 0 20 20 re W n /Sh sh",
        group,
        "pdf:code q /half gs",
        "pdf:uxobj @group matrix 1 0 0 1 0 0",
        "pdf:uxobj @plain matrix 1 0 0 1 100 0",
        "pdf:uxobj @shaded matrix 1 0 0 1 200 0",
        "pdf:code Q q 1 1 0 rg 300 -100 100 300 re f /mix gs 0 1 1 rg 300 -100 100 300 re f Q",
    ] {
        xdv.special(special);
    }
    let (pdf, page) = draw(xdv);
    qpdf_check(&pdf, "transparency");
    let layers = page
        .items
        .iter()
        .filter(|item| matches!(&item.kind, SceneKind::Group(group) if group.compositing.isolated));
    assert_eq!(layers.count(), 2);

    let pixmap = render(pdf);
    // The left ones of the squares are at 72, 172 and 272, and the others 10 to their right.
    for (left, overlap) in [(72.0, 127), (172.0, 63), (272.0, 127)] {
        let once = [255, 127, 127];
        assert_pixel(&pixmap, left + 5.0, 30.0, once);
        assert_pixel(&pixmap, left + 15.0, 30.0, [255, overlap, overlap]);
        assert_pixel(&pixmap, left + 25.0, 30.0, once);
    }
    // Yellow times cyan.
    assert_pixel(&pixmap, 350.0, 100.0, [0, 255, 0]);
}

/// PGF writes a form before the graphics states that it uses, and leaves the picture in it.
#[test]
fn forms_use_what_the_page_defines_later() {
    let specials = [
        "pdf:obj @states <<>>",
        "pdf:put @resources <</ExtGState @states>>",
        "pdf:bxobj @group bbox -20 -20 85 85",
        "pdf:code q /half gs 1 0 0 rg 0 0 20 20 re f",
        "pdf:code q",
        "pdf: econtent",
        "pdf: bcontent",
        "pdf:code Q Q 0 0 1 rg 30 0 20 20 re f",
        "pdf:exobj <</Group <</S /Transparency>>>>",
        "pdf:put @states <</half <</ca .5>>>>",
        "pdf:uxobj @group",
    ];
    let mut xdv = builder();
    xdv.bop(1);
    xdv.down4(pt_to_sp(700.0));
    for special in specials {
        xdv.special(special);
    }
    xdv.eop();
    let bytes = xdv.into_bytes();
    let whole = translate(&bytes, None);
    assert_eq!(whole.warnings(), [""; 0]);
    let pixmap = render(build_pdf(&whole, &[]));
    assert_pixel(&pixmap, 82.0, 30.0, [255, 127, 127]);
    assert_pixel(&pixmap, 112.0, 30.0, [0, 0, 255]);

    // The result does not depend on how much of the page is there at a time.
    let mut translator = XdvTranslator::default();
    let mut resources = ResourceRegistry::new();
    let mut pages = Vec::new();
    for byte in bytes.chunks(1) {
        pages.extend(translator.push_bytes(byte, &mut resources, None).unwrap());
    }
    assert_eq!(pages, whole.pages);
    assert_eq!(translator.warnings(), []);
}

#[test]
fn forms_pass_on_the_opacity_of_strokes_and_end_at_their_box() {
    let translated = translate_specials(&[&[
        "pdf:obj @states <<>>",
        "pdf:put @resources <</ExtGState @states>>",
        "pdf:put @states <</a <</CA .5>>>>",
        "pdf:bxobj @form width 50bp height 50bp",
        "pdf:code q 0 0 20 20 re W n 1 0 0 RG 4 w 0 10 m 20 10 l S Q 0 0 1 rg 30 0 90 20 re f",
        "pdf:exobj",
        "pdf:code q /a gs 1 0 0 1 100 100 cm",
        "pdf:uxobj @form",
        "pdf:code Q",
    ]]);
    assert_eq!(translated.warnings(), [""; 0]);
    let page = &translated.pages[0];
    let [form] = page.items.as_slice() else {
        panic!("{:?}", page.items);
    };
    let form = as_group(form);
    assert!(form.clip.is_some());
    assert_eq!(page.items[0].bbox.width, 50.0);
    let clipped = as_group(&form.children[0]);
    assert_eq!(as_group(&clipped.children[0]).opacity, 0.5);
    as_path(&form.children[1]);
}

#[test]
fn unchanged_diagrams_hash_identically_and_produce_no_patch() {
    let diagram = |extra: &str| {
        let mut xdv = builder();
        xdv.bop(1);
        xdv.right4(12_345_678);
        xdv.special("pdf:bcontent");
        xdv.special("pdf:code q 0.89436 0.44717 -0.44717 0.89436 56.06097 28.03049 cm");
        xdv.special("pdf:code -0.0 0.1 m 33.33333 -0.0 l S Q");
        xdv.special("pdf:econtent");
        xdv.eop();
        xdv.bop(2);
        xdv.select_font(1);
        text(&mut xdv, extra);
        xdv.eop();
        translate(&xdv.into_bytes(), None)
    };
    let (before, after) = (diagram("one"), diagram("two"));
    assert_eq!(before.pages[0].visual_hash, after.pages[0].visual_hash);
    assert_eq!(before.pages[0].pdf_hash, after.pages[0].pdf_hash);

    let (old_doc, new_doc) = (document(&before), document(&after));
    let diff = diff_documents(&old_doc, &new_doc);
    let dirty: Vec<u32> = diff.modified_pages.iter().map(|p| p.page_index).collect();
    assert_eq!(dirty, vec![1]);
}

// ---------------------------------------------------------------------------
// §5.2 Colour stack and hyperref
// ---------------------------------------------------------------------------

#[test]
fn nested_colors_apply_to_glyphs_rules_and_paths() {
    let mut xdv = builder();
    xdv.bop(1);
    xdv.select_font(1);
    text(&mut xdv, "black");
    xdv.special("color push rgb 1 0 0");
    text(&mut xdv, "red");
    xdv.set_rule(pt_to_sp(1.0), pt_to_sp(5.0));
    xdv.special("color push cmyk 1 0 0 0");
    text(&mut xdv, "cyan");
    xdv.special("pdf:code 0 0 5 5 re B");
    xdv.special("color push nosuchcolor");
    text(&mut xdv, "same");
    xdv.special("color pop");
    xdv.special("color pop");
    text(&mut xdv, "again");
    xdv.special("color pop");
    xdv.special("pdf:bcolor [0 0 1]");
    text(&mut xdv, "blue");
    xdv.special("pdf:ecolor");
    xdv.special("color push RGB 0 255 0");
    text(&mut xdv, "green");
    xdv.special("color pop");
    text(&mut xdv, "end");
    xdv.eop();
    let translated = translate(&xdv.into_bytes(), None);
    let page = &translated.pages[0];

    let (red, cyan) = (
        Color::rgb8(255, 0, 0),
        Color::cmyk(1.0, 0.0, 0.0, 0.0).unwrap(),
    );
    assert_eq!(run_color(page, "black"), Color::BLACK);
    assert_eq!(run_color(page, "red"), red);
    assert_eq!(run_color(page, "cyan"), cyan);
    assert_eq!(run_color(page, "same"), cyan);
    assert_eq!(run_color(page, "again"), red);
    assert_eq!(run_color(page, "blue"), Color::rgb8(0, 0, 255));
    assert_eq!(run_color(page, "green"), Color::rgb8(0, 255, 0));
    assert_eq!(run_color(page, "end"), Color::BLACK);
    let paths: Vec<&PathItem> = page
        .items
        .iter()
        .filter_map(|item| match &item.kind {
            SceneKind::Path(path) => Some(path),
            _ => None,
        })
        .collect();
    assert_eq!(paths[0].fill.unwrap().color, red);
    assert_eq!(paths[1].fill.unwrap().color, cyan);
    assert_eq!(paths[1].stroke.as_ref().unwrap().color, cyan);
    assert_eq!(
        translated.warnings(),
        vec!["unsupported color `nosuchcolor`"]
    );
}

#[test]
fn hyperref_links_track_content_and_resolve_across_pages() {
    let mut xdv = builder();
    xdv.bop(1);
    xdv.select_font(1);
    xdv.special(
        "pdf:bann<</Type/Annot/Subtype/Link/A<</S/URI/URI(https://e.org/a_\\(b\\)?width=3)>>>>",
    );
    text(&mut xdv, "site");
    xdv.special("pdf:eann");
    // An internal link broken across two lines, pointing at a later page.
    xdv.special("pdf:bann<</Type/Annot/Subtype/Link/A<</S/GoTo/D(section.2)>>>>");
    text(&mut xdv, "see");
    xdv.push();
    xdv.down4(pt_to_sp(12.0));
    text(&mut xdv, "two");
    xdv.pop();
    xdv.special("pdf:eann");
    xdv.special("pdf:ann width 30bp height 8bp depth 2bp <</Subtype/Link/A<</S/GoTo/D(gone)>>>>");
    xdv.eop();
    xdv.bop(2);
    xdv.down4(pt_to_sp(100.0));
    xdv.special("pdf:dest (section.2) [@thispage /XYZ @xpos @ypos null]");
    xdv.eop();
    let mut translated = translate(&xdv.into_bytes(), None);

    let page = &translated.pages[0];
    let found = links(page);
    assert_eq!(found.len(), 4);
    assert_eq!(
        found[0].1,
        &LinkTarget::ExternalUri("https://e.org/a_(b)?width=3".to_owned())
    );
    assert!((found[0].0.x - 72.0).abs() < 0.01 && (found[0].0.width - 20.0).abs() < 0.01);
    assert!((found[2].0.y - found[1].0.y - 12.0).abs() < 0.01);
    assert!((found[3].0.height - 10.0).abs() < 0.01);

    let (target_page, y) = translated.translator.destinations()["section.2"];
    assert_eq!(target_page, 1);
    assert!((y - 172.0).abs() < 0.01);

    let resolved = resolve_named_links(
        page,
        translated.translator.destinations(),
        2,
        &translated.resources,
    )
    .unwrap()
    .expect("links to resolve");
    assert_ne!(resolved.pdf_hash, page.pdf_hash);
    assert_eq!(resolved.visual_hash, page.visual_hash);
    let targets: Vec<&LinkTarget> = links(&resolved).into_iter().map(|(_, t)| t).collect();
    assert_eq!(targets[1], &LinkTarget::InternalPage { page: 1, y_pt: y });
    assert_eq!(targets[2], targets[1]);
    assert_eq!(targets[3], &LinkTarget::NamedDest("gone".to_owned()));

    // A destination beyond the available pages must stay unresolved.
    let truncated = resolve_named_links(
        page,
        translated.translator.destinations(),
        1,
        &translated.resources,
    );
    assert_eq!(truncated.unwrap(), None);

    translated.pages[0] = resolved;
    qpdf_check(&build_pdf(&translated, &[]), "links");
}

// ---------------------------------------------------------------------------
// §5.3 Embedded PDF figures
// ---------------------------------------------------------------------------

/// One-page vector PDF whose crop box is offset from the origin: red, with a green lower-left
/// quarter drawn through a nested form resource.
fn vector_figure() -> Vec<u8> {
    use pdf_writer::{Finish, Name, Pdf, Rect as PdfRect, Ref};
    let mut pdf = Pdf::new();
    let [catalog, pages, page, content, form] = [1, 2, 3, 4, 5].map(Ref::new);
    pdf.catalog(catalog).pages(pages);
    pdf.pages(pages).kids([page]).count(1);
    let mut writer = pdf.page(page);
    writer.parent(pages);
    writer.media_box(PdfRect::new(0.0, 0.0, 200.0, 200.0));
    writer.crop_box(PdfRect::new(50.0, 20.0, 150.0, 60.0));
    writer.contents(content);
    writer.resources().x_objects().pair(Name(b"Fx"), form);
    writer.finish();
    pdf.stream(content, b"1 0 0 rg 50 20 100 40 re f /Fx Do");
    pdf.form_xobject(form, b"0 1 0 rg 50 20 50 20 re f")
        .bbox(PdfRect::new(0.0, 0.0, 200.0, 200.0));
    pdf.finish()
}

#[test]
fn pdf_figures_register_embed_and_render_in_place() {
    let figure = vector_figure();
    let mut vfs = Vfs::new();
    vfs.mount_file("plot.pdf", figure.clone()).unwrap();

    // Scaled by two through the `pic_file` matrix, lower-left corner at (172, 520).
    let mut xdv = builder();
    xdv.bop(1);
    xdv.right4(pt_to_sp(100.0));
    xdv.down4(pt_to_sp(200.0));
    xdv.pic_file(1, [131_072, 0, 0, 131_072, 0, 0], 1, "plot.pdf");
    xdv.eop();
    let by_pic_file = translate(&xdv.into_bytes(), Some(&vfs));

    // The same placement as current graphicx emits it.
    let mut xdv = builder();
    xdv.bop(1);
    xdv.right4(pt_to_sp(100.0));
    xdv.down4(pt_to_sp(200.0));
    xdv.special("pdf:btrans");
    xdv.special("x:scale 2 2");
    xdv.special("pdf:image matrix 1.0 0.0 0.0 1.0 0.0 0.0 page 0 pagebox cropbox (./plot.pdf)");
    xdv.special("pdf:etrans");
    xdv.eop();
    let by_special = translate(&xdv.into_bytes(), Some(&vfs));

    for (name, translated) in [("pic-file", by_pic_file), ("pdf-image", by_special)] {
        let page = &translated.pages[0];
        let resource = translated.resources.image(image(page).image_id).unwrap();
        assert_eq!(resource.format, ImageFormat::PdfXObject);
        assert_eq!(resource.content_hash, ContentHash::hash_bytes(&figure));
        assert_eq!(
            (
                resource.intrinsic_size.width,
                resource.intrinsic_size.height
            ),
            (100.0, 40.0)
        );
        let bbox = page.items[0].bbox;
        for (actual, expected) in [
            (bbox.x, 172.0),
            (bbox.max_y(), 272.0),
            (bbox.width, 200.0),
            (bbox.height, 80.0),
        ] {
            assert!((actual - expected).abs() < 0.01, "{name}: {bbox:?}");
        }

        let mut session = session(&translated.resources, &[&figure]);
        let doc = document(&translated);
        session.initialize(&doc, &translated.resources).unwrap();
        let compacted = session
            .compact_in_place(&doc, &translated.resources)
            .unwrap()
            .to_vec();
        let live = build_pdf(&translated, &[&figure]);
        assert_eq!(live, build_pdf(&translated, &[&figure]), "deterministic");
        for (kind, pdf) in [("live", live), ("compact", compacted)] {
            qpdf_check(&pdf, &format!("{name}-{kind}"));
            let pixels = render(pdf);
            assert_pixel(&pixels, 180.0, 530.0, [0, 255, 0]);
            assert_pixel(&pixels, 360.0, 530.0, [255, 0, 0]);
            assert_pixel(&pixels, 180.0, 590.0, [255, 0, 0]);
            assert_pixel(&pixels, 180.0, 610.0, WHITE);
            assert_pixel(&pixels, 380.0, 530.0, WHITE);
        }
    }
}

#[test]
fn corrupt_and_multipage_figures_are_reported() {
    let mut xdv = builder();
    xdv.bop(1);
    xdv.special("pdf:image page 2 (broken.pdf)");
    xdv.special("pdf:image width 10bp");
    xdv.eop();
    let mut vfs = Vfs::new();
    let broken = b"%PDF-1.5\nnot really".to_vec();
    vfs.mount_file("broken.pdf", broken.clone()).unwrap();
    let translated = translate(&xdv.into_bytes(), Some(&vfs));
    assert_eq!(translated.warnings().len(), 2);

    let mut session = session(&translated.resources, &[&broken]);
    session
        .initialize(&document(&translated), &translated.resources)
        .unwrap();
    qpdf_check(session.full_bytes(), "broken-figure");
    let failures = session.image_failures(&translated.resources);
    assert_eq!(failures.len(), 1);
    assert!(failures[0].reason.contains("PDF figure"), "{failures:?}");
}

// ---------------------------------------------------------------------------
// §5.4 Unbalanced and hostile input
// ---------------------------------------------------------------------------

#[test]
fn unbalanced_state_closes_at_end_of_page() {
    let mut xdv = builder();
    xdv.bop(1);
    xdv.select_font(1);
    xdv.special("pdf:bcontent");
    xdv.special("pdf:code q 2 0 0 2 0 0 cm 0 0 9 9 re W n q");
    xdv.special("color push rgb 1 0 0");
    xdv.special("pdf:bann <</A<</URI(https://e.org)>>>>");
    text(&mut xdv, "broken");
    xdv.special("pdf:code 1 1 m 5 5 l");
    xdv.eop();
    xdv.bop(2);
    xdv.special("pdf:eann");
    xdv.special("color pop");
    xdv.special("pdf:econtent");
    xdv.special("pdf:code Q 3 3 l S");
    text(&mut xdv, "clean");
    xdv.eop();
    let translated = translate(&xdv.into_bytes(), None);

    assert_eq!(
        run_color(&translated.pages[0], "broken"),
        Color::rgb8(255, 0, 0)
    );
    assert_eq!(links(&translated.pages[0]).len(), 1);

    // The next page starts from a clean slate: ungrouped, unclipped, black, at its own position.
    let second = &translated.pages[1];
    assert_eq!(second.items.len(), 1);
    assert_eq!(run_color(second, "clean"), Color::BLACK);
    let x = runs(second)[0].origin.x;
    assert!((x - 72.0).abs() < 1e-9, "{x}");
    assert!(translated.warnings()[0].contains("closed at end of page"));
    qpdf_check(&build_pdf(&translated, &[]), "unbalanced");
}

#[test]
fn page_level_colors_continue_on_the_next_page() {
    let mut xdv = builder();
    xdv.bop(1);
    xdv.select_font(1);
    xdv.special("color push rgb 1 0 0");
    text(&mut xdv, "one");
    xdv.eop();
    xdv.bop(2);
    text(&mut xdv, "two");
    xdv.special("color pop");
    text(&mut xdv, "three");
    xdv.eop();
    let translated = translate(&xdv.into_bytes(), None);
    assert_eq!(
        run_color(&translated.pages[1], "two"),
        Color::rgb8(255, 0, 0)
    );
    assert_eq!(run_color(&translated.pages[1], "three"), Color::BLACK);
    assert_eq!(translated.warnings(), Vec::<&str>::new());
}

#[test]
fn stacks_are_bounded_and_stay_balanced_past_the_limit() {
    const DEPTH: usize = 400;
    let mut xdv = builder();
    xdv.bop(1);
    xdv.select_font(1);
    for _ in 0..DEPTH {
        xdv.special("pdf:bcontent");
        xdv.special("pdf:code q 1.001 0 0 1.001 0 0 cm 0 0 500 500 re W n");
        xdv.special("color push rgb 0 1 0");
    }
    xdv.special("pdf:code 0 0 5 5 re f");
    for _ in 0..DEPTH {
        xdv.special("color pop");
        xdv.special("pdf:code Q");
        xdv.special("pdf:econtent");
    }
    text(&mut xdv, "after");
    xdv.eop();
    let translated = translate(&xdv.into_bytes(), None);
    let page = &translated.pages[0];
    let last = page.items.last().unwrap();
    assert!(matches!(&last.kind, SceneKind::GlyphRun(run) if run.color == Color::BLACK));
    assert!(translated.warnings().iter().any(|w| w.contains("exceeds")));
    qpdf_check(&build_pdf(&translated, &[]), "deep");
}

#[test]
fn hostile_specials_never_panic_or_lose_the_page() {
    let huge = "9".repeat(400);
    let cases = [
        format!("pdf:code {huge} 0 0 {huge} 0 0 cm 0 0 {huge} 5 re B"),
        "pdf:code 900000000 0 0 900000000 0 0 cm 900000000 0 0 900000000 0 0 cm 9 9 9 9 re f"
            .to_owned(),
        "pdf:code 0 0 0 0 0 0 cm 0 0 5 5 re W n 0 0 5 5 re f".to_owned(),
        "pdf:code nan inf m l c v y re h S W n Q Q Q [ ( < / \\".to_owned(),
        "pdf:code [ -1 2 ] 0 d [ 0 0 ] 0 d -5 w 0 M 0 0 m 9 9 l S".to_owned(),
        "pdf:literal".to_owned(),
        "pdf:".to_owned(),
        "pdf:dest".to_owned(),
        "pdf:dest (é".to_owned(),
        "pdf:bann <</A<</URI(x".to_owned(),
        "pdf:ann width 1e400 <</A<</URI(x)>>>>".to_owned(),
        "pdf:pagesize width -1pt height 0pt".to_owned(),
        "papersize=nan,inf".to_owned(),
        "color push rgb nan 2 -1".to_owned(),
        "color".to_owned(),
        "pdf:btrans matrix 1 2 3".to_owned(),
        "x:scale".to_owned(),
        "x:rotate 1e9".to_owned(),
    ];
    for case in &cases {
        let translated = translate_specials(&[&[case, "pdf:code 1 1 2 2 re f"]]);
        assert_eq!(translated.pages.len(), 1, "{case}");
        qpdf_check(&build_pdf(&translated, &[]), "hostile");
    }
}

// ---------------------------------------------------------------------------
// Real XeTeX output
// ---------------------------------------------------------------------------

#[test]
fn real_tikz_and_hyperref_output_lowers_cleanly() {
    let mut vfs = Vfs::new();
    vfs.mount_file("fig.pdf", REAL_FIGURE.to_vec()).unwrap();
    let mut translated = translate(REAL_XDV, Some(&vfs));
    assert_eq!(translated.pages.len(), 2);
    assert_eq!(translated.warnings(), Vec::<&str>::new());
    let properties = translated.translator.document_properties();
    assert!(!properties.outline.is_empty());
    for item in &properties.outline {
        let Some(LinkTarget::NamedDest(name)) = &item.target else {
            panic!("{item:?}");
        };
        assert!(properties.destinations.contains_key(name), "{name}");
    }

    let page = &translated.pages[0];
    // XeTeX writes glyph arrays without source text here, so runs are identified by length.
    let is_run = |item: &SceneItem, glyphs: usize, color: Color| matches!(&item.kind, SceneKind::GlyphRun(r) if r.glyphs.len() == glyphs && r.color == color);
    let cyan = Color::cmyk(1.0, 0.0, 0.0, 0.0).unwrap();
    let has = |predicate: &dyn Fn(&SceneItem) -> bool| all_items(page).into_iter().any(predicate);
    assert!(has(&|item| is_run(item, 3, Color::rgb8(255, 0, 0))), "red");
    assert!(has(&|item| is_run(item, 2, cyan)), "cy");
    // `\draw[blue,thick,dashed,->]`
    assert!(has(&|item| matches!(
        &item.kind,
        SceneKind::Path(PathItem { stroke: Some(s), .. })
            if s.color == Color::rgb8(0, 0, 255) && s.dash_array == [2.98883, 2.98883]
    )));
    // `\filldraw[fill=red!30,draw=green!50!black]`
    assert!(has(&|item| matches!(
        &item.kind,
        SceneKind::Path(PathItem { fill: Some(f), stroke: Some(s), .. })
            if f.color == Color::rgb8(255, 179, 179) && s.color == Color::rgb8(0, 128, 0)
    )));
    // `\clip` in the rotated scope holds the orange disc.
    assert!(has(&|item| matches!(
        &item.kind,
        SceneKind::Group(group) if group.clip.is_some()
            && group.children.iter().any(|child| matches!(
                &child.kind,
                SceneKind::Path(PathItem { fill: Some(f), .. })
                    if f.color == Color::rgb8(255, 128, 0)
            ))
    )));
    // `\node[draw,rotate=45] at (3,0) {Rot}`: PGF closes and reopens `pdf:bcontent` inside `q`, so
    // the label only lands inside its frame if the state and coordinate stacks are kept apart.
    let frame = page
        .items
        .iter()
        .filter_map(|item| match &item.kind {
            SceneKind::Path(PathItem {
                fill: None,
                stroke: Some(_),
                commands,
            }) if commands.len() == 5 => Some(item.bbox),
            _ => None,
        })
        .next_back()
        .expect("label frame");
    let centre = |r: Rect| (r.x + r.width / 2.0, r.y + r.height / 2.0);
    let (fx, fy) = centre(frame);
    let label_in_frame = page.items.iter().any(|item| {
        let mut inner = Vec::new();
        walk(std::slice::from_ref(item), &mut inner);
        let (x, y) = centre(item.bbox);
        inner.into_iter().any(|i| is_run(i, 3, Color::Gray(0.0)))
            && (x - fx).abs() < 3.0
            && (y - fy).abs() < 3.0
    });
    assert!(label_in_frame, "no label inside {frame:?}");

    let destinations = translated.translator.destinations().clone();
    for page in &mut translated.pages {
        if let Some(resolved) =
            resolve_named_links(page, &destinations, 2, &translated.resources).unwrap()
        {
            *page = resolved;
        }
    }
    let targets: Vec<&LinkTarget> = links(&translated.pages[0])
        .into_iter()
        .map(|(_, target)| target)
        .collect();
    assert!(matches!(
        targets[0],
        LinkTarget::InternalPage { page: 1, .. }
    ));
    assert_eq!(
        targets[1],
        &LinkTarget::ExternalUri("https://example.org/a_(b)?width=3".to_owned())
    );
    assert!(matches!(
        links(&translated.pages[1])[0].1,
        LinkTarget::InternalPage { page: 0, .. }
    ));
    qpdf_check(&build_pdf(&translated, &[REAL_FIGURE]), "real");
}

/// `pgfplots` writes the data of a smooth surface as a stream inside `pdf:object`.
#[test]
fn smooth_pgfplots_surfaces_are_drawn() {
    let mut translator = XdvTranslator::default();
    let mut resources = ResourceRegistry::new();
    let mut resolver = TexAssetResolver::from_config(&TexBridgeConfig::default());
    let vfs = Vfs::new();
    let page = translator
        .push_bytes_with_resolver(
            include_bytes!("fixtures/smooth_surface.xdv"),
            &mut resources,
            Some(&vfs),
            Some(&mut resolver),
        )
        .unwrap()
        .remove(0);
    let shading = resolver
        .image_data()
        .values()
        .map(|bytes| String::from_utf8_lossy(bytes))
        .find(|pdf| pdf.contains("/ShadingType 5"))
        .expect("a picture of the surface");
    assert!(shading.contains("/Filter /ASCIIHexDecode"), "{shading}");
    assert!(shading.contains(">>stream\n"), "{shading}");

    let mut session = IncrementalPdfSession::new(PdfVersion::Pdf20, [7; 16]);
    for (&hash, bytes) in resolver.image_data() {
        session.provide_image_bytes(hash, bytes.to_vec());
    }
    let doc = DocumentScene {
        pages: vec![page],
        resources: resources.clone(),
        ..DocumentScene::default()
    };
    session.initialize(&doc, &resources).unwrap();
    let pixmap = render(session.full_bytes().to_vec());
    let colored = pixmap
        .pixels
        .chunks(4)
        .filter(|pixel| pixel[0].abs_diff(pixel[2]) > 100)
        .count();
    assert!(colored > 500, "{colored} coloured pixels");
}

/// The colour of the first thing on the page, if it covers the page.
fn background(page: &PageScene) -> Option<Color> {
    let SceneKind::Path(path) = &all_items(page).first()?.kind else {
        return None;
    };
    let size = page.size;
    let covers = path.commands.iter().any(
        |command| matches!(command, PathCmd::LineTo(at) if at.x >= size.width && at.y >= size.height),
    );
    path.fill.as_ref().filter(|_| covers).map(|fill| fill.color)
}

#[test]
fn page_background_colours_last_until_they_change() {
    let pages: [&[&str]; 6] = [
        &[],
        &["background rgb 1 0 0"],
        &["pdf:bcolor [0 0 1]", "pdf:ecolor"],
        &["pdf:bgcolor [0 1 0]"],
        &["background gray 1"],
        &["background rgb 1 0 0", "background \"newpath clip"],
    ];
    let translated = translate_specials(&pages);
    assert_eq!(translated.warnings(), [""; 0]);
    let colors: Vec<_> = translated.pages.iter().map(background).collect();
    let red = Some(Color::rgb8(255, 0, 0));
    assert_eq!(colors[..3], [None, red, red]);
    assert_eq!(colors[3], Some(Color::rgb8(0, 255, 0)));
    assert_eq!(colors[5], None);
    assert_eq!(colors[4], Some(Color::gray(1.0).unwrap()));
}

#[test]
fn pages_are_turned_as_a_viewer_shows_them() {
    let link = "pdf:ann width 20bp height 10bp <</Subtype/Link/A<</S/URI/URI(http://x)>>>>";
    let page = |angle: i32| {
        let turn = format!("pdf:put @thispage <</Rotate {angle}>>");
        let translated = translate_specials(&[&[
            "pdf:pagesize width 100bp height 200bp",
            &turn,
            "pdf:literal direct 10 20 30 40 re f",
            "pdf:dest (a) [@thispage /XYZ 0 150 null]",
            link,
        ]]);
        assert_eq!(translated.warnings(), [""; 0]);
        let page = &translated.pages[0];
        let top = translated.translator.destinations()["a"].1;
        let area = |item: &SceneItem| {
            let Rect {
                x,
                y,
                width,
                height,
            } = item.bbox;
            [x, y, width, height].map(|value| value.round() as i32)
        };
        let items = [area(&page.items[0]), area(&page.items[1])];
        let size = (page.size.width.round(), page.size.height.round());
        (size, items[0], links(page)[0].0.width.round(), top)
    };
    // From the bottom left, the rectangle is 10 points to the right and 20 up.
    assert_eq!(page(0), ((100.0, 200.0), [10, 140, 30, 40], 20.0, 50.0));
    assert_eq!(page(90), ((200.0, 100.0), [20, 10, 40, 30], 10.0, 0.0));
    assert_eq!(page(-90), ((200.0, 100.0), [140, 60, 40, 30], 10.0, 0.0));
    assert_eq!(page(180), ((100.0, 200.0), [60, 20, 30, 40], 20.0, 150.0));
}

/// Files from `latex` say so in their first bytes, and dvips puts their pages on A4 paper.
#[test]
fn dvi_files_are_read_as_dvips_does() {
    let mut xdv = XdvBuilder::new();
    xdv.preamble(2, "latex");
    xdv.bop(1).set_rule(pt_to_sp(10.0), pt_to_sp(20.0));
    xdv.special("ps: gsave 1 0 0 setrgbcolor").eop();
    xdv.bop(2).special("papersize=100bp,200bp").eop();
    xdv.post();
    let translated = translate(&xdv.into_bytes(), None);
    let [first, second] = translated.pages.as_slice() else {
        panic!("two pages");
    };
    assert!((first.size.width - 595.0).abs() < 1.0, "{:?}", first.size);
    assert!((first.size.height - 842.0).abs() < 1.0, "{:?}", first.size);
    assert!((second.size.width - 100.0).abs() < 0.1, "{:?}", second.size);
    // Without the files of dvips, this is said, and the rest of the page stays.
    let warnings = translated.warnings();
    assert!(
        warnings.iter().any(|w| w.contains("PostScript")),
        "{warnings:?}"
    );
    assert!(!first.items.is_empty());
}

/// Whatever is left out and matters to a reader is reported, once per document.
#[test]
fn left_out_specials_and_annotations_are_reported_once() {
    let specials = [
        "pdf:ann @text1 width 80bp height 12bp << /Subtype/Widget/FT/Tx >>",
        "pdf:ann width 12bp height 12bp <</Type/Annot/Subtype/Widget/A<</S/URI/URI(x)>>>>",
        "pdf:put @catalog <</AcroForm @aform /PageMode /UseNone>>",
        "pdf:annot width 1in height 1in << /Subtype /Text /Contents (note) >>",
        "pdf:ann width 1in height 1in << /Subtype /FileAttachment >>",
        "pdf:bann<</Type/Annot/Subtype/Link/A<</F(x.txt)/S/Launch>>>>",
        "pdf:eann",
        "pdf:out 1 <</Title(One)/A<</S/Named/N/GoBack>>>>",
        "pdf:outline 1 <</Name(Two)>>",
        "pdf:docinfo<</Title(\\376\\377\\000T)/Producer(me)>>",
        "pdf:put @pages <</Rotate 90>>",
        "pdf:docview <</PageLabels<</Kids[@a]>>>>",
        "pdf:put @catalog <</OCProperties<<>>>>",
        "background cmyk 0 0 0.2 0",
        "ps: 1 0 0 setrgbcolor",
        "PST: tx@Dict begin end",
        "PSfile=figure.eps llx=0",
        "html:<a href=\"x\">",
        "landscape",
        "pn 8",
        "x:renderingmode 1",
        "pdf:frobnicate 1",
        "frobnicate:now 2",
    ];
    let translated = translate_specials(&[&specials, &specials]);
    let warnings = translated.translator.warnings();
    assert!(warnings.iter().all(|warning| warning.page_index == 0));
    assert_eq!(
        translated.warnings(),
        [
            "form fields are not supported yet",
            "PDF comments and notes are not supported yet",
            "attached files are not embedded",
            "links and bookmarks that open other files or run actions are not clickable",
            "ignored a malformed PDF bookmark",
            "of the PDF document information, only the title, author, subject, keywords and creator are written",
            "the rotation of all pages at once is not applied",
            "PDF page labels in an unknown form are not written; viewers number the pages from 1",
            "PDF layers are not supported; all layers are always shown",
            "PostScript specials, as used by PSTricks, are not supported",
            "the PostScript figure `figure.eps` cannot be read",
            "links of hyperref's `hypertex` driver are not supported",
            "the `landscape` special is not supported; the page is not turned",
            "emTeX and tpic line drawing specials, as used by eepic, are not drawn",
            "ignored the unsupported special `x:renderingmode`",
            "ignored the unsupported special `pdf:frobnicate`",
            "ignored the unsupported special `frobnicate:`",
        ]
    );
}

#[test]
fn specials_without_a_visible_effect_are_not_reported() {
    let translated = translate_specials(&[&[
        "src:12 main.tex",
        "dvipdfmx:config C 0x0010",
        "pdf:docview<</OpenAction[@page1/FitH]/PageMode/UseOutlines>>",
        "pdf:docview <</PageLabels<</Nums[0<</S/r>>1<</S/D>>]>>>>",
        "pdf:out [-] 1 <</Title(One)/A<</S/GoTo/D(section.1)>>>>",
        "pdf:ann width 3bp height 3bp <</Ff 65537/FT/Btn/Subtype/Widget/T (pbs@ARFix@1)>>",
        "pdf:ann width 3bp height 3bp <</Subtype/Link/A<</S/Named/N/GoBack>>>>",
        "pdf:docinfo<</Title(\\376\\377)/Subject()/Creator(LaTeX)/Keywords()>>",
        "pdf:majorversion 1",
        "pdf:minorversion 5",
        "pdf:mapline ptmr8r Times-Roman <ptmr8a.pfb",
        "pdf:tounicode UTF8-UCS2",
        "pdf:obj @a []",
        "pdf:put @a 1",
        "pdf:close @a",
        "pdf:names /Dests [(a) @a]",
        "pdf:put @catalog <</PageMode/UseOutlines/Lang(en)>>",
        "background gray 1",
        "pdf:put @thispage <</Trans<</S/R>>>>",
        "x:fontmapline x y",
        "pdf:ann width 1in height 1in <</Subtype/Link/A<</S/URI/URI(http://x.example)>>>>",
    ]]);
    assert_eq!(translated.warnings(), Vec::<&str>::new());
}

/// The frames that `hyperref` draws around links are annotation borders.
#[test]
fn link_frames_come_from_the_annotation_dictionary() {
    let link = |entries: &str| {
        let special = format!("pdf:ann width 1in height 1in <<{entries}/A<</S/URI/URI(x)/D(d)>>>>");
        let translated = translate_specials(&[&[&special]]);
        all_items(&translated.pages[0])
            .into_iter()
            .find_map(|item| match &item.kind {
                SceneKind::LinkAnnotation(link) => Some(link.border.clone()),
                _ => None,
            })
            .expect("a link")
    };
    let frame = link("/Border[0 0 1]/H/I/C[0 1 1]").unwrap();
    assert_eq!(frame.color, Color::rgb8(0, 255, 255));
    assert_eq!((frame.width_pt, frame.underline), (1.0, false));
    assert!(frame.dash.is_empty());
    assert_eq!(
        link("/Border[0 0 2 [3 1]]/C[1 0 0]").unwrap().dash,
        [3.0, 1.0]
    );
    let underline = link("/BS<</S/U/W 1.5>>/C[1 0 0]").unwrap();
    assert_eq!((underline.width_pt, underline.underline), (1.5, true));
    assert_eq!(link("/BS<</S/D/W 1>>/C[1 0 0]").unwrap().dash, [3.0]);
    for none in [
        "/Border[0 0 0]/C[0 1 1]",
        "/Border[0 0 1]",
        "/Border[0 0 1]/C[]",
        "/BS<</W 0>>/C[1 0 0]",
        "",
    ] {
        assert_eq!(link(none), None, "{none}");
    }

    // Lines of text in a `pdf:bann` have the frame too.
    let mut xdv = builder();
    xdv.bop(1);
    xdv.special("pdf:bann<</Subtype/Link/Border[0 0 1]/C[1 0 0]/A<</S/URI/URI(x)>>>>");
    text(&mut xdv, "one");
    xdv.special("pdf:eann");
    xdv.eop();
    xdv.post();
    let translated = translate(&xdv.into_bytes(), None);
    assert!(all_items(&translated.pages[0]).iter().any(
        |item| matches!(&item.kind, SceneKind::LinkAnnotation(link) if link.border.is_some())
    ));
}
