//! Loads fonts named in XDV from synthetic font files mounted in the project.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fmt::Write as _;

use hlx_backend_tex::{TexAssetResolver, TexBridgeConfig, XdvBuilder, XdvTranslator};
use hlx_pdf_inc::{ExportConfig, IncrementalPdfSession, PdfVersion};
use hlx_render::IncrementalPdfRenderer;
use hlx_scene::{DocumentScene, GlyphRun, ResourceRegistry, SceneItem, SceneKind};
use hlx_vfs::Vfs;
use ttf_parser::{Face, GlyphId};

/// Ten TeX points in DVI units.
const SIZE: i32 = 10 * 65_536;
const PT_PER_SP: f64 = 72.0 / 72.27 / 65_536.0;
const ONE: i32 = 1 << 20;

/// Type 1 encryption with a zero prefix, as `eexec` and charstrings use it.
fn encrypt(plain: &[u8], mut key: u16) -> Vec<u8> {
    [&[0; 4], plain]
        .concat()
        .into_iter()
        .map(|byte| {
            let cipher = byte ^ (key >> 8) as u8;
            key = (u16::from(cipher).wrapping_add(key))
                .wrapping_mul(52_845)
                .wrapping_add(22_719);
            cipher
        })
        .collect()
}

/// Charstring of a filled box `width` wide and `height` tall that starts at the origin.
fn box_charstring(advance: i32, width: i32, height: i32) -> Vec<u8> {
    let mut out = Vec::new();
    let mut operator = |operands: &[i32], operator: &[u8]| {
        for value in operands {
            out.push(255);
            out.extend(value.to_be_bytes());
        }
        out.extend(operator);
    };
    operator(&[0, advance], &[13]); // hsbw
    operator(&[0, 0], &[21]); // rmoveto
    operator(&[width], &[6]); // hlineto
    operator(&[height], &[7]); // vlineto
    operator(&[-width], &[6]);
    operator(&[], &[9]); // closepath
    operator(&[], &[14]); // endchar
    out
}

/// PFB font with a wide box `A` and a narrow, tall box `Gamma`, encoded at 65 and 0.
fn boxes_pfb() -> Vec<u8> {
    let clear = "%!PS-AdobeFont-1.0: Boxes 1.0\n\
        11 dict begin\n\
        /FontInfo 3 dict dup begin /Notice (Test font) readonly def end readonly def\n\
        /FontName /Boxes def\n\
        /PaintType 0 def\n/FontType 1 def\n\
        /FontMatrix [0.001 0 0 0.001 0 0] readonly def\n\
        /Encoding 256 array\n0 1 255 {1 index exch /.notdef put} for\n\
        dup 0 /Gamma put\ndup 65 /A put\nreadonly def\n\
        /FontBBox {0 0 700 900} readonly def\n\
        currentdict end\ncurrentfile eexec\n";
    let mut private = b"dup /Private 8 dict dup begin\n\
        /RD {string currentfile exch readstring pop} executeonly def\n\
        /ND {noaccess def} executeonly def\n\
        /BlueValues [] def\n/password 5839 def\n/lenIV 4 def\n\
        2 index /CharStrings 3 dict dup begin\n"
        .to_vec();
    for (name, charstring) in [
        (".notdef", box_charstring(100, 50, 50)),
        ("A", box_charstring(600, 500, 700)),
        ("Gamma", box_charstring(300, 200, 900)),
    ] {
        let data = encrypt(&charstring, 4330);
        private.extend(format!("/{name} {} RD ", data.len()).bytes());
        private.extend(data);
        private.extend(b" ND\n");
    }
    private.extend(b"end\nend\nreadonly put\nnoaccess put\ndup/FontName get exch definefont pop\nmark currentfile closefile\n");
    let private = encrypt(&private, 55_665);
    let mut trailer = String::new();
    for _ in 0..8 {
        writeln!(trailer, "{}", "0".repeat(64)).unwrap();
    }
    trailer.push_str("cleartomark\n");

    let mut out = Vec::new();
    for (kind, data) in [
        (1, clear.as_bytes()),
        (2, &private[..]),
        (1, trailer.as_bytes()),
    ] {
        out.extend([0x80, kind]);
        out.extend((data.len() as u32).to_le_bytes());
        out.extend(data);
    }
    out.extend([0x80, 3]);
    out
}

/// TFM file with the given widths, as fractions of the font size.
fn tfm(widths: &[(u8, i32)]) -> Vec<u8> {
    let (first, last) = (widths[0].0, widths[widths.len() - 1].0);
    let count = u16::from(last - first) + 1;
    let width_count = widths.len() as u16 + 1;
    let length = 6 + 2 + count + width_count + 3;
    let mut out = Vec::new();
    for value in [
        length,
        2,
        u16::from(first),
        u16::from(last),
        width_count,
        1,
        1,
        1,
        0,
        0,
        0,
        0,
    ] {
        out.extend(value.to_be_bytes());
    }
    out.extend([0; 4]);
    out.extend((10 * ONE).to_be_bytes());
    for code in first..=last {
        let index = widths.iter().position(|(c, _)| *c == code);
        out.extend([index.map_or(0, |i| i as u8 + 1), 0, 0, 0]);
    }
    out.extend([0; 4]);
    for (_, width) in widths {
        out.extend(width.to_be_bytes());
    }
    out.extend([0; 12]);
    out
}

/// Virtual font whose character 1 is `A` at full size followed, 0.1 em higher, by `Gamma` at half
/// size.
fn virtual_font() -> Vec<u8> {
    let mut out = vec![247, 202, 0, 0, 0, 0, 0];
    out.extend((10 * ONE).to_be_bytes());
    for (number, scale) in [(0, ONE), (1, ONE / 2)] {
        out.extend([243, number, 0, 0, 0, 0]);
        out.extend(i32::to_be_bytes(scale));
        out.extend((10 * ONE).to_be_bytes());
        out.extend([0, 5]);
        out.extend(b"boxes");
    }
    let mut packet = vec![65, 160];
    packet.extend((-ONE / 10).to_be_bytes());
    packet.extend([172, 0]);
    out.extend([packet.len() as u8, 1, 0, 0, 0]);
    out.extend(packet);
    out.push(248);
    out
}

/// Project with the fonts `boxes`, `recoded` (`Gamma` at code 65, slanted) and `virtual`.
fn font_project() -> Vfs {
    let widths = [(0, 3 * ONE / 10), (65, 6 * ONE / 10)];
    let map = "boxes Boxes <boxes.pfb\n\
        recoded Boxes \" .5 SlantFont Enc ReEncodeFont \" <recoded.enc <boxes.pfb\n";
    let encoding = format!("/Enc [ {} /Gamma ] def", "/.notdef ".repeat(65));
    let mut vfs = Vfs::new();
    for (path, bytes) in [
        ("pdftex.map", map.as_bytes().to_vec()),
        ("boxes.pfb", boxes_pfb()),
        ("boxes.tfm", tfm(&widths)),
        ("recoded.enc", encoding.into_bytes()),
        ("recoded.tfm", tfm(&[(65, 3 * ONE / 10)])),
        ("virtual.vf", virtual_font()),
        ("virtual.tfm", tfm(&[(1, ONE)])),
        ("orphan.tfm", tfm(&[(65, ONE / 2), (200, ONE / 2)])),
    ] {
        vfs.mount_file(path, bytes).unwrap();
    }
    vfs
}

struct Typeset {
    document: DocumentScene,
    resolver: TexAssetResolver,
    warnings: Vec<String>,
}

fn typeset(vfs: &Vfs, body: impl FnOnce(&mut XdvBuilder)) -> Typeset {
    let config = TexBridgeConfig {
        allow_system_tex_search: false,
        ..TexBridgeConfig::default()
    };
    let mut resolver = TexAssetResolver::from_config(&config);
    let mut xdv = XdvBuilder::new();
    xdv.preamble(7, "fonts").bop(1);
    body(&mut xdv);
    xdv.eop().post();
    let mut resources = ResourceRegistry::new();
    let mut translator = XdvTranslator::default();
    let pages = translator
        .push_bytes_with_resolver(
            &xdv.into_bytes(),
            &mut resources,
            Some(vfs),
            Some(&mut resolver),
        )
        .unwrap();
    let warnings = translator.warnings().iter();
    Typeset {
        warnings: warnings.map(|w| w.message.clone()).collect(),
        document: DocumentScene::new(pages, resources).unwrap(),
        resolver,
    }
}

impl Typeset {
    fn items(&self) -> &[SceneItem] {
        &self.document.pages[0].items
    }

    fn runs(&self) -> Vec<&GlyphRun> {
        let run = |item| match item {
            &SceneItem {
                kind: SceneKind::GlyphRun(ref run),
                ..
            } => Some(run),
            _ => None,
        };
        self.items().iter().filter_map(run).collect()
    }

    fn font_bytes(&self, run: &GlyphRun) -> &[u8] {
        let font = self.document.resources.font(run.font).unwrap();
        &self.resolver.font_data()[&font.content_hash]
    }

    /// Name and outline box of the glyph that `run` draws.
    fn glyph(&self, run: &GlyphRun) -> (String, ttf_parser::Rect) {
        let face = Face::parse(self.font_bytes(run), 0).unwrap();
        let glyph = GlyphId(run.glyphs[0].glyph_id as u16);
        (
            face.glyph_name(glyph).unwrap().to_owned(),
            face.glyph_bounding_box(glyph).unwrap(),
        )
    }

    fn session(&self) -> IncrementalPdfSession {
        let mut session = IncrementalPdfSession::new(PdfVersion::Pdf20, [7; 16]);
        for (&hash, bytes) in self.resolver.font_data() {
            session.provide_font_bytes(hash, bytes.to_vec());
        }
        session
            .initialize(&self.document, &self.document.resources)
            .unwrap();
        session
    }
}

fn assert_close(actual: f64, expected: f64) {
    assert!(
        (actual - expected).abs() < 1e-3,
        "{actual} is not {expected}"
    );
}

#[test]
fn type1_font_uses_its_encoding_outlines_and_tfm_widths() {
    let page = typeset(&font_project(), |xdv| {
        xdv.fnt_def1(0, SIZE as u32, "boxes").select_font(0);
        xdv.set_char(65).set_char(0).set_char(65);
    });
    assert_eq!(page.warnings, [""; 0]);
    let runs = page.runs();
    let glyphs: Vec<_> = runs.iter().map(|run| page.glyph(run)).collect();
    let names: Vec<_> = glyphs.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(names, ["A", "Gamma", "A"]);
    assert_eq!((glyphs[0].1.x_max, glyphs[0].1.y_max), (500, 700));
    assert_eq!((glyphs[1].1.x_max, glyphs[1].1.y_max), (200, 900));
    assert_eq!(runs[1].glyphs[0].unicode_cluster, "Γ");

    let em = f64::from(SIZE) * PT_PER_SP;
    assert_close(runs[1].origin.x - runs[0].origin.x, 0.6 * em);
    assert_close(runs[2].origin.x - runs[0].origin.x, 0.9 * em);
    // The box of a tall glyph covers all of it, so that it is redrawn completely.
    assert_close(page.items()[1].bbox.height, 1.1 * em);
}

#[test]
fn font_map_reencodes_and_slants() {
    let page = typeset(&font_project(), |xdv| {
        xdv.fnt_def1(0, SIZE as u32, "recoded").select_font(0);
        xdv.set_char(65);
    });
    assert_eq!(page.warnings, [""; 0]);
    let (name, bounds) = page.glyph(page.runs()[0]);
    assert_eq!(name, "Gamma");
    // Slanted by half of its height.
    assert_eq!((bounds.x_min, bounds.x_max), (0, 200 + 450));
}

#[test]
fn virtual_font_is_expanded() {
    let page = typeset(&font_project(), |xdv| {
        xdv.fnt_def1(0, SIZE as u32, "virtual").select_font(0);
        xdv.set_char(1).set_char(1);
    });
    assert_eq!(page.warnings, [""; 0]);
    let runs = page.runs();
    let names: Vec<_> = runs.iter().map(|run| page.glyph(run).0).collect();
    assert_eq!(names, ["A", "Gamma", "A", "Gamma"]);
    let em = f64::from(SIZE) * PT_PER_SP;
    assert_close(f64::from(runs[1].font_size_pt), em / 2.0);
    assert_close(runs[1].origin.x - runs[0].origin.x, 0.6 * em);
    assert_close(runs[0].origin.y - runs[1].origin.y, 0.1 * em);
    // The virtual font's own width separates its characters.
    assert_close(runs[2].origin.x - runs[0].origin.x, em);
    assert_close(runs[2].origin.y, runs[0].origin.y);
}

#[test]
fn converted_font_is_drawn_and_subsetted() {
    let page = typeset(&font_project(), |xdv| {
        xdv.fnt_def1(0, 10 * SIZE as u32, "boxes").select_font(0);
        xdv.down4(10 * SIZE).set_char(65);
    });
    let session = page.session();
    let export = session
        .compact_export(
            &page.document,
            &page.document.resources,
            &ExportConfig::default(),
        )
        .unwrap();
    let origin = page.runs()[0].origin;
    let em = f64::from(10 * SIZE) * PT_PER_SP;
    let expected = 0.5 * 0.7 * em * em;
    for pdf in [session.full_bytes(), &export[..]] {
        let mut renderer = IncrementalPdfRenderer::with_defaults();
        renderer.load_pdf(pdf.into()).unwrap();
        let image = renderer.render_page(0, 72.0).unwrap();
        let dark: Vec<_> = (0..image.height)
            .flat_map(|y| (0..image.width).map(move |x| (x, y)))
            .filter(|&(x, y)| image.pixel_at(x, y).unwrap()[0] < 128)
            .collect();
        let area = dark.len() as f64;
        assert!(
            (area / expected - 1.0).abs() < 0.05,
            "{area} is not {expected}"
        );
        let left = dark.iter().map(|(x, _)| *x).min().unwrap();
        let bottom = dark.iter().map(|(_, y)| *y).max().unwrap();
        assert!((f64::from(left) - origin.x).abs() <= 1.0);
        assert!((f64::from(bottom) - origin.y).abs() <= 1.0);
    }
}

#[test]
fn fonts_that_cannot_be_loaded_are_reported_and_replaced() {
    let page = typeset(&font_project(), |xdv| {
        xdv.fnt_def1(0, SIZE as u32, "orphan").select_font(0);
        xdv.set_char(65).set_char(200);
        xdv.fnt_def1(1, SIZE as u32, "unknown").select_font(1);
        xdv.set_char(65);
        xdv.define_native_font_v7(2, SIZE, "missing.otf", 0, None);
        xdv.select_font(2);
        xdv.glyph_array(SIZE, &[(0, 0)], &[5]);
    });
    assert_eq!(page.warnings.len(), 3, "{:?}", page.warnings);
    for (warning, name) in page
        .warnings
        .iter()
        .zip(["orphan", "unknown", "missing.otf"])
    {
        assert!(warning.contains(name), "{warning}");
    }
    let runs = page.runs();
    let letter = Face::parse(page.font_bytes(runs[0]), 0)
        .unwrap()
        .glyph_index('A')
        .unwrap();
    assert_eq!(runs[0].glyphs[0].glyph_id, u32::from(letter.0));
    // Codes outside ASCII mean different letters in different fonts.
    assert_eq!(runs[1].glyphs[0].glyph_id, 0);
    // Every font still has bytes, so the rest of the document can be written.
    assert!(!page.session().full_bytes().is_empty());
}

#[test]
fn native_font_is_read_from_the_project() {
    let font = hlx_backend::builtin_font_bytes(hlx_backend::FontSlot::SerifRegular);
    let mut vfs = Vfs::new();
    vfs.mount_file("fonts/Text.ttf", font.to_vec()).unwrap();
    let page = typeset(&vfs, |xdv| {
        xdv.define_native_font_v7(1, SIZE, "./fonts/Text.ttf", 0, None);
        xdv.select_font(1);
        // The first glyph starts to the right of the reference point.
        xdv.glyph_array(SIZE, &[(SIZE / 4, 0), (SIZE / 2, 0)], &[36, 37]);
    });
    assert_eq!(page.warnings, [""; 0]);
    let run = page.runs()[0];
    assert_eq!(page.font_bytes(run), &font[..]);
    let em = f64::from(SIZE) * PT_PER_SP;
    assert_close(run.origin.x, 72.0 + em / 4.0);
    assert_close(f64::from(run.glyphs[0].x_advance), em / 4.0);
    assert_close(f64::from(run.glyphs[1].x_advance), em / 2.0);
}

#[test]
fn most_negative_font_size_does_not_overflow() {
    let mut xdv = XdvBuilder::new();
    xdv.preamble(7, "min size");
    xdv.define_native_font_v7(1, i32::MIN, "missing.otf", 0, None);
    xdv.bop(1);
    xdv.select_font(1);
    xdv.text_and_glyphs("A", SIZE, &[(0, 0)], &[65]);
    xdv.eop();
    let mut resources = ResourceRegistry::new();
    let mut translator = XdvTranslator::default();
    let pages = translator
        .push_bytes(&xdv.into_bytes(), &mut resources, None)
        .expect("xdv with a most negative font size");
    assert_eq!(pages.len(), 1);
}
