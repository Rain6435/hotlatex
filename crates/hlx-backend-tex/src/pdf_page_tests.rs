#![allow(clippy::unwrap_used, clippy::expect_used)]

use hlx_scene::{BlendMode, Color, LinkTarget, SceneItem};

use super::*;
use crate::backend::TexBridgeConfig;
use hlx_span::SpanId;

/// A page as pdfTeX writes it: object 3 with the content 2, and `others`.
fn page_file(content: &str, entries: &str, others: &str) -> Vec<u8> {
    let length = content.len();
    format!(
        "2 0 obj\n<<\n/Length {length}\n>>\nstream\n{content}\nendstream\nendobj\n{others}\
         1 0 obj\n<< /XObject << /Im1 7 0 R /Fm1 8 0 R >> >>\nendobj\n\
         3 0 obj\n<<\n/Type /Page\n/Contents 2 0 R\n/Resources 1 0 R\n\
         /MediaBox [0 0 200 100]\n{entries}>>\nendobj\n"
    )
    .into_bytes()
}

struct Reader {
    pages: PdfPageTranslator,
    resources: ResourceRegistry,
    resolver: TexAssetResolver,
    vfs: Vfs,
}

impl Reader {
    fn new() -> Self {
        let config = TexBridgeConfig {
            allow_system_tex_search: false,
            ..TexBridgeConfig::default()
        };
        Self {
            pages: PdfPageTranslator::new(),
            resources: ResourceRegistry::new(),
            resolver: TexAssetResolver::from_config(&config),
            vfs: Vfs::new(),
        }
    }

    fn try_page(&mut self, pdf: &[u8], info: &str) -> Result<PageScene, TexBridgeError> {
        let mut surroundings = Surroundings {
            resources: &mut self.resources,
            resolver: &mut self.resolver,
            vfs: &self.vfs,
        };
        self.pages.push_page(pdf, info, &mut surroundings)
    }

    fn page(&mut self, pdf: &[u8], info: &str) -> PageScene {
        self.try_page(pdf, info).unwrap()
    }

    fn warnings(&self) -> String {
        let warnings = self.pages.warnings().iter();
        warnings.map(|found| format!("{found:?}\n")).collect()
    }
}

fn rect(item: &SceneItem) -> [f64; 4] {
    let area = item.bbox;
    [area.min_x(), area.min_y(), area.max_x(), area.max_y()]
}

#[test]
fn rules_get_scene_coordinates() {
    let mut reader = Reader::new();
    let pdf = page_file("q 1 0 0 rg 10 20 30 5 re f Q", "", "");
    let page = reader.page(&pdf, "P\t3\n");
    assert_eq!((page.size.width, page.size.height), (200.0, 100.0));
    assert_eq!(page.items.len(), 1);
    assert_eq!(rect(&page.items[0]), [10.0, 75.0, 40.0, 80.0]);
    assert_eq!(reader.warnings(), "");
}

#[test]
fn forms_are_followed_and_images_become_pictures() {
    let image = "7 0 obj\n<< /Subtype /Image /Width 1 /Height 1 /BitsPerComponent 8 \
                 /ColorSpace /DeviceGray /Length 1 >>\nstream\n(\nendstream\nendobj\n";
    let form = "8 0 obj\n<< /Subtype /Form /BBox [0 0 50 50] /Matrix [1 0 0 1 100 0] \
                /Length 14 >>\nstream\n1 1 5 5 re f  \nendstream\nendobj\n";
    let mut reader = Reader::new();
    let content = "q 40 0 0 20 10 10 cm /Im1 Do Q /Fm1 Do";
    let page = reader.page(&page_file(content, "", &format!("{image}{form}")), "P\t3\n");
    let [picture, group] = page.items.as_slice() else {
        panic!("{:?}", page.items);
    };
    assert_eq!(rect(picture), [10.0, 70.0, 50.0, 90.0]);
    assert_eq!(rect(group), [101.0, 94.0, 106.0, 99.0]);
    assert_eq!(reader.warnings(), "");
}

#[test]
fn text_beside_a_shading_is_reported() {
    let form = "8 0 obj\n<< /Subtype /Form /BBox [0 0 50 50] /Length 26 >>\nstream\n\
                /S sh BT /F1 9 Tf (a)Tj ET\nendstream\nendobj\n";
    let mut reader = Reader::new();
    let page = reader.page(&page_file("/Fm1 Do", "", form), "P\t3\n");
    assert_eq!(page.items.len(), 1);
    assert!(reader.warnings().contains("is not drawn"));
}

#[test]
fn links_and_their_targets_are_read() {
    let others = "4 0 obj\n<< /Type /Annot /Subtype /Link /Border[0 0 0] /Rect [10 10 30 20] \
                  /A << /S /GoTo /D (a\\)b) >> >>\nendobj\n\
                  5 0 obj\n<< /D [3 0 R /XYZ 10 60 null] >>\nendobj\n";
    let mut reader = Reader::new();
    let pdf = page_file("", "/Annots [ 4 0 R ]\n", others);
    let page = reader.page(&pdf, "P\t3\nD\t5\ta\\)b\n");
    let SceneKind::LinkAnnotation(link) = &page.items[0].kind else {
        panic!("{:?}", page.items);
    };
    let LinkTarget::NamedDest(name) = &link.target else {
        panic!("{:?}", link.target);
    };
    assert_eq!(name, "a)b");
    assert_eq!(rect(&page.items[0]), [10.0, 80.0, 30.0, 90.0]);
    assert_eq!(reader.pages.destinations().get("a)b"), Some(&(0, 40.0)));
}

#[test]
fn magnified_pages_are_not_one_group() {
    let mut reader = Reader::new();
    let pdf = page_file(
        "2 0 0 2 0 0 cm 10 20 30 5 re f q 0 1 -1 0 40 0 cm 0 0 5 5 re f Q",
        "",
        "",
    );
    let page = reader.page(&pdf, "P\t3\n");
    assert_eq!(page.items.len(), 2);
    assert_eq!(rect(&page.items[0]), [20.0, 50.0, 80.0, 60.0]);
    assert_eq!(rect(&page.items[1]), [70.0, 90.0, 80.0, 100.0]);

    let glyph = PositionedGlyph {
        glyph_id: 1,
        x_advance: 5.0,
        x_offset: 0.0,
        y_offset: 0.0,
        unicode_cluster: "a".to_owned(),
    };
    let run = SceneKind::GlyphRun(GlyphRun {
        font: hlx_scene::FontId(0),
        font_size_pt: 10.0,
        color: Color::BLACK,
        origin: Point { x: 10.0, y: 20.0 },
        glyphs: vec![glyph],
    });
    let area = Rect::new(10.0, 12.0, 5.0, 10.0).unwrap();
    let item = SceneItem::new(hlx_scene::ItemId(1), area, SpanId::DETACHED, None, run).unwrap();
    let bigger = magnify(
        item,
        Transform2D::new([2.0, 0.0, 0.0, 2.0, 0.0, -100.0]).unwrap(),
    );
    assert_eq!(rect(&bigger), [20.0, -76.0, 30.0, -56.0]);
    let SceneKind::GlyphRun(run) = bigger.kind else {
        panic!("{bigger:?}");
    };
    assert_eq!((run.font_size_pt, run.glyphs[0].x_advance), (20.0, 10.0));
    assert_eq!((run.origin.x, run.origin.y), (20.0, -60.0));
}

#[test]
fn text_without_metrics_is_reported_and_not_drawn() {
    let mut reader = Reader::new();
    let pdf = page_file("BT /F1 10 Tf 5 5 Td [(ab)]TJ ET", "", "");
    let page = reader.page(&pdf, "P\t3\nF\t1\tnosuchfont\t\t\t0\t1000\n");
    assert_eq!(page.items.len(), 0);
    assert!(reader.warnings().contains("nosuchfont"));
}

#[test]
fn files_without_a_finished_page_are_an_error() {
    let mut reader = Reader::new();
    assert!(reader.try_page(b"", "P\t3\n").is_err());
    assert!(reader.try_page(&page_file("", "", ""), "").is_err());
    // Neither do damaged files make the reader stop.
    let whole = page_file("q 1 0 0 1 (a) << [ BT /F1 Tf [(x)-1", "", "");
    for end in 0..whole.len() {
        let _ = Reader::new().try_page(&whole[..end], "P\t3\nO\t9\t<<\nD\t2\t(\n");
    }
}

#[test]
fn the_end_of_the_file_has_the_bookmarks_and_information() {
    let mut reader = Reader::new();
    // An action that was written along with a page is still there at the end.
    let action = "12 0 obj\n<< /S /GoTo /D (section.1) >>\nendobj\n";
    reader.page(&page_file("", "", action), "P\t3\n");
    reader.pages.push_end(
        b"20 0 obj\n(\\376\\377\\000\\334)\nendobj\n21 0 obj\n(Two)\nendobj\n\
          14 0 obj\n<< /Title 21 0 R /A << /S /Launch >> /Parent 13 0 R /Next 13 0 R >>\nendobj\n\
          13 0 obj\n<< /Title 20 0 R /A 12 0 R /First 14 0 R /Count 1 >>\nendobj\n\
          15 0 obj\n<< /First 13 0 R /Count 1 >>\nendobj\n\
          16 0 obj\n<< /Type /Catalog /Outlines 15 0 R /PageMode/UseOutlines /AcroForm 9 0 R\n\
          /PageLabels << /Nums [0 << /S /r >> ] >> >>\nendobj\n\
          17 0 obj\n<< /Title (T) /Producer (p) /PTEX.Fullbanner (b) /CreationDate (D:1) >>\nendobj\n",
    );
    let properties = reader
        .pages
        .document()
        .properties(&DestinationTable::new(), &Arc::default());
    let bookmarks: Vec<_> = properties
        .outline
        .iter()
        .map(|item| (item.title.as_str(), item.level, item.open))
        .collect();
    // The bookmarks lead in a circle here, which ends.
    assert_eq!(bookmarks, [("\u{dc}", 0, true), ("Two", 1, false)]);
    let target = LinkTarget::NamedDest("section.1".to_owned());
    assert_eq!(properties.outline[0].target, Some(target));
    assert_eq!(properties.outline[1].target, None);
    assert_eq!(properties.info.title.as_deref(), Some("T"));
    assert_eq!(properties.page_labels.len(), 1);
    assert!(properties.show_outline);
    let warnings = reader.warnings();
    assert!(warnings.contains("form fields") && warnings.contains("run actions"));
    assert_eq!(warnings.lines().count(), 2, "{warnings}");
}

#[test]
fn references_are_linked_outside_of_strings() {
    assert_eq!(
        link_references("<</A 12 0 R/B[1 0 R 2 0 RG] /C (3 0 R)/D5 0 R>>"),
        "<</A @o12/B[@o1 2 0 RG] /C (3 0 R)/D5 0 R>>"
    );
}

#[test]
fn stream_data_may_look_like_the_end_of_a_stream() {
    let mut source: &[u8] =
        b"1 0 obj <</Length 13>> stream\nendstream (1)\nendstream endobj 2 0 obj 7 endobj";
    let object = next_object(&mut source).unwrap();
    assert_eq!(
        (object.number, object.data),
        (1, Some(&b"endstream (1)"[..]))
    );
    let object = next_object(&mut source).unwrap();
    assert_eq!((object.number, object.value), (2, &b"7"[..]));
    assert!(next_object(&mut source).is_none());
}

#[test]
fn colours_reach_the_text_state() {
    let mut reader = Reader::new();
    reader.page(&page_file("1 0 0 rg", "", ""), "P\t3\n");
    let next = reader.page(&page_file("0 0 1 1 re f", "", ""), "P\t3\n");
    let SceneKind::Path(path) = &next.items[0].kind else {
        panic!("{:?}", next.items);
    };
    assert_eq!(
        path.fill.as_ref().map(|fill| fill.color),
        Some(Color::BLACK)
    );
}

#[test]
fn forms_that_multiply_are_cut_off() {
    // Each of the twelve forms uses the one before ten times.
    let mut forms = String::from(
        "20 0 obj\n<< /Subtype /Form /BBox [0 0 9 9] /Length 12 >>\nstream\n\
         1 1 1 1 re f\nendstream\nendobj\n",
    );
    for number in 21..32 {
        let uses = "/Fm1 Do ".repeat(10);
        forms += &format!(
            "{number} 0 obj\n<< /Subtype /Form /BBox [0 0 9 9] /Resources << /XObject \
             << /Fm1 {} 0 R >> >> /Length {} >>\nstream\n{uses}\nendstream\nendobj\n",
            number - 1,
            uses.len()
        );
    }
    forms += "8 0 obj\n<< /Subtype /Form /BBox [0 0 9 9] /Length 7 /Resources << /XObject \
              << /Fm1 31 0 R >> >> >>\nstream\n/Fm1 Do\nendstream\nendobj\n";
    let mut reader = Reader::new();
    reader.page(&page_file("/Fm1 Do", "", &forms), "P\t3\n");
    assert!(reader.warnings().contains("too many forms"));
    // The next page starts anew.
    let next = reader.page(&page_file("1 1 5 5 re f", "", ""), "P\t3\n");
    assert_eq!(next.items.len(), 1);
}

#[test]
fn text_in_a_form_inside_a_form_with_a_shading_is_reported() {
    let forms = "8 0 obj\n<< /Subtype /Form /BBox [0 0 50 50] /Resources << /XObject \
                 << /Fm2 9 0 R >> >> /Length 14 >>\nstream\n/S sh /Fm2 Do \nendstream\nendobj\n\
                 9 0 obj\n<< /Subtype /Form /BBox [0 0 50 50] /Resources << /Font << /F1 30 0 R >> \
                 >> /Length 21 >>\nstream\nBT /F1 9 Tf (a)Tj ET \nendstream\nendobj\n";
    let mut reader = Reader::new();
    reader.page(&page_file("/Fm1 Do", "", forms), "P\t3\n");
    assert!(reader.warnings().contains("is not drawn"));
}

#[test]
fn text_that_cannot_be_drawn_is_reported() {
    for (content, warning) in [
        ("BT /Foo 9 Tf (a)Tj ET", "not one of TeX's"),
        ("BT (a)' ET", "begins a new line"),
        ("3 Tr BT (a)Tj ET", "invisible"),
        ("1 Tr BT (a)Tj ET", "stroked"),
    ] {
        let mut reader = Reader::new();
        reader.page(&page_file(content, "", ""), "P\t3\n");
        let warnings = reader.warnings();
        assert!(warnings.contains(warning), "{content}: {warnings}");
    }
}

/// A page with the graphics state `G`, which is object 9.
fn page_with_state(content: &str, state: &str) -> Vec<u8> {
    let image = "7 0 obj\n<< /Subtype /Image /Width 2 /Height 1 /BitsPerComponent 8 \
                 /ColorSpace /DeviceGray /Length 2 >>\nstream\n((\nendstream\nendobj\n";
    let file = page_file(content, "", &format!("{image}{state}"));
    let file = String::from_utf8(file).unwrap();
    let resources = "1 0 obj\n<< /ExtGState << /G 9 0 R >> ";
    file.replace("1 0 obj\n<< ", resources).into_bytes()
}

#[test]
fn images_keep_their_soft_mask() {
    let state = "9 0 obj\n<< /SMask << /S /Luminosity /G 10 0 R >> >>\nendobj\n\
                 10 0 obj\n<< /Subtype /Form /BBox [0 0 50 50] /Length 12 >>\nstream\n\
                 1 1 5 5 re f\nendstream\nendobj\n";
    let content = "/G gs q 40 0 0 20 10 10 cm /Im1 Do Q";
    let mut reader = Reader::new();
    let page = reader.page(&page_with_state(content, state), "P\t3\n");
    assert_eq!(page.items.len(), 1);
    let pictures: Vec<_> = reader.resolver.image_data().values().collect();
    assert_eq!(pictures.len(), 1);
    let picture = String::from_utf8_lossy(pictures[0]);
    assert!(picture.contains("/G gs") && picture.contains("/Luminosity"));
    assert!(picture.contains("1 1 5 5 re f"));
    assert_eq!(reader.warnings(), "");
}

#[test]
fn a_graphics_state_that_comes_later_is_reported() {
    let mut reader = Reader::new();
    reader.page(&page_with_state("/G gs 1 1 5 5 re f", ""), "P\t3\n");
    assert!(reader.warnings().contains("not defined yet"));
}

/// A form that fills two squares, with `entries` in its dictionary.
fn squares(entries: &str) -> String {
    let content = "1 1 5 5 re f 2 2 5 5 re f";
    format!(
        "8 0 obj\n<< /Subtype /Form /BBox [0 0 50 50] {entries} /Length {} >>\nstream\n{content}\n\
         endstream\nendobj\n",
        content.len()
    )
}

#[test]
fn transparency_groups_become_layers() {
    let state = "1 0 obj\n<< /XObject << /Fm1 8 0 R >> /ExtGState << /a << /ca .5 /CA .5 /BM \
                 [/Unknown /Multiply] >> >> >>\nendobj\n";
    let draw = |form: String| {
        let mut reader = Reader::new();
        let pdf = page_file("q /a gs /Fm1 Do Q 0 0 9 9 re f", "", &form);
        // The last object with a number counts.
        let end = find(&pdf, b"3 0 obj").unwrap();
        let pdf = [&pdf[..end], state.as_bytes(), &pdf[end..]].concat();
        let page = reader.page(&pdf, "P\t3\n");
        assert_eq!(reader.warnings(), "");
        let [SceneItem { kind, .. }, rest] = page.items.as_slice() else {
            panic!("{:?}", page.items);
        };
        assert!(matches!(rest.kind, SceneKind::Path(_)), "Q ends the state");
        let SceneKind::Group(group) = kind else {
            panic!("{kind:?}");
        };
        group.clone()
    };
    let is_plain = |items: &[SceneItem]| {
        let mut kinds = items.iter().map(|item| &item.kind);
        kinds.all(|kind| matches!(kind, SceneKind::Path(_)))
    };

    let group = draw(squares("/Group << /S /Transparency /I true >>"));
    assert_eq!(group.opacity, 0.5);
    let expected = Compositing {
        blend_mode: BlendMode::Multiply,
        isolated: true,
        knockout: false,
        grouped: true,
    };
    assert_eq!(group.compositing, expected);
    assert!(group.clip.is_some() && group.children.len() == 2);
    assert!(is_plain(&group.children), "the state begins anew");

    // Without a group, each square has the opacity.
    let form = draw(squares(""));
    assert!(!form.is_layer() && form.children.len() == 2);
    for child in &form.children {
        let SceneKind::Group(square) = &child.kind else {
            panic!("{child:?}");
        };
        assert_eq!((square.opacity, square.children.len()), (0.5, 1));
        assert_eq!(square.compositing.blend_mode, BlendMode::Multiply);
    }
}

/// The text and the glyphs of each run.
fn runs(page: &PageScene) -> Vec<(String, Vec<u32>, f32)> {
    let runs = page.items.iter().filter_map(|item| match &item.kind {
        SceneKind::GlyphRun(run) => Some(run),
        _ => None,
    });
    runs.map(|run| {
        let glyphs = run.glyphs.iter().map(|glyph| glyph.glyph_id).collect();
        (run.unicode_text(), glyphs, run.font_size_pt)
    })
    .collect()
}

#[test]
fn fonts_of_luatex_have_two_bytes_for_each_glyph() {
    let mut reader = Reader::new();
    let font = include_bytes!("../../hlx-backend/assets/DejaVuSerif.ttf");
    reader.vfs.mount_file("f.ttf", font.to_vec()).unwrap();
    let info = "P\t3\nW\t1\tf.ttf\t0\t1000\t0\nG\t1\t36\t7220\t0041\nG\t1\t37\t7350\t\n\
                G\t1\t38\t7650\t00660069\nG\t1\t39\t8020\tD835DC4E\n";
    let content = "BT /F1 10 Tf 1 0 0 1 20 50 Tm [<00240026>-900<0027>]TJ ET";
    let page = reader.page(&page_file(content, "", ""), info);
    let expected = [
        ("Afi".to_owned(), vec![36, 38], 10.0),
        ("\u{1D44E}".to_owned(), vec![39], 10.0),
    ];
    assert_eq!(runs(&page), expected);
    let first = rect(&page.items[0]);
    let second = rect(&page.items[1]);
    assert!((first[0] - 20.0).abs() < 1e-6 && (first[2] - 34.87).abs() < 1e-3);
    assert!((second[0] - 43.87).abs() < 1e-3, "{second:?}");
    assert_eq!(reader.warnings(), "");
}

#[test]
fn a_replacement_text_belongs_to_the_first_glyph() {
    let mut reader = Reader::new();
    let font = include_bytes!("../../hlx-backend/assets/DejaVuSerif.ttf");
    reader.vfs.mount_file("f.ttf", font.to_vec()).unwrap();
    let info = "P\t3\nW\t1\tf.ttf\t0\t1000\t0\nG\t1\t36\t7220\t0041\n";
    let content = "BT /F1 10 Tf <0024>Tj ET /Span<</ActualText<FEFF0928093F>>>BDC q BT /F1 10 Tf \
                   [<0024> -900 <0024>]TJ ET Q EMC /Artifact BMC EMC \
                   BT /F1 10 Tf <0024>Tj ET /Span<</ActualText(b)>>BDC BT /F1 10 Tf <0024>Tj ET \
                   BT /F1 10 Tf <0024>Tj ET EMC /Span<</ActualText(out)>>BDC /P BMC \
                   /Span<</ActualText(in)>>BDC BT /F1 10 Tf <00240024>Tj ET EMC EMC EMC";
    let page = reader.page(&page_file(content, "", ""), info);
    let texts: Vec<String> = runs(&page).into_iter().map(|(text, ..)| text).collect();
    assert_eq!(texts, ["A", "\u{928}\u{93F}", "A", "A", "A", "out"]);
}

#[test]
fn fonts_that_lua_draws_are_reported() {
    let mut reader = Reader::new();
    let content = "BT /F1 10 Tf <24>Tj ET";
    let page = reader.page(&page_file(content, "", ""), "P\t3\nU\t1\tmine\n");
    assert!(page.items.is_empty());
    assert!(
        reader
            .warnings()
            .contains("`mine` is drawn by a program in Lua")
    );
}
