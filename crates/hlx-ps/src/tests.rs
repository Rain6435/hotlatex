//! Whole programs. Most of them check themselves and end in an error if a result is wrong.

use std::fmt::Write as _;

use crate::{FontSource, NoFonts, PsError, bounding_box, convert};

const HEADER: &str = "%!PS-Adobe-3.0 EPSF-3.0\n%%BoundingBox: 10 20 110 70\n\
    /same { 2 copy eq { pop pop } { (wrong) cvn cvx exec } ifelse } def\n";

fn warnings(program: &str) -> Vec<String> {
    let source = format!("{HEADER}{program}");
    convert(source.as_bytes(), &NoFonts).map_or_else(|e| vec![e.to_string()], |f| f.warnings)
}

#[track_caller]
fn passes(program: &str) {
    assert_eq!(warnings(program), Vec::<String>::new(), "{program}");
}

/// The operators on the page, without compression.
fn page(program: &str) -> String {
    let source = format!("{HEADER}{program}");
    let figure = convert(source.as_bytes(), &NoFonts).expect("a figure");
    assert_eq!(figure.warnings, Vec::<String>::new());
    contents(&figure.pdf)
}

/// All packed streams of a PDF file, one after the other.
fn contents(pdf: &[u8]) -> String {
    let mut text = String::new();
    let mut at = 0;
    while let Some(start) = pdf[at..].windows(7).position(|w| w == b"stream\n") {
        at += start + 7;
        let rest = &pdf[at..];
        let end = rest.windows(9).position(|w| w == b"endstream");
        let plain = rest[..end.unwrap_or(rest.len())].to_vec();
        let bytes = miniz_oxide::inflate::decompress_to_vec_zlib(rest).unwrap_or(plain);
        let _ = writeln!(text, "{}", String::from_utf8_lossy(&bytes));
    }
    text
}

#[test]
fn the_language_computes() {
    passes("7 2 idiv 3 same -7 2 mod -1 same 7 2 div 3.5 same 2 10 exp 1024.0 same");
    passes("1 2 3 3 1 roll 2 same 1 same 3 same");
    passes("0 1 1 10 { add } for 55 same 0 3 { 1 add } repeat 3 same");
    passes("[1 2 3] { } forall 3 same 2 same 1 same");
    passes("0 { 1 add dup 5 eq { exit } if } loop 5 same");
    passes("/a 5 def /b { a } def b 5 same 1 dict begin /a 6 def b 6 same end b 5 same");
    passes("(hello) dup 1 (a) putinterval (hallo) same");
    passes("(abcd) (bc) search { (a) same (bc) same (d) same } { nothing } ifelse");
    passes("(12 abc) token { 12 same (abc) same } { nothing } ifelse");
    passes("<< /x 1 /y [2 3] >> /y get 1 get 3 same");
    passes("16#ff 255 same (1.5) cvr 1.5 same 10 3 string cvs (10) same");
    passes("<~87cURDZ~> (Hello) same <~5sdq,77>~> length 6 same");
}

#[test]
fn errors_are_caught() {
    passes("{ nothing } stopped true same $error /errorname get /undefined same clear");
    passes("{ 1 (a) add } stopped true same (a) same 1 same");
    passes("{ stop } stopped true same { 1 } stopped false same 1 same");
    // A figure may have its own answer to an error.
    passes("errordict /undefined { pop 4 } put nothing 4 same");
    passes("errordict /handleerror get exec");
    let found = warnings("1 nothing 2");
    assert_eq!(found.len(), 1);
    assert!(found[0].contains("undefined in `nothing`"), "{found:?}");
}

#[test]
fn restore_takes_definitions_back() {
    passes("/a 1 def save /a 2 def /b 3 def restore a 1 same /b where { nothing } if");
    passes("/a [1 2] def save a 0 5 put restore a 0 get 1 same");
    // Global memory stays.
    passes("true setglobal /d 1 dict def false setglobal save d /a 2 put restore d /a get 2 same");
    passes("save save /a 1 def restore /a 2 def restore /a where { nothing } if");
    passes("save 5 setlinewidth restore currentlinewidth 1.0 same");
}

#[test]
fn files_are_read_from_the_program() {
    passes("currentfile 5 string readstring\nhello true same (hello) same");
    passes("currentfile /ASCIIHexDecode filter 2 string readstring\n4142> true same (AB) same");
    passes(
        "currentfile /ASCII85Decode filter 9 string readstring\n87cURDZ~> false same (Hello) same",
    );
    passes("currentfile 3 string readhexstring 41\n42 43 true same (ABC) same");
    // A row of eight white dots, then four black and four white ones.
    passes(
        "<9B20> << /K -1 /Columns 8 /Rows 2 >> /CCITTFaxDecode filter 2 string readstring pop \
         0 get 255 same",
    );
}

#[test]
fn paths_become_pdf() {
    let page =
        page("10 20 moveto 30 40 lineto 2 setlinewidth stroke 1 0 0 setrgbcolor 0 0 5 5 rectfill");
    assert!(page.contains("10 20 m\n30 40 l\nS"), "{page}");
    assert!(page.contains("1 0 0 rg"), "{page}");
}

#[test]
fn paths_have_values() {
    passes(
        "0 0 moveto 3 4 lineto currentpoint 4.0 same 3.0 same pathbbox 4.0 same 3.0 same pop pop",
    );
    passes(
        "newpath { 1 2 3 4 setbbox 1 2 moveto 3 4 lineto } uappend currentpoint 4.0 same 3.0 same",
    );
    passes("1 2 moveto false upath newpath uappend currentpoint 2.0 same 1.0 same");
    passes("[[0 0 9 9 1 2 3 4] <00 01 03>] uappend currentpoint 4.0 same 3.0 same");
    passes("5 5 moveto [[0 0 9 9 1 2] <0001>] ufill currentpoint 5.0 same 5.0 same");
    passes("0 0 moveto 0 90 rlineto 0 0 5 0 90 arc clippath clipsave clip cliprestore");
}

#[test]
fn fonts_of_the_figure_show_text() {
    let font = "/F << /FontType 3 /FontMatrix [.1 0 0 .1 0 0] /FontBBox [0 0 10 10] \
        /Encoding 256 array dup 65 /box put \
        /BuildGlyph { pop pop 10 0 0 0 9 9 setcachedevice 0 0 9 9 rectfill } >> definefont pop \
        /F findfont 20 scalefont setfont ";
    passes(&format!("{font} (AA) stringwidth 0.0 same 40.0 same"));
    passes(&format!(
        "{font} 1 1 moveto (AA) show currentpoint 1.0 same 41.0 same"
    ));
    let page = page(&format!("{font} 1 1 moveto (A) show"));
    // Its procedure draws on the page: the box is 18 points wide.
    assert!(page.contains("1 1 m\n19 1 l\n19 19 l"), "{page}");
}

#[test]
fn missing_fonts_are_reported() {
    let found = warnings("/Helvetica findfont 10 scalefont setfont 0 0 moveto (a) show");
    assert!(found.iter().any(|w| w.contains("Helvetica")), "{found:?}");
}

#[test]
fn the_box_comes_from_the_comments() {
    let find = |text: &str| bounding_box(text.as_bytes());
    let expected = Some([1.0, 2.0, 3.0, 4.0]);
    assert_eq!(
        find("%!\n%%BoundingBox: 1 2 3 4\n%%BoundingBox: 0 0 9 9"),
        expected
    );
    assert_eq!(
        find("%!\r%%BoundingBox: (atend)\r%%BoundingBox: 1 2 3 4\r"),
        expected
    );
    assert_eq!(find("%!\n%%BoundingBox: 3 4 1 2"), None);
    // A preview for Windows around the program.
    let mut file = b"\xc5\xd0\xd3\xc6".to_vec();
    file.extend(30u32.to_le_bytes());
    file.extend(27u32.to_le_bytes());
    file.resize(30, 0);
    file.extend(b"%!\n%%BoundingBox: 1 2 3 4\n\n\n");
    assert_eq!(bounding_box(&file), expected);
    assert!(convert(&file, &NoFonts).is_ok());
    assert!(matches!(
        convert(b"\x89PNG", &NoFonts),
        Err(PsError::NotPostScript)
    ));
}

#[test]
fn endless_programs_end() {
    for program in [
        "{ } loop",
        "{ 1 } loop",
        "/a { a } def a",
        "/a { a 1 } def a",
        "{ [ 1 1 1000 { } for ] } loop",
        "/s 65000 string def /a [ 5000 { s } repeat ] def { 65000 string pop } loop",
        "errordict /undefined { pop nothing } put nothing",
        "errordict /undefined { nothing } put nothing",
        "{ save } loop",
        "{ gsave } loop",
        "save { /a 1 def } loop",
        "0 0 moveto { 1 1 rlineto } loop",
        "0 0 moveto { 1 1 lineto currentpoint clip } loop",
        "{ 0 0 1 1 rectfill } loop",
        "/p { << /PatternType 1 /PaintType 1 /TilingType 1 /BBox [0 0 1 1] /XStep 1 /YStep 1 \
         /PaintProc { pop p } >> matrix makepattern setpattern 0 0 9 9 rectfill } def p",
        "/F << /FontType 3 /FontMatrix [1 0 0 1 0 0] /FontBBox [0 0 1 1] /Encoding [ /a ] \
         /BuildGlyph { pop pop (\\000) show } >> definefont setfont 0 0 moveto (\\000) show",
        "60000 60000 8 matrix { (a) } image",
    ] {
        assert!(!warnings(program).is_empty(), "{program}");
    }
}

#[test]
fn deep_values_do_no_harm() {
    passes("/a [] def 100000 { /a [ a ] def } repeat");
    passes("/a 1 dict def 50000 { /a << /b a >> def } repeat");
    passes("/a 1 array def a 0 a put /d 1 dict def d /d d put");
    let nested = "{".repeat(100_000);
    assert!(!warnings(&nested).is_empty());
    let nested = format!("{}{}", "{".repeat(100_000), "}".repeat(100_000));
    let _ = warnings(&format!("{nested} pop"));
    let _ = warnings(&"[".repeat(300_000));
    let _ = warnings(&"(".repeat(300_000));
}

struct Broken;

impl FontSource for Broken {
    fn load(&self, name: &str) -> Option<Vec<u8>> {
        // An endless font, a damaged one and an empty one.
        Some(match name.len() % 3 {
            0 => b"%!\n{ } loop".to_vec(),
            1 => b"\x80\x01\xff\xff\xff\xff%!".to_vec(),
            _ => Vec::new(),
        })
    }
}

#[test]
fn damaged_figures_give_no_panic() {
    let whole = format!(
        "{HEADER}/Times-Roman findfont 9 scalefont setfont 20 20 moveto (abc) show \
         /Helvetica-Bold findfont setfont (abc) show /Symbol findfont setfont (abc) show \
         gsave 0 0 9 9 rectclip 4 2 8 [4 0 0 -2 0 2] {{ <00ff00ff> }} image grestore \
         << /ShadingType 2 /ColorSpace /DeviceRGB /Coords [0 0 9 9] /Function \
         << /FunctionType 2 /Domain [0 1] /C0 [0 0 0] /C1 [1 1 1] /N 1 >> >> shfill \
         8 8 false [8 0 0 8 0 0] currentfile /ASCII85Decode filter imagemask\n87cURDZ~>\n\
         [1 2 3] 0 setdash 1 1 5 5 rectstroke 0 0 9 0 360 arc eofill showpage"
    );
    let bytes = whole.as_bytes();
    for end in HEADER.len()..bytes.len() {
        let _ = convert(&bytes[..end], &Broken);
        // A character that is left out or doubled changes what follows.
        let without = [&bytes[..end], &bytes[end + 1..]].concat();
        let _ = convert(&without, &NoFonts);
        let twice = [&bytes[..=end], &bytes[end..]].concat();
        let _ = convert(&twice, &NoFonts);
    }
}

#[test]
fn figures_cannot_use_up_the_memory_or_the_time() {
    for program in [
        "389 { 1000000 array } repeat",
        "{ /a 1000000 array def a 0 a put } loop",
        "/s 65000 string def { s cvn pop s 0 s 0 get 1 add 255 and put } loop",
        "1000000 { clipsave } repeat 4900 { gsave } repeat { gstate } loop",
        "1 1 200000 { pop 0 } for { counttomark pop } stopped { mark 1 1 200000 { } for \
         { counttomark pop } loop } if",
        "1900 { 1 dict begin } repeat { null pop } loop",
        "/a 1000000 string def /b 1000000 string def { a b eq pop } loop",
        "/a [1 1 1000 { } for] def { a aload pop a astore pop } loop",
        "0 0 moveto 90000 { 1 1 rlineto } repeat { pathbbox pop pop pop pop } loop",
        "0 0 moveto 90000 { 1 1 rlineto } repeat 9000 { clip } repeat 0 0 9 9 rectfill",
        "0 6 { /a [ 100 { a } repeat ] def } repeat /a << /FunctionType 2 /N 1 >> def \
         6 { /a [ 100 { a } repeat ] def } repeat << /ShadingType 2 /ColorSpace /DeviceRGB \
         /Function a >> shfill",
        "/s 1000000 string def { s /ASCIIHexDecode filter 9 string readstring pop pop } loop",
    ] {
        assert!(!warnings(program).is_empty(), "{program}");
    }
    // What is gone does not count.
    passes("400 { 65000 string pop } repeat");
    passes("300 { 10000 array pop } repeat");
}

#[test]
fn nested_states_do_no_harm() {
    passes("/x null def 20000 { [/Indexed /DeviceGray 0 { x }] pop /x gstate def } repeat");
    passes(
        "/x { 0 } def 20000 { [/Separation (a) /DeviceGray [ /x load /exec load ] cvx] pop } repeat",
    );
}

#[test]
fn numbers_are_as_exact_as_in_other_interpreters() {
    let written = |number: &str, text: &str| {
        passes(&format!("{number} 30 string cvs ({text}) same"));
    };
    written("200 3 div", "66.6667");
    written("123456.789", "123457.0");
    written("1e20", "1e+20");
    written("0.00001", "1e-05");
    written("-0.5", "-0.5");
    written("0.0", "0.0");
    passes(".29 100 mul cvi 29 same 0 0 .1 1 { pop 1 add } for 10 same");
}

#[test]
fn restore_covers_all_changes_of_arrays() {
    passes("/a [1 2] def save a 0 [5] putinterval restore a 0 get 1 same");
    passes("/a matrix def save 3 3 a scale pop restore a 0 get 1.0 same");
    passes(
        "/a [1 2] def save 7 8 a astore pop save 5 6 a astore pop restore a 1 get 8 same \
            restore a 1 get 2 same",
    );
    // Patterns have their own states, but not their own memory.
    passes(
        "/a 1 def save << /PatternType 1 /PaintType 1 /TilingType 1 /BBox [0 0 1 1] /XStep 1 \
         /YStep 1 /PaintProc { pop save restore } >> matrix makepattern setpattern /a 2 def \
         restore a 1 same",
    );
}

#[test]
fn transfer_functions_change_colors_and_images() {
    let text = page("{ 1 exch sub } settransfer 0 setgray 0 0 9 9 rectfill");
    assert!(text.contains("1 g\n"), "{text}");
    let text = page("0.25 setgray { 1 exch sub } settransfer 0 0 9 9 rectfill");
    assert!(
        text.contains("0.749 g\n") || text.contains("0.75 g\n"),
        "{text}"
    );
    let text = page("{ } settransfer 0.5 setgray 0 0 9 9 rectfill");
    assert!(text.contains("0.5 g\n"), "{text}");
    // Dots of one bit become bytes.
    let text = page("{ 1 exch sub } settransfer 8 1 1 [8 0 0 1 0 0] (a) image");
    assert!(
        text.contains("\u{fffd}\0\0\u{fffd}\u{fffd}\u{fffd}\u{fffd}\0"),
        "{text:?}"
    );
}

#[test]
fn images_may_have_fewer_rows_than_they_say() {
    let source = format!("{HEADER}2 4 8 [2 0 0 4 0 0] currentfile image\nabcd");
    let figure = convert(source.as_bytes(), &NoFonts).expect("a figure");
    let text = String::from_utf8_lossy(&figure.pdf);
    assert!(text.contains("/Width 2/Height 2"), "{text}");
    // One source for each colour, with four bits.
    let text = page("2 1 4 [2 0 0 1 0 0] <0f> <f0> <00> true 3 colorimage");
    assert!(text.contains("\0\u{fffd}\0\u{fffd}\0\0"), "{text:?}");
}

#[test]
fn exit_leaves_strings_and_handlers_do_not_hide_errors() {
    passes("1 { (exit) cvx exec } loop 1 same");
    passes("errordict /execstackoverflow { 1 } put /a { a 1 } def { a } stopped true same clear");
}

/// Runs the program of a page. `T` stands for text that the caller draws.
fn run(program: &str) -> crate::Page {
    crate::run_page(program.as_bytes(), [200.0, 100.0], &NoFonts)
}

fn operators(layer: &crate::Layer) -> &str {
    match layer {
        crate::Layer::Operators(operators) => operators,
        other => panic!("{other:?}"),
    }
}

#[test]
fn text_stands_between_what_a_page_draws() {
    let page = run(
        "1 0 0 setrgbcolor 0 0 9 9 rectfill gsave 30 40 translate 2 1 scale \
                    0 0 5 5 rectclip 0 hlx@content grestore 0 0 7 7 rectfill",
    );
    assert_eq!(page.warnings, [""; 0]);
    let [below, content, above] = page.layers.as_slice() else {
        panic!("{:?}", page.layers);
    };
    assert!(operators(below).contains("1 0 0 rg"));
    assert!(operators(above).contains("1 0 0 rg"));
    let crate::Layer::Content {
        number: 0,
        matrix,
        paint,
        clips,
    } = content
    else {
        panic!("{content:?}");
    };
    assert_eq!(*matrix, [2.0, 0.0, 0.0, 1.0, 30.0, 40.0]);
    assert!(paint.contains("1 0 0 rg"), "{paint}");
    assert!(clips.contains("W n"), "{clips}");
}

#[test]
fn nothing_is_drawn_without_a_device_or_a_place() {
    let page = run("gsave nulldevice 0 0 9 9 rectfill 0 hlx@content grestore \
                    gsave newpath 0 -9 moveto clip newpath 0 0 9 9 rectfill 1 hlx@content \
                    initclip 2 hlx@content grestore");
    assert_eq!(page.warnings, [""; 0]);
    let [crate::Layer::Content { number: 2, .. }] = page.layers.as_slice() else {
        panic!("{:?}", page.layers);
    };
}

#[test]
fn a_page_goes_on_behind_an_error() {
    let end = String::from_utf8_lossy(crate::PART_END);
    let page = run(&format!(
        "0 hlx@content nothing 1 hlx@content{end}2 hlx@content"
    ));
    assert_eq!(page.warnings.len(), 1);
    assert_eq!(page.layers.len(), 2, "{:?}", page.layers);
}

#[test]
fn an_endless_page_is_cut() {
    let page = run("0 hlx@content { } loop 1 hlx@content");
    assert!(page.is_cut);
    assert_eq!(page.layers.len(), 1);
    assert!(!run("quit").is_cut);
}

#[test]
fn code_that_redefines_show_gets_the_text() {
    let usual = "{(a) show} 0 hlx@text";
    assert_eq!(run(usual).layers.len(), 1);
    assert!(matches!(run(usual).layers[0], crate::Layer::Content { .. }));
    let page = run(&format!(
        "/show {{ length 0 0 3 2 roll 9 rectfill }} def {usual}"
    ));
    assert_eq!(page.warnings, [""; 0]);
    let [layer] = page.layers.as_slice() else {
        panic!("{:?}", page.layers);
    };
    assert!(operators(layer).contains("1 9 l"), "{layer:?}");
}

#[test]
fn notes_have_the_values_of_pdf() {
    let page = run(
        "20 30 moveto 2 2 scale [/Rect [1 2 3 4] /Dest (a\\(b) cvn /Open true \
                    /Action << /Subtype /URI /URI (http://x) >> /Text (a\\(b) /ANN pdfmark",
    );
    let [note] = page.notes.as_slice() else {
        panic!("{:?}", page.notes);
    };
    assert_eq!(note.kind, "ANN");
    assert_eq!(note.matrix, [2.0, 0.0, 0.0, 2.0, 0.0, 0.0]);
    let value = |name: &str| {
        let entry = note.entries.iter().find(|(key, _)| key == name);
        entry.map_or("", |(_, value)| value.trim())
    };
    assert_eq!(value("Rect"), "[1 2 3 4 ]");
    assert_eq!(value("Dest"), "/a#28b");
    assert_eq!(value("Open"), "true");
    assert_eq!(value("Text"), "(a\\(b)");
    assert_eq!(value("Action"), "<</Subtype /URI /URI (http://x)>>");
}

#[test]
fn global_memory_outlives_restore() {
    passes(
        "save true setglobal globaldict /a [1 2] put /b 2 array def 5 6 b astore pop \
         globaldict /c b put restore a 1 get 2 same c 1 get 6 same",
    );
}

#[test]
fn triangle_and_patch_shadings_with_array_datasource() {
    // Type 4 free-form Gouraud triangle mesh with points and RGB colors in an array.
    let type4 = "\
        << /ShadingType 4 /ColorSpace /DeviceRGB \
           /DataSource [ 0 0 0 1 0 0  0 50 0 0 1 0  0 25 50 0 0 1 ] >> shfill";
    let figure = convert(
        format!("%!PS-Adobe-3.0\n%%BoundingBox: 0 0 60 60\n{type4}\n").as_bytes(),
        &NoFonts,
    )
    .unwrap();
    assert_eq!(figure.warnings, Vec::<String>::new());
    let pdf = String::from_utf8_lossy(&figure.pdf);
    assert!(pdf.contains("/ShadingType 4"), "{pdf}");
    assert!(pdf.contains("/BitsPerCoordinate 32"), "{pdf}");
    assert!(pdf.contains("/BitsPerComponent 16"), "{pdf}");
    assert!(pdf.contains("/BitsPerFlag 8"), "{pdf}");
    assert!(pdf.contains("/Decode[0 50 0 50 0 1 0 1 0 1 ]"), "{pdf}");

    // Type 5 lattice-form Gouraud triangle mesh (no flag).
    let type5 = "\
        << /ShadingType 5 /ColorSpace /DeviceGray /VerticesPerRow 2 \
           /DataSource [ 0 0 0  10 0 1  0 10 0.5  10 10 1 ] >> shfill";
    let figure = convert(
        format!("%!PS-Adobe-3.0\n%%BoundingBox: 0 0 20 20\n{type5}\n").as_bytes(),
        &NoFonts,
    )
    .unwrap();
    assert_eq!(figure.warnings, Vec::<String>::new());
    let pdf = String::from_utf8_lossy(&figure.pdf);
    assert!(pdf.contains("/ShadingType 5"), "{pdf}");
    assert!(!pdf.contains("/BitsPerFlag"), "{pdf}");

    // Type 6 Coons patch mesh (flag 0: 12 control points + 4 RGB colors).
    let mut pts = String::from("0 ");
    for i in 0..12 {
        pts.push_str(&format!("{} {} ", (i % 4) * 10, (i / 4) * 10));
    }
    pts.push_str("1 0 0  0 1 0  0 0 1  1 1 0");
    let type6 = format!("<< /ShadingType 6 /ColorSpace /DeviceRGB /DataSource [ {pts} ] >> shfill");
    let figure = convert(
        format!("%!PS-Adobe-3.0\n%%BoundingBox: 0 0 40 40\n{type6}\n").as_bytes(),
        &NoFonts,
    )
    .unwrap();
    assert_eq!(figure.warnings, Vec::<String>::new());
    let pdf = String::from_utf8_lossy(&figure.pdf);
    assert!(pdf.contains("/ShadingType 6"), "{pdf}");
    assert!(pdf.contains("/BitsPerFlag 8"), "{pdf}");
}

#[test]
fn strokepath_builds_outline_for_clip_and_bbox() {
    // Butt cap: 10pt line from (10,20) to (50,20) -> bbox [10, 15, 50, 25].
    passes(
        "10 setlinewidth 0 setlinecap newpath 10 20 moveto 50 20 lineto strokepath \
         pathbbox 25 same 50 same 15 same 10 same",
    );
    // Projecting square cap: extends by half-width (5pt) at both ends -> [5, 15, 55, 25].
    passes(
        "10 setlinewidth 2 setlinecap newpath 10 20 moveto 50 20 lineto strokepath \
         pathbbox 25 same 55 same 15 same 5 same",
    );
    // Clipping along strokepath emits no warning and emits a clip operator in the PDF.
    let program = "6 setlinewidth 1 setlinecap 1 setlinejoin newpath \
                   10 10 moveto 40 10 lineto 40 40 lineto strokepath clip \
                   0 0 50 50 rectfill";
    let figure = convert(
        format!("%!PS-Adobe-3.0\n%%BoundingBox: 0 0 50 50\n{program}\n").as_bytes(),
        &NoFonts,
    )
    .unwrap();
    assert_eq!(figure.warnings, Vec::<String>::new());
}

#[test]
fn filter_on_procedure_stops_at_eod() {
    // A procedure that always returns the same ASCIIHex string with EOD `>` must stop after one
    // call rather than looping to the 64 MB limit.
    passes("{ (4142>) } /ASCIIHexDecode filter 2 string readstring true same (AB) same");
    // ASCII85Decode stops at `~>`.
    passes("{ (87cURDZ~>) } /ASCII85Decode filter 5 string readstring true same (Hello) same");
    // RunLengthDecode stops at 0x80.
    passes("{ <016162fe6380> } /RunLengthDecode filter 5 string readstring true same (abccc) same");
    // SubFileDecode stops at its EOD string.
    passes(
        "{ (helloENDworld) } 0 (END) /SubFileDecode filter 5 string readstring \
         true same (hello) same",
    );
    // Stateful procedure feeding 1 byte at a time stops at `>` without consuming trailing bytes.
    passes(
        "/src (4142>garbage) def /i 0 def \
         { src i 1 getinterval /i i 1 add def } /ASCIIHexDecode filter \
         2 string readstring true same (AB) same i 5 same",
    );
}
