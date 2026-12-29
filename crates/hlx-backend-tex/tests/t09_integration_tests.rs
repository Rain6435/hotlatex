#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::io::Cursor;

use hlx_backend::{CancelToken, CompilerBackend, DiagnosticCode, Severity};
use hlx_backend_tex::protocol::{
    ClientMessage, HandshakeMode, OpenMode, ServerMessage, read_client_message,
    read_server_message, write_client_message, write_server_message,
};
use hlx_backend_tex::retention::select_eviction_victim;
use hlx_backend_tex::{
    CheckpointedTexBackend, SourceSpanStore, SyncTexStream, TexBridgeConfig, XdvBuilder,
    XdvTranslator, correlate_page_with_synctex, parse_tex_log, pt_to_sp,
};
use hlx_scene::{Color, ImageFormat, LinkTarget, ResourceRegistry, SceneKind, Size};
use hlx_vfs::Vfs;

#[test]
fn xdv_v7_native_font_glyphs_rules_specials_and_pic_file() {
    let mut builder = XdvBuilder::new();
    builder.preamble(7, "unit test v7");
    builder.special("papersize=600bp,800bp");
    builder.define_native_font_v7(
        1,
        pt_to_sp(12.0),
        "LatinModern-Regular",
        0,
        Some([10, 20, 30, 255]),
    );
    builder.bop(1);
    builder.select_font(1);
    builder.text_and_glyphs(
        "Hello",
        pt_to_sp(30.0),
        &[
            (pt_to_sp(0.0), 0),
            (pt_to_sp(6.0), 0),
            (pt_to_sp(12.0), 0),
            (pt_to_sp(18.0), 0),
            (pt_to_sp(24.0), 0),
        ],
        &[10, 11, 12, 13, 14],
    );
    builder.push();
    builder.down4(pt_to_sp(20.0));
    builder.special("color push rgb 1 0 0");
    builder.set_rule(pt_to_sp(2.0), pt_to_sp(50.0));
    builder.special("color pop");
    builder.pop();
    builder.special("pdf:literal 0 0 m 20 0 l 20 10 l h S");
    builder.special(
        "pdf:ann width 80bp height 14bp << /Subtype /Link /A << /URI (https://example.org) >> >>",
    );
    builder.pic_file(1, [65536, 0, 0, 65536, 0, 0], 1, "diagram.pdf");
    builder.eop();
    builder.post();

    let xdv_bytes = builder.into_bytes();
    let mut translator = XdvTranslator::default();
    let mut resources = ResourceRegistry::new();
    let pages = translator
        .push_bytes(&xdv_bytes, &mut resources, None)
        .expect("parse xdv");
    assert_eq!(pages.len(), 1);
    assert_eq!(translator.version(), 7);
    assert!(translator.saw_post());

    let page = &pages[0];
    assert_eq!(
        page.size,
        Size {
            width: 600.0,
            height: 800.0
        }
    );
    assert_eq!(resources.font_count(), 1);
    assert_eq!(resources.image_count(), 1);

    let run = page
        .items
        .iter()
        .find_map(|i| match &i.kind {
            SceneKind::GlyphRun(r) => Some(r),
            _ => None,
        })
        .expect("glyph run");
    assert_eq!(run.unicode_text(), "Hello");
    assert!((run.font_size_pt - 12.0).abs() < 0.05);
    assert_eq!(run.color, Color::rgba8(10, 20, 30, 255));
    assert_eq!(run.glyphs.len(), 5);

    let red_rule = page
        .items
        .iter()
        .find_map(|i| match &i.kind {
            SceneKind::Path(p) => p.fill.map(|f| (i.bbox, f.color)),
            _ => None,
        })
        .expect("filled rule");
    assert_eq!(red_rule.1, Color::rgb8(255, 0, 0));
    assert!((red_rule.0.width - 50.0).abs() < 0.05);
    assert!((red_rule.0.height - 2.0).abs() < 0.05);

    let link = page
        .items
        .iter()
        .find_map(|i| match &i.kind {
            SceneKind::LinkAnnotation(a) => Some(a),
            _ => None,
        })
        .expect("link annotation");
    assert_eq!(
        link.target,
        LinkTarget::ExternalUri("https://example.org".to_owned())
    );

    let image = page
        .items
        .iter()
        .find_map(|i| match &i.kind {
            SceneKind::Image(im) => Some(im),
            _ => None,
        })
        .expect("image");
    assert_eq!(
        resources
            .image(image.image_id)
            .expect("img resource")
            .format,
        ImageFormat::PdfXObject
    );
}

#[test]
fn xdv_v5_and_byte_by_byte_streaming_match() {
    let mut builder = XdvBuilder::new();
    builder.preamble(5, "v5 test");
    builder.define_native_font_v5(2, pt_to_sp(10.0), "CMUSerif-Roman", "CMU Serif", "Regular");
    builder.bop(1);
    builder.select_font(2);
    builder.glyph_string_v5(
        pt_to_sp(15.0),
        &[0, pt_to_sp(5.0), pt_to_sp(10.0)],
        &[1, 2, 3],
    );
    builder.glyph_array(
        pt_to_sp(10.0),
        &[(0, 0), (pt_to_sp(5.0), pt_to_sp(1.0))],
        &[4, 5],
    );
    builder.eop();
    builder.bop(2);
    builder.fnt_def1(0, pt_to_sp(10.0) as u32, "cmr10");
    builder.select_font(0);
    builder.set_char(u32::from(b'A'));
    builder.eop();
    let bytes = builder.into_bytes();

    // Full-chunk parse.
    let mut t_full = XdvTranslator::default();
    let mut r_full = ResourceRegistry::new();
    let pages_full = t_full
        .push_bytes(&bytes, &mut r_full, None)
        .expect("full parse");
    assert_eq!(pages_full.len(), 2);

    // 1-byte-at-a-time streaming parse.
    let mut t_stream = XdvTranslator::default();
    let mut r_stream = ResourceRegistry::new();
    let mut pages_stream = Vec::new();
    for chunk in bytes.chunks(1) {
        let emitted = t_stream
            .push_bytes(chunk, &mut r_stream, None)
            .expect("chunk parse");
        pages_stream.extend(emitted);
    }
    assert_eq!(pages_stream.len(), 2);
    assert_eq!(pages_full[0].pdf_hash, pages_stream[0].pdf_hash);
    assert_eq!(pages_full[1].pdf_hash, pages_stream[1].pdf_hash);
}

#[test]
fn xdv_malformed_returns_typed_error() {
    let mut translator = XdvTranslator::default();
    let mut resources = ResourceRegistry::new();
    // EOP without matching BOP.
    let err = translator.push_bytes(&[140], &mut resources, None);
    assert!(err.is_err());

    // Unsupported DVI version.
    let mut bad = XdvBuilder::new();
    bad.preamble(99, "bad");
    let mut t2 = XdvTranslator::default();
    assert!(
        t2.push_bytes(&bad.into_bytes(), &mut resources, None)
            .is_err()
    );
}

#[test]
fn streaming_synctex_without_postamble_correlates_pages_1_to_3() {
    let mut vfs = Vfs::new();
    let source = "\
\\documentclass{article}
\\begin{document}
Alpha line
Beta line
Gamma line
\\end{document}
";
    let root = vfs
        .mount_file("paper.tex", source.as_bytes().to_vec())
        .expect("mount");

    let h = pt_to_sp(72.0);
    let v = pt_to_sp(72.0);
    // Intentionally NO Postamble!
    let partial_synctex = format!(
        "SyncTeX Version:1\n\
Input:1:paper.tex\n\
Unit:1\n\
Magnification:1000\n\
{{1\n[1,3:{h},{v}:100000,65536,0\nx1,3,0:{h},{v}\n]\n}}1\n\
{{2\n(1,4:{h},{v}:100000,65536,0\n$1,4,0:{h},{v}\n)\n}}2\n\
{{3\n[1,5:{h},{v}:100000,65536,0\nk1,5,0:{h},{v}\ng1,5,0:{h},{v}\n]\n}}3\n"
    );

    let mut st = SyncTexStream::new();
    let mut sheets = Vec::new();
    for line_chunk in partial_synctex.as_bytes().chunks(17) {
        sheets.extend(st.push_bytes(line_chunk).expect("synctex chunk"));
    }
    assert_eq!(sheets.len(), 3, "must emit all 3 sheets without Postamble");

    let mut xdv = XdvBuilder::new();
    xdv.preamble(7, "synctex test");
    xdv.define_native_font_v7(1, pt_to_sp(10.0), "TestFont", 0, None);
    for (idx, txt) in ["Alpha", "Beta", "Gamma"].iter().enumerate() {
        xdv.bop((idx + 1) as i32);
        xdv.select_font(1);
        let gids: Vec<u16> = txt.chars().map(|c| c as u16).collect();
        let coords: Vec<(i32, i32)> = (0..gids.len())
            .map(|i| (i as i32 * pt_to_sp(5.0), 0))
            .collect();
        xdv.text_and_glyphs(txt, gids.len() as i32 * pt_to_sp(5.0), &coords, &gids);
        xdv.eop();
    }

    let mut resources = ResourceRegistry::new();
    let mut translator = XdvTranslator::default();
    let mut pages = translator
        .push_bytes(&xdv.into_bytes(), &mut resources, Some(&vfs))
        .expect("xdv");
    assert_eq!(pages.len(), 3);

    let mut spans = SourceSpanStore::new();
    for (idx, (page, sheet)) in pages.iter_mut().zip(sheets.iter()).enumerate() {
        correlate_page_with_synctex(page, sheet, st.inputs(), &vfs, Some(root), &mut spans)
            .expect("correlate");
        assert!(!page.items[0].span.is_detached());
        let table = spans.span_table(root).expect("table");
        let line_idx = spans.line_index(root).expect("line_idx");
        let loc = table
            .resolve_location(page.items[0].span, &line_idx)
            .expect("loc");
        assert_eq!(loc.line, (idx + 2) as u32); // 0-based lines 2, 3, 4 == 1-based 3, 4, 5
    }
}

#[test]
fn log_parser_extracts_errors_suggestions_and_warnings() {
    let mut vfs = Vfs::new();
    let src = "\\documentclass{article}\n\\begin{document}\n\\textbff{hi}\n\\ref{missing}\n\\end{document}\n";
    let root = vfs
        .mount_file("main.tex", src.as_bytes().to_vec())
        .expect("mount");

    let log = "\
(./main.tex
! Undefined control sequence.
l.3 \\textbff
            {hi}
LaTeX Warning: Reference `missing' on page 1 undefined on input line 4.
)
";
    let mut spans = SourceSpanStore::new();
    let diags = parse_tex_log(log, Some(root), &vfs, &mut spans);
    assert_eq!(diags.len(), 2);

    assert_eq!(diags[0].severity, Severity::Error);
    assert_eq!(diags[0].code, DiagnosticCode::UnknownCommand);
    assert_eq!(diags[0].location.map(|l| l.line), Some(2));
    assert!(
        diags[0]
            .suggestion
            .as_deref()
            .is_some_and(|s| s.contains("textbf"))
    );

    assert_eq!(diags[1].severity, Severity::Warning);
    assert_eq!(diags[1].code, DiagnosticCode::UndefinedReference);
    assert_eq!(diags[1].location.map(|l| l.line), Some(3));
}

#[test]
fn protocol_round_trips_all_messages() {
    let client_msgs = vec![
        ClientMessage::Open {
            file_id: 1,
            mode: OpenMode::Read,
            path: "main.tex".to_owned(),
        },
        ClientMessage::Read {
            file_id: 1,
            max_len: 4096,
        },
        ClientMessage::Seen {
            file_id: 1,
            byte_pos: 12345,
        },
        ClientMessage::Child { pid: 9999 },
        ClientMessage::Write {
            file_id: 2,
            data: vec![1, 2, 3, 4],
        },
        ClientMessage::Seek {
            file_id: 2,
            pos: 42,
        },
        ClientMessage::Close { file_id: 2 },
        ClientMessage::StorePic {
            path: "fig.pdf".to_owned(),
            kind: 1,
            page: 2,
            bounds: [-0.0, 1.0, 200.0, 100.0],
        },
        ClientMessage::GetPic {
            path: "fig.pdf".to_owned(),
            kind: 1,
            page: 2,
        },
        ClientMessage::Done { exit_code: 0 },
    ];
    let mut buf = Vec::new();
    for msg in &client_msgs {
        write_client_message(&mut buf, msg).expect("encode client");
    }
    let mut cursor = Cursor::new(buf);
    for expected in &client_msgs {
        let got = read_client_message(&mut cursor)
            .expect("decode client")
            .expect("message");
        assert_eq!(&got, expected);
    }
    assert!(read_client_message(&mut cursor).expect("eof").is_none());

    let server_msgs = vec![
        ServerMessage::Done,
        ServerMessage::Pass,
        ServerMessage::Read {
            data: b"hello".to_vec(),
        },
        ServerMessage::Fork,
        ServerMessage::Flush,
        ServerMessage::PicBounds([0.0, 0.0, 100.0, 50.0]),
    ];
    let mut sbuf = Vec::new();
    for msg in &server_msgs {
        write_server_message(&mut sbuf, msg).expect("encode server");
    }
    let mut scursor = Cursor::new(sbuf);
    for expected in &server_msgs {
        let got = read_server_message(&mut scursor).expect("decode server");
        assert_eq!(&got, expected);
    }
}

#[test]
fn logarithmic_retention_keeps_preamble_and_bounds_body_snapshots() {
    let mut body_pages = Vec::new();
    for page in 1..=100u32 {
        body_pages.push(page);
        if let Some(victim) = select_eviction_victim(&body_pages, 16, true) {
            body_pages.remove(victim);
        }
        assert!(
            body_pages.len() < 16,
            "total snapshots exceeded 16 at page {page}"
        );
    }
    // Tip snapshot must always survive.
    assert_eq!(body_pages.last().copied(), Some(100));
    // Spacing near the tip (100) must be denser than near the beginning.
    let front_gap = body_pages[1] - body_pages[0];
    let back_gap = body_pages[body_pages.len() - 1] - body_pages[body_pages.len() - 2];
    assert!(
        back_gap <= front_gap,
        "expected denser snapshots near tip: back_gap={back_gap}, front_gap={front_gap}, pages={body_pages:?}"
    );
}

#[test]
#[ignore = "requires HLX_XETEX_BIN pointing to a checkpointable XeTeX/TeXpresso worker binary"]
fn optional_real_xetex_integration() {
    let Ok(bin) = std::env::var("HLX_XETEX_BIN") else {
        return;
    };
    let mut cfg = TexBridgeConfig::new(bin);
    cfg.handshake_mode = HandshakeMode::TeXpresso;
    let mut vfs = Vfs::new();
    let tex = "\
\\documentclass{article}
\\usepackage{amsmath}
\\begin{document}
\\section{Intro}
Hello $E = mc^2$.
\\newpage
Second page.
\\end{document}
";
    let root = vfs
        .mount_file("main.tex", tex.as_bytes().to_vec())
        .expect("mount");
    let mut backend = CheckpointedTexBackend::new(cfg).expect("new backend");
    backend.open_root(root, &vfs).expect("open_root");
    let out = backend
        .converge_background(&vfs, &CancelToken::new())
        .expect("compile real xetex");
    assert!(!out.pages.is_empty());
}

#[test]
fn exclamation_marks_in_other_lines_are_no_errors() {
    let mut vfs = Vfs::new();
    let root = vfs.mount_file("main.tex", b"x\n".as_slice()).unwrap();
    // LaTeX prints this for every document that begins with `\documentstyle`.
    let log =
        "    !!WARNING!!    !!WARNING!!\n\n This mode is old.\n! Undefined control sequence.\n";
    let diags = parse_tex_log(log, Some(root), &vfs, &mut SourceSpanStore::new());
    assert_eq!(diags.len(), 1);
    assert_eq!(diags[0].message, "Undefined control sequence.");
}

#[test]
fn lines_of_latin1_source_start_where_its_bytes_say() {
    let mut vfs = Vfs::new();
    let source = b"\xe9\xe9\xe9\nb\n".as_slice();
    let root = vfs.mount_file("main.tex", source).unwrap();
    let mut spans = SourceSpanStore::new();
    spans.ensure_indexed(root, &vfs).unwrap();
    let table = spans.span_table(root).unwrap();
    assert_eq!(table.entries()[1].range.start, 4);
}
