//! Bookmarks and destinations from TeX output to the PDF of a live session.
#![cfg(feature = "tex-bridge")]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use hlx_backend_tex::{StreamedTexBackend, TexPageStream, XdvBuilder, pt_to_sp};
use hlx_engine::{BackendKind, EngineConfig, ExportConfig, HotLatexEngine};
use hlx_vfs::EmptyBundleProvider;

fn page(number: i32, height: f64, specials: &[&str]) -> Vec<u8> {
    let mut xdv = XdvBuilder::new();
    if number == 1 {
        xdv.preamble(7, "engine");
    }
    xdv.bop(number).down4(pt_to_sp(100.0));
    for special in specials {
        xdv.special(special);
    }
    xdv.set_rule(pt_to_sp(height), pt_to_sp(50.0)).eop();
    xdv.into_bytes()
}

#[test]
fn bookmarks_reach_the_live_file_only_when_they_change() {
    const DEST: &str = "pdf:dest (b) [@thispage /XYZ @xpos @ypos null]";
    const MARK: &str = "pdf:out [] 1 <</Title(Mark)/A<</S/GoTo/D(b)>>>>";
    let stream = TexPageStream::new();
    let backend = StreamedTexBackend::new(stream.clone(), Arc::new(EmptyBundleProvider));
    let mut engine =
        HotLatexEngine::with_backend(EngineConfig::default(), Box::new(backend)).unwrap();
    engine.mount_file("main.tex", b"text".to_vec()).unwrap();
    let ship = |number, height, specials: &[&str]| {
        stream.push_page(page(number, height, specials), Vec::new());
    };
    ship(1, 10.0, &["pdf:docinfo <</Title(Live)>>"]);
    stream.checkpoint();
    ship(2, 10.0, &[DEST, MARK]);
    stream.finish(String::new());
    let pdf = engine.open_root("main.tex").unwrap().pdf_bytes;
    let pdf = String::from_utf8_lossy(&pdf);
    assert!(pdf.contains("(Mark)") && pdf.contains("(Live)"));

    let mut again = |height, specials: &[&str]| {
        stream.rewind(1);
        ship(2, height, specials);
        stream.finish(String::new());
        let patch = engine.drive_background_convergence().unwrap();
        patch.map(|patch| {
            let bytes = String::from_utf8_lossy(&patch.appended_bytes).into_owned();
            (bytes, patch.dirty_pages)
        })
    };
    // Only the drawing changes.
    let (bytes, dirty) = again(20.0, &[DEST, MARK]).unwrap();
    assert!(!bytes.contains("(Mark)") && !bytes.contains("/Limits"));
    assert_eq!(dirty, [1]);
    // Nothing changes.
    assert_eq!(again(20.0, &[DEST, MARK]), None);
    // Only the bookmark changes.
    let renamed = MARK.replace("Mark", "New");
    let (bytes, dirty) = again(20.0, &[DEST, &renamed]).unwrap();
    assert!(bytes.contains("(New)") && !bytes.contains("/Contents"));
    assert_eq!(dirty, Vec::<u32>::new());

    let exported = engine.export_pdf(ExportConfig::default()).unwrap();
    assert!(String::from_utf8_lossy(&exported).contains("Live</rdf:li>"));
}

/// Edits a `hyperref` document that the real worker typesets.
#[test]
#[ignore = "requires HLX_XETEX_BIN pointing to a checkpointable XeTeX/TeXpresso worker binary"]
fn real_worker_moves_bookmarks_with_their_sections() {
    if std::env::var_os("HLX_XETEX_BIN").is_none() {
        eprintln!("HLX_XETEX_BIN is not set; skipping");
        return;
    }
    let source = "\\documentclass{article}\n\
        \\usepackage[pdftitle={Tïtle},pdfauthor={A}]{hyperref}\n\\begin{document}\n\
        \\section{Übung}\nabc\n\\newpage\n\\section{Two}\nxyz\n\\end{document}\n";
    let mut engine = HotLatexEngine::new(EngineConfig {
        backend_kind: BackendKind::CheckpointedTex(Default::default()),
        ..EngineConfig::default()
    })
    .unwrap();
    let file = engine.mount_file("main.tex", source.as_bytes()).unwrap();
    let build = engine.open_root("main.tex").unwrap();
    assert!(build.diagnostics.is_empty(), "{:?}", build.diagnostics);
    let place = |engine: &HotLatexEngine, index: usize| {
        let properties = &engine.current_document().unwrap().properties;
        let Some(hlx_scene::LinkTarget::NamedDest(name)) = &properties.outline[index].target else {
            panic!("{:?}", properties.outline);
        };
        properties.destinations[name]
    };
    let properties = &engine.current_document().unwrap().properties;
    assert_eq!(properties.info.title.as_deref(), Some("Tïtle"));
    let titles: Vec<&str> = properties.outline.iter().map(|i| &*i.title).collect();
    assert_eq!(titles, ["Übung", "Two"]);
    let second = place(&engine, 1);
    assert_eq!(second.0, 1);

    // The viewport comes first, as in an editor.
    let mut edit = |text: &str, replacement: &str| {
        let at = source.find(text).unwrap();
        engine
            .apply_edit(file, at..at + text.len(), replacement)
            .unwrap();
        let mut appended = String::new();
        let patches = [
            engine.compile_viewport_now().unwrap(),
            engine.drive_background_convergence().unwrap(),
        ];
        for patch in patches.into_iter().flatten() {
            appended += &String::from_utf8_lossy(&patch.appended_bytes);
        }
        (appended, place(&engine, 1))
    };
    let (appended, place) = edit("xyz", "zyx");
    assert_eq!(place, second);
    for part in ["/Title", "/Limits", "/Outlines", "/Nums"] {
        assert!(!appended.contains(part), "{part}");
    }
    let (appended, place) = edit("abc", "abc\\newpage def");
    assert_eq!(place, (2, second.1));
    assert!(!appended.is_empty());
}
