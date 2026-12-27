//! T22: end-to-end checks of the LaTeX corpus in `tests/corpus`.
//!
//! Latency limits are asserted only in optimised builds:
//! `cargo test --release --test corpus_integration`.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use hlx_backend::{CompileOutput, CompilerBackend, FontSlot, builtin_font_bytes};
use hlx_backend_tex::{CheckpointedTexBackend, HandshakeMode, TexBridgeConfig, XdvTranslator};
use hlx_engine::{
    BackendKind, CancelToken, CompactionPolicy, DocumentMetadata, EngineConfig, ExportConfig,
    ExportProfile, HotLatexEngine, Severity,
};
use hlx_pdf_inc::{IncrementalPdfSession, PdfVersion, RevisionPatch, verify_xref_chain};
use hlx_render::{IncrementalPdfRenderer, RgbaPixmap};
use hlx_scene::{
    Color, ContentHash, DocumentScene, PageScene, Rect, ResourceRegistry, SceneItem, SceneKind,
    StructTag, diff_documents,
};
use hlx_spatial::{DEFAULT_DIRTY_PADDING_PT, compute_dirty_rects};
use hlx_vfs::{FileId, Vfs};

/// Largest revision that one edit may append.
const MAX_PATCH_BYTES: usize = 15 * 1024;
/// Slowest allowed viewport update after an edit, in optimised builds.
const MAX_WARM_MS: f64 = 25.0;
const DPI: f32 = 72.0;

static TEMP_COUNTER: AtomicUsize = AtomicUsize::new(0);
/// Held by each [`Project`], so parallel tests do not disturb each other's latency.
static TIMING: Mutex<()> = Mutex::new(());

// ---------------------------------------------------------------------------
// Corpus loading
// ---------------------------------------------------------------------------

fn corpus_dir(project: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/corpus")
        .join(project)
}

/// Returns every file below `dir` as `(relative path, bytes)`, sorted by path.
fn read_tree(dir: &Path) -> Vec<(String, Vec<u8>)> {
    fn visit(root: &Path, dir: &Path, out: &mut Vec<(String, Vec<u8>)>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                visit(root, &path, out);
            } else {
                let relative = path.strip_prefix(root).unwrap();
                let name = relative.to_str().unwrap().replace('\\', "/");
                out.push((name, std::fs::read(&path).unwrap()));
            }
        }
    }
    let mut files = Vec::new();
    visit(dir, dir, &mut files);
    files.sort();
    files
}

// ---------------------------------------------------------------------------
// External tools
// ---------------------------------------------------------------------------

struct TempPdf(PathBuf);

impl TempPdf {
    fn new(bytes: &[u8]) -> Self {
        let id = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("hlx_t22_{}_{id}.pdf", std::process::id()));
        std::fs::write(&path, bytes).unwrap();
        Self(path)
    }
}

impl Drop for TempPdf {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn assert_qpdf_check(bytes: &[u8], label: &str) {
    let file = TempPdf::new(bytes);
    let output = Command::new("qpdf")
        .arg("--check")
        .arg(&file.0)
        .output()
        .expect("qpdf must be installed");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success() && stderr.trim().is_empty() && !stdout.contains("WARNING"),
        "qpdf --check failed for {label}:\n{stdout}\n{stderr}"
    );
}

/// Rewrites the file with every stream decompressed and no object streams.
fn expand(bytes: &[u8]) -> String {
    let file = TempPdf::new(bytes);
    let output = Command::new("qpdf")
        .args(["--qdf", "--object-streams=disable"])
        .arg(&file.0)
        .arg("-")
        .output()
        .expect("qpdf must be installed");
    assert!(output.status.success());
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// Text of the whole file with runs of whitespace collapsed.
fn pdftotext(bytes: &[u8]) -> String {
    let file = TempPdf::new(bytes);
    let output = Command::new("pdftotext")
        .args(["-enc", "UTF-8"])
        .arg(&file.0)
        .arg("-")
        .output()
        .expect("pdftotext (poppler-utils) must be installed");
    assert!(output.status.success());
    let text = String::from_utf8_lossy(&output.stdout);
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn count(haystack: &[u8], needle: &[u8]) -> usize {
    haystack
        .windows(needle.len())
        .filter(|window| *window == needle)
        .count()
}

// ---------------------------------------------------------------------------
// Edit replay
// ---------------------------------------------------------------------------

struct Edit {
    file: &'static str,
    old: &'static str,
    new: &'static str,
    /// Position checked by sync and used as the viewport: `(file, text)` after the edit.
    probe: (&'static str, &'static str),
    /// Text that the probed page must show after the edit.
    shows: &'static str,
}

struct Project {
    engine: HotLatexEngine,
    files: Vec<(String, FileId, Vec<u8>)>,
    /// Appended revisions since the cold compile.
    revisions: usize,
    renderer: IncrementalPdfRenderer,
    _timing: MutexGuard<'static, ()>,
}

impl Project {
    fn open(name: &str, expected_pages: u32) -> Self {
        let timing = TIMING.lock().unwrap_or_else(PoisonError::into_inner);
        let config = EngineConfig {
            // Every revision is inspected, so none may be folded away.
            compaction_policy: CompactionPolicy {
                max_revisions: 0,
                max_dead_byte_ratio: 0.0,
            },
            doc_seed: Some([22; 16]),
            ..EngineConfig::default()
        };
        let mut engine = HotLatexEngine::new(config).unwrap();
        let files: Vec<_> = read_tree(&corpus_dir(name))
            .into_iter()
            .map(|(path, bytes)| {
                let id = engine.mount_file(&path, bytes.clone()).unwrap();
                (path, id, bytes)
            })
            .collect();

        let build = engine.open_root("main.tex").unwrap();
        assert!(
            build
                .diagnostics
                .iter()
                .all(|d| d.severity == Severity::Info),
            "{name} should compile cleanly: {:?}",
            build.diagnostics
        );
        assert!(build.converged, "{name} did not converge");
        assert_eq!(build.page_count, expected_pages, "{name} page count");
        assert_eq!(count(&build.pdf_bytes, b"%%EOF"), 1);
        assert_qpdf_check(&build.pdf_bytes, name);
        for page in &engine.current_document().unwrap().pages {
            assert_drawable(&page.items, page.size.width);
        }

        let mut renderer = IncrementalPdfRenderer::with_defaults();
        renderer.set_dpi(DPI).unwrap();
        renderer.load_pdf(build.pdf_bytes.into()).unwrap();
        Self {
            engine,
            files,
            revisions: 0,
            renderer,
            _timing: timing,
        }
    }

    fn file(&self, path: &str) -> (FileId, &str) {
        let (_, id, bytes) = self.files.iter().find(|f| f.0 == path).unwrap();
        (*id, std::str::from_utf8(bytes).unwrap())
    }

    fn locate(&self, (path, needle): (&str, &str)) -> (FileId, u32, u32) {
        let (id, text) = self.file(path);
        assert_eq!(text.matches(needle).count(), 1, "`{needle}` in {path}");
        let before = &text[..text.find(needle).unwrap()];
        let line = before.matches('\n').count() as u32;
        let col = before.len() - before.rfind('\n').map_or(0, |i| i + 1);
        (id, line, col as u32)
    }

    fn page_of(&self, probe: (&str, &str)) -> u32 {
        let (id, line, col) = self.locate(probe);
        let hits = self.engine.forward_sync(id, line, col);
        hits.first()
            .unwrap_or_else(|| panic!("no page for {probe:?}"))
            .page_index
    }

    fn record(&mut self, patch: Option<RevisionPatch>) -> usize {
        patch.map_or(0, |patch| {
            self.revisions += 1;
            patch.appended_bytes.len()
        })
    }

    fn apply(&mut self, edit: &Edit, probe_before: (&str, &str)) {
        let label = format!("{} `{}`", edit.file, edit.new);
        let before = self.engine.current_document().unwrap().clone();
        let page = self.page_of(probe_before);
        self.engine.set_viewport(page..=page);

        let (id, text) = self.file(edit.file);
        assert_eq!(text.matches(edit.old).count(), 1, "`{}`", edit.old);
        let start = text.find(edit.old).unwrap();
        let range = start..start + edit.old.len();
        let edited = text.replacen(edit.old, edit.new, 1);
        self.files.iter_mut().find(|f| f.1 == id).unwrap().2 = edited.into_bytes();

        let clock = Instant::now();
        self.engine.apply_edit(id, range, edit.new).unwrap();
        let viewport = self.engine.compile_viewport_now().unwrap();
        let warm_ms = clock.elapsed().as_secs_f64() * 1e3;
        let background = self.engine.drive_to_convergence().unwrap();

        let viewport_bytes = self.record(viewport);
        let background_bytes = self.record(background);
        println!(
            "{label}: {warm_ms:.2} ms, {viewport_bytes} B viewport, {background_bytes} B background"
        );
        assert!(
            viewport_bytes + background_bytes > 0,
            "{label} wrote nothing"
        );
        assert!(viewport_bytes < MAX_PATCH_BYTES, "{label} viewport patch");
        assert!(
            background_bytes < MAX_PATCH_BYTES,
            "{label} background patch"
        );
        if !cfg!(debug_assertions) {
            assert!(warm_ms < MAX_WARM_MS, "{label} took {warm_ms:.2} ms");
        }

        let pdf: Arc<[u8]> = self.engine.current_pdf_bytes().into();
        assert_eq!(count(&pdf, b"%%EOF"), self.revisions + 1, "{label}");
        verify_xref_chain(&pdf).unwrap();
        assert_qpdf_check(&pdf, &label);

        self.assert_sync(edit, &label);
        self.assert_tiles_match(&before, pdf, &label);
    }

    /// Source to page and back must return to the same line of the same file.
    fn assert_sync(&self, edit: &Edit, label: &str) {
        let (id, line, col) = self.locate(edit.probe);
        let hits = self.engine.forward_sync(id, line, col);
        assert!(!hits.is_empty(), "{label}: forward sync found nothing");
        let document = self.engine.current_document().unwrap();
        let shown: String = hits
            .iter()
            .map(|hit| text_in(&document.pages[hit.page_index as usize].items, hit.rect))
            .collect();
        assert!(
            shown.contains(edit.shows),
            "{label}: forward sync covers `{shown}`"
        );
        for hit in &hits {
            let x = hit.rect.x + hit.rect.width * 0.5;
            let y = hit.rect.y + hit.rect.height * 0.5;
            let back = self
                .engine
                .backward_sync(hit.page_index, x, y, 4.0)
                .unwrap_or_else(|| panic!("{label}: backward sync found nothing"));
            assert_eq!(back.location.file_id, id, "{label}");
            // A display equation answers with the line that opens it, so accept any earlier line
            // of the same paragraph.
            let (first, last) = (back.location.line as usize, line as usize);
            assert!(first <= last, "{label}: line {first} is after {last}");
            let source = self.file(edit.probe.0).1;
            assert!(
                source
                    .lines()
                    .skip(first)
                    .take(last - first)
                    .all(|l| !l.trim().is_empty()),
                "{label}: backward sync left the paragraph (line {first}, expected {last})"
            );
        }
    }

    /// Redrawing only the dirty tiles must equal drawing every page from scratch.
    fn assert_tiles_match(&mut self, before: &DocumentScene, pdf: Arc<[u8]>, label: &str) {
        let after = self.engine.current_document().unwrap();
        assert_eq!(before.pages.len(), after.pages.len(), "{label}");
        let dirty: Vec<(u32, Vec<Rect>)> = before
            .pages
            .iter()
            .zip(&after.pages)
            .enumerate()
            .map(|(index, (old, new))| {
                let rects = compute_dirty_rects(old, new, DEFAULT_DIRTY_PADDING_PT).unwrap();
                (index as u32, rects)
            })
            .filter(|(_, rects)| !rects.is_empty())
            .collect();
        assert!(!dirty.is_empty(), "{label} changed no pixels");

        // Fill the tile cache from the old revision first, or nothing would be reused.
        for (page, _) in &dirty {
            self.renderer.stitch_page(*page).unwrap();
        }
        self.renderer
            .apply_invalidation(Arc::clone(&pdf), &dirty)
            .unwrap();
        let mut fresh = IncrementalPdfRenderer::with_defaults();
        fresh.set_dpi(DPI).unwrap();
        fresh.load_pdf(pdf).unwrap();
        for (page, _) in &dirty {
            let tiles = self.renderer.stitch_page(*page).unwrap();
            let full = fresh.render_page(*page, DPI).unwrap();
            assert_eq!((tiles.width, tiles.height), (full.width, full.height));
            assert!(tiles.pixels == full.pixels, "{label}: page {page} differs");
        }
    }

    fn replay(&mut self, edits: &[Edit]) {
        for edit in edits {
            // The probe may be the edited text itself, which does not exist yet.
            let before = if edit.probe.0 == edit.file && edit.new.contains(edit.probe.1) {
                (edit.file, edit.old)
            } else {
                edit.probe
            };
            self.apply(edit, before);
        }
    }

    /// Exports the edited document and returns it with every stream expanded.
    fn assert_accessible_export(&self, title: &str, phrases: &[&str]) -> String {
        let pdf = self
            .engine
            .export_pdf(ExportConfig {
                profile: ExportProfile::PdfA4AndUA2,
                metadata: DocumentMetadata {
                    title: Some(title.to_owned()),
                    language: "en-GB".to_owned(),
                    ..DocumentMetadata::default()
                },
                doc_seed: [22; 16],
            })
            .unwrap();
        assert_qpdf_check(&pdf, title);
        assert_eq!(count(&pdf, b"%%EOF"), 1);
        // Validators must be able to read the XMP packet without decompressing anything.
        for marker in [
            "<pdfaid:part>4</pdfaid:part>",
            "<pdfuaid:part>2</pdfuaid:part>",
        ] {
            assert_eq!(count(&pdf, marker.as_bytes()), 1, "{title}: {marker}");
        }
        let expanded = expand(&pdf);
        for marker in [
            "/DestOutputProfile",
            "sRGB",
            "/StructTreeRoot",
            "/ToUnicode",
        ] {
            assert!(expanded.contains(marker), "{title}: no {marker}");
        }
        let text = pdftotext(&pdf);
        for phrase in phrases {
            assert!(text.contains(phrase), "{title}: `{phrase}` not extracted");
        }
        expanded
    }
}

/// Text must stay inside the page and never use glyph 0, which viewers draw as a box.
fn assert_drawable(items: &[SceneItem], page_width: f64) {
    for item in items {
        match &item.kind {
            SceneKind::GlyphRun(run) => {
                let text = run.unicode_text();
                assert!(
                    run.glyphs.iter().all(|glyph| glyph.glyph_id != 0),
                    "missing glyph in `{text}`"
                );
                assert!(
                    item.bbox.x >= 0.0 && item.bbox.max_x() <= page_width,
                    "`{text}` leaves the page"
                );
            }
            SceneKind::Group(group) => assert_drawable(&group.children, page_width),
            _ => {}
        }
    }
}

fn text_in(items: &[SceneItem], rect: Rect) -> String {
    let mut out = String::new();
    for item in items {
        let overlaps = item.bbox.x < rect.max_x()
            && rect.x < item.bbox.max_x()
            && item.bbox.y < rect.max_y()
            && rect.y < item.bbox.max_y();
        if !overlaps {
            continue;
        }
        match &item.kind {
            SceneKind::GlyphRun(run) => out.push_str(&run.unicode_text()),
            SceneKind::Group(group) => out.push_str(&text_in(&group.children, rect)),
            _ => {}
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Rust backend
// ---------------------------------------------------------------------------

#[test]
fn corpus_stays_small() {
    let bytes: usize = read_tree(&corpus_dir(""))
        .iter()
        .map(|(_, bytes)| bytes.len())
        .sum();
    assert!(bytes < 200 * 1024, "corpus is {bytes} bytes");
}

#[test]
fn ieee_twocolumn_paper() {
    let mut project = Project::open("ieee_twocolumn", 3);
    project.replay(&[
        Edit {
            file: "main.tex",
            old: "Interactive editors therefore show",
            new: "Interactive editors still show",
            probe: ("main.tex", "Interactive editors still show"),
            shows: "still",
        },
        Edit {
            file: "main.tex",
            old: r"\gamma \log_{16} N \label",
            new: r"\omega \log_{16} N \label",
            probe: ("main.tex", r"\omega \log_{16} N \label"),
            shows: "ω",
        },
        Edit {
            file: "main.tex",
            old: r"standard permits \cite{iso32000}",
            new: r"standard permits \cite{iso32000,wagner1998efficient}",
            probe: ("main.tex", r"\cite{iso32000,wagner1998efficient}"),
            shows: "[4, 6]",
        },
        Edit {
            file: "refs.bib",
            old: "Breaking paragraphs into lines",
            new: "Breaking whole paragraphs into lines",
            probe: ("main.tex", r"\bibliography{refs}"),
            shows: "whole",
        },
        Edit {
            file: "main.tex",
            old: "Append (KB) & 2.4",
            new: "Append (KB) & 2.6",
            probe: ("main.tex", "Append (KB) & 2.6"),
            shows: "2.6",
        },
    ]);
    project.assert_accessible_export(
        "Delta-Bounded Document Compilation",
        &[
            "Interactive editors still show",
            "standard permits [4, 6]",
            "Breaking whole paragraphs into lines",
        ],
    );
}

#[test]
fn thesis_across_files() {
    let mut project = Project::open("thesis_multifile", 60);
    project.replay(&[
        Edit {
            file: "chapters/ch4.tex",
            old: "In summary, font subsets preserves",
            new: "In summary, font subsetting preserves",
            probe: ("chapters/ch4.tex", "In summary, font subsetting preserves"),
            shows: "subsetting",
        },
        Edit {
            file: "chapters/ch2.tex",
            old: r"R_{12}(t) = \int_{0}^{t} \lambda(s) \, ds + \epsilon",
            new: r"R_{12}(t) = \int_{0}^{t} \lambda(s) \, ds + \omega",
            probe: (
                "chapters/ch2.tex",
                r"R_{12}(t) = \int_{0}^{t} \lambda(s) \, ds + \omega",
            ),
            shows: "ω",
        },
        Edit {
            file: "chapters/ch1.tex",
            old: r"\cite{driscoll1989persistent}",
            new: r"\cite{driscoll1989persistent,guttman1984rtrees}",
            probe: (
                "chapters/ch1.tex",
                r"\cite{driscoll1989persistent,guttman1984rtrees}",
            ),
            shows: "[3, 4]",
        },
        Edit {
            file: "refs.bib",
            old: "Making data structures persistent",
            new: "Making linked data structures persistent",
            probe: ("main.tex", r"\bibliography{refs}"),
            shows: "linked",
        },
        Edit {
            file: "chapters/ch5.tex",
            old: "This chapter develops evaluation in nine steps",
            new: "This chapter develops the evaluation in nine steps",
            probe: (
                "chapters/ch5.tex",
                "This chapter develops the evaluation in nine steps",
            ),
            shows: "the evaluation",
        },
    ]);
    project.assert_accessible_export(
        "Incremental Computation for Document Preparation",
        &[
            "In summary, font subsetting preserves",
            "Making linked data structures persistent",
            "develops the evaluation in nine steps",
        ],
    );
}

#[test]
fn accessible_report() {
    let mut project = Project::open("accessible_report", 3);
    let alts = figure_alts(project.engine.current_document().unwrap());
    assert_eq!(alts.len(), 2);
    assert!(alts[0].starts_with("Bar chart of twelve monthly means."));
    assert!(alts[1].starts_with("Schematic of five stations"));

    project.replay(&[
        Edit {
            file: "main.tex",
            old: "ferry terminal remains the only site",
            new: "ferry terminal is the only site",
            probe: ("main.tex", "ferry terminal is the only site"),
            shows: "is the only site",
        },
        Edit {
            file: "main.tex",
            old: r"\frac{1}{n(n-1)}",
            new: r"\frac{1}{n(n-2)}",
            probe: ("main.tex", r"\frac{1}{n(n-2)}"),
            shows: "2",
        },
        Edit {
            file: "main.tex",
            old: r"\subsubsection{Calibration}",
            new: r"\subsubsection{Sensor Calibration}",
            probe: ("main.tex", r"\subsubsection{Sensor Calibration}"),
            shows: "Sensor Calibration",
        },
        Edit {
            file: "main.tex",
            old: "Position of the five monitoring stations.",
            new: "Position of all five monitoring stations.",
            probe: ("main.tex", "Position of all five monitoring stations."),
            shows: "all five",
        },
        Edit {
            file: "main.tex",
            old: "Lighthouse & 9.1",
            new: "Lighthouse & 9.3",
            probe: ("main.tex", "Lighthouse & 9.3"),
            shows: "9.3",
        },
    ]);
    let pdf = project.assert_accessible_export(
        "Harbour Air Quality",
        &[
            "ferry terminal is the only site",
            "2.1.2 Sensor Calibration",
            "Position of all five monitoring stations.",
        ],
    );
    for tag in ["/S /H1", "/S /H2", "/S /H3", "/S /Figure", "/S /Formula"] {
        assert!(pdf.contains(tag), "no {tag} structure element");
    }
    assert!(pdf.contains("Bar chart of twelve monthly means."));
}

/// Alternative text of every figure, in reading order.
fn figure_alts(document: &DocumentScene) -> Vec<&str> {
    fn visit<'a>(items: &'a [SceneItem], out: &mut Vec<&'a str>) {
        for item in items {
            if let Some(StructTag::Figure { alt_text }) = &item.struct_tag {
                out.push(alt_text);
            }
            if let SceneKind::Group(group) = &item.kind {
                visit(&group.children, out);
            }
        }
    }
    let mut out = Vec::new();
    for page in &document.pages {
        visit(&page.items, &mut out);
    }
    out
}

// ---------------------------------------------------------------------------
// XeTeX backend
// ---------------------------------------------------------------------------

/// Builds a PDF of a recorded XDV file, for which no fonts are at hand. A built-in font stands in for
/// every TeX font, so drawings are exact and text only keeps its position and colour.
fn pdf_with_stand_in_fonts(document: &DocumentScene) -> IncrementalPdfSession {
    let mut session = IncrementalPdfSession::new(PdfVersion::Pdf20, [22; 16]);
    let font = builtin_font_bytes(FontSlot::SerifRegular);
    for resource in document.resources.fonts() {
        session.provide_font_bytes(resource.content_hash, font.to_vec());
    }
    session
        .initialize(document, &document.resources)
        .expect("initial PDF");
    session
}

/// Fill colours used anywhere on the page.
fn fills(items: &[SceneItem]) -> Vec<Color> {
    let mut out = Vec::new();
    for item in items {
        match &item.kind {
            SceneKind::Path(path) => out.extend(path.fill.as_ref().map(|fill| fill.color)),
            SceneKind::Group(group) => out.extend(fills(&group.children)),
            _ => {}
        }
    }
    out
}

fn has_clip(items: &[SceneItem]) -> bool {
    items.iter().any(|item| match &item.kind {
        SceneKind::Group(group) => group.clip.is_some() || has_clip(&group.children),
        _ => false,
    })
}

fn recorded_tikz_slides() -> DocumentScene {
    let xdv = std::fs::read(corpus_dir("tikz_slides").join("main.xdv")).unwrap();
    let mut translator = XdvTranslator::default();
    let mut resources = ResourceRegistry::new();
    let pages = translator.push_bytes(&xdv, &mut resources, None).unwrap();
    assert!(translator.warnings().is_empty());
    DocumentScene::new(pages, resources).unwrap()
}

#[test]
fn tikz_slides_from_recorded_xdv() {
    let document = recorded_tikz_slides();
    let pages = &document.pages;
    assert_eq!(pages.len(), 3);

    let accent = Color::rgb8(0, 102, 178);
    let warm = Color::rgb8(230, 120, 30);
    let bars = fills(&pages[1].items);
    assert!(bars.contains(&accent) && bars.contains(&warm), "{bars:?}");
    assert!(has_clip(&pages[2].items));

    let session = pdf_with_stand_in_fonts(&document);
    assert_qpdf_check(session.full_bytes(), "tikz_slides");

    // The second bar of slide 2 is 6 * 0.45 cm tall and centred 3 cm right of the axis.
    let mut renderer = IncrementalPdfRenderer::with_defaults();
    renderer.load_pdf(session.full_bytes().into()).unwrap();
    let slide = renderer.render_page(1, DPI).unwrap();
    let warm_pixels = (0..slide.height)
        .flat_map(|y| (0..slide.width).map(move |x| (x, y)))
        .filter(|&(x, y)| {
            let pixel = slide.pixel_at(x, y).unwrap();
            pixel
                .iter()
                .zip([230, 120, 30, 255])
                .all(|(a, e): (&u8, u8)| a.abs_diff(e) <= 2)
        })
        .count() as f64;
    let pt_per_cm = 72.0 / 2.54;
    let expected = 1.2 * 6.0 * 0.45 * pt_per_cm * pt_per_cm;
    assert!(
        (warm_pixels / expected - 1.0).abs() < 0.05,
        "bar covers {warm_pixels} px, expected about {expected:.0}"
    );
}

/// Share of pixels whose brightness agrees within 25 %, from 0 to 1.
fn similarity(ours: &RgbaPixmap, reference: &RgbaPixmap) -> f64 {
    let luma = |pixmap: &RgbaPixmap, x, y| {
        let [r, g, b, _] = pixmap.pixel_at(x, y).unwrap_or([255; 4]);
        (u32::from(r) * 299 + u32::from(g) * 587 + u32::from(b) * 114) / 1000
    };
    let (width, height) = (
        ours.width.max(reference.width),
        ours.height.max(reference.height),
    );
    let same = (0..height)
        .flat_map(|y| (0..width).map(move |x| (x, y)))
        .filter(|&(x, y)| luma(ours, x, y).abs_diff(luma(reference, x, y)) < 64)
        .count();
    same as f64 / f64::from(width * height)
}

/// Compiles `project` with plain `xelatex` and `bibtex` often enough to settle citations, references
/// and the table of contents, or returns `None` when they are not installed.
fn reference_pdf(project: &str) -> Option<Vec<u8>> {
    let id = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let out = std::env::temp_dir().join(format!("hlx_t22_ref_{}_{id}", std::process::id()));
    std::fs::create_dir_all(&out).unwrap();
    for run in 0..4 {
        if run == 1 {
            let _ = Command::new("bibtex")
                .arg("main")
                .env("BIBINPUTS", format!("{}:", corpus_dir(project).display()))
                .current_dir(&out)
                .output();
        }
        let _ = Command::new("xelatex")
            .args(["-interaction=batchmode", "-output-directory"])
            .arg(&out)
            .arg("main.tex")
            .current_dir(corpus_dir(project))
            .output();
    }
    let pdf = std::fs::read(out.join("main.pdf")).ok();
    let _ = std::fs::remove_dir_all(&out);
    pdf
}

/// Hands the fonts loaded by the backend to the PDF writer.
fn provide_fonts(session: &mut IncrementalPdfSession, output: &CompileOutput) {
    for (&hash, bytes) in &output.font_data {
        session.provide_font_bytes(hash, bytes.to_vec());
    }
}

/// Edits `file` of a corpus project under a real worker and checks the result against a fresh
/// compile of the edited project and, when installed, against plain `xelatex`.
fn run_xetex_parity(project: &str, file: &str, old: &str, new: &str) {
    let Some(binary) = std::env::var_os("HLX_XETEX_BIN") else {
        eprintln!("HLX_XETEX_BIN is not set; skipping {project}");
        return;
    };
    let mut config = TexBridgeConfig::new(binary);
    config.handshake_mode = HandshakeMode::TeXpresso;
    let mut backend = CheckpointedTexBackend::new(config.clone()).unwrap();

    let mut vfs = Vfs::new();
    let files = read_tree(&corpus_dir(project));
    for (path, bytes) in &files {
        vfs.mount_file(path, bytes.clone()).unwrap();
    }
    let root = vfs.file_id("main.tex").unwrap().unwrap();
    backend.open_root(root, &vfs).unwrap();
    let cancel = CancelToken::new();
    let clock = Instant::now();
    let cold = backend.converge_background(&vfs, &cancel).unwrap();
    let cold_ms = clock.elapsed().as_secs_f64() * 1e3;
    assert!(
        cold.diagnostics
            .iter()
            .all(|d| d.severity != Severity::Error),
        "{project}: {:?}",
        cold.diagnostics
    );
    let before = cold.to_document_scene();
    let mut session = IncrementalPdfSession::new(PdfVersion::Pdf20, [22; 16]);
    for (_, bytes) in &files {
        session.provide_image_bytes(ContentHash::hash_bytes(bytes), bytes.clone());
    }
    provide_fonts(&mut session, &cold);
    session.initialize(&before, &before.resources).unwrap();

    // A mid-document edit makes the worker roll back to an earlier forked checkpoint.
    let text = std::fs::read_to_string(corpus_dir(project).join(file)).unwrap();
    let start = text.find(old).unwrap();
    let edited = vfs.file_id(file).unwrap().unwrap();
    let summary = vfs
        .apply_edit(edited, start..start + old.len(), new)
        .unwrap();
    let clock = Instant::now();
    backend.notify_edit(&summary, &vfs);
    let warm = backend.converge_background(&vfs, &cancel).unwrap();
    let rollback_ms = clock.elapsed().as_secs_f64() * 1e3;
    let after = warm.to_document_scene();
    assert_eq!(before.pages.len(), after.pages.len(), "{project}");
    let resumed = backend.last_run_stats().resumed_from_snapshot;
    assert!(resumed.is_some(), "{project} restarted from scratch");

    let mut fresh_backend = CheckpointedTexBackend::new(config).unwrap();
    fresh_backend.open_root(root, &vfs).unwrap();
    let fresh = fresh_backend.converge_background(&vfs, &cancel).unwrap();
    let hashes = |pages: &[Arc<PageScene>]| pages.iter().map(|p| p.pdf_hash).collect::<Vec<_>>();
    assert_eq!(hashes(&warm.pages), hashes(&fresh.pages), "{project}");
    provide_fonts(&mut session, &warm);
    session
        .apply_diff(&diff_documents(&before, &after), &after, &after.resources)
        .unwrap()
        .expect("the edit changes the PDF");
    assert_qpdf_check(session.full_bytes(), project);
    println!(
        "{project}: cold {cold_ms:.0} ms, rollback to page {resumed:?} and recompile {rollback_ms:.0} ms"
    );

    if let Some(reference) = reference_pdf(project) {
        let lowest = print_similarity(project, session.full_bytes(), reference);
        assert!(lowest > 0.99, "similarity is only {lowest:.3}");
    }
}

/// Prints the similarity of each page and returns the lowest.
fn print_similarity(project: &str, pdf: &[u8], reference: Vec<u8>) -> f64 {
    let mut ours = IncrementalPdfRenderer::with_defaults();
    ours.load_pdf(pdf.into()).unwrap();
    let mut theirs = IncrementalPdfRenderer::with_defaults();
    theirs.load_pdf(reference.into()).unwrap();
    assert_eq!(ours.page_count(), theirs.page_count(), "{project}");
    let mut lowest = 1.0f64;
    for page in 0..ours.page_count() {
        let score = similarity(
            &ours.render_page(page, DPI).unwrap(),
            &theirs.render_page(page, DPI).unwrap(),
        );
        println!("{project} page {}: similarity {score:.3}", page + 1);
        lowest = lowest.min(score);
    }
    lowest
}

#[test]
#[ignore = "requires xelatex with TikZ on PATH"]
fn tikz_slides_match_xelatex() {
    let reference = reference_pdf("tikz_slides").expect("xelatex output");
    let session = pdf_with_stand_in_fonts(&recorded_tikz_slides());
    let lowest = print_similarity("tikz_slides", session.full_bytes(), reference);
    assert!(lowest > 0.97, "similarity is only {lowest:.3}");
}

#[test]
#[ignore = "requires HLX_XETEX_BIN pointing to a checkpointable XeTeX/TeXpresso worker binary"]
fn xetex_parity_ieee_twocolumn() {
    run_xetex_parity(
        "ieee_twocolumn",
        "main.tex",
        "Interactive editors therefore show",
        "Interactive editors still show",
    );
}

#[test]
#[ignore = "requires HLX_XETEX_BIN pointing to a checkpointable XeTeX/TeXpresso worker binary"]
fn xetex_parity_tikz_slides() {
    run_xetex_parity(
        "tikz_slides",
        "main.tex",
        "rectangle (\\x+0.6,\\h)",
        "rectangle (\\x+0.5,\\h)",
    );
}

#[test]
#[ignore = "requires HLX_XETEX_BIN pointing to a checkpointable XeTeX/TeXpresso worker binary"]
fn xetex_parity_thesis_multifile() {
    run_xetex_parity(
        "thesis_multifile",
        "chapters/ch5.tex",
        "A careful account of trace collection",
        "A careful summary of trace collection",
    );
}

/// Edits a paper and its `.bib` file under a real worker, with BibTeX from the TeX installation.
#[test]
#[ignore = "requires HLX_XETEX_BIN pointing to a checkpointable XeTeX/TeXpresso worker binary"]
fn xetex_citations_follow_edits() {
    if std::env::var_os("HLX_XETEX_BIN").is_none() {
        eprintln!("HLX_XETEX_BIN is not set; skipping");
        return;
    }
    let mut engine = HotLatexEngine::new(EngineConfig {
        backend_kind: BackendKind::CheckpointedTex(TexBridgeConfig::default()),
        ..EngineConfig::default()
    })
    .unwrap();
    let mut sources = BTreeMap::from([
        (
            "main.tex",
            "\\documentclass{article}\n\\begin{document}\nFirst \\cite{one}.\n\
             \\bibliographystyle{plain}\n\\bibliography{refs}\n\\end{document}\n"
                .to_owned(),
        ),
        (
            "refs.bib",
            "@book{one, title={Alpha}, author={A. Author}, publisher={P}, year=2001}\n\
             @book{two, title={Beta}, author={B. Bauthor}, publisher={P}, year=2002}\n"
                .to_owned(),
        ),
    ]);
    let ids: BTreeMap<_, _> = sources
        .iter()
        .map(|(&path, text)| {
            let id = engine.mount_file(path, text.as_bytes().to_vec());
            (path, id.unwrap())
        })
        .collect();
    engine.open_root("main.tex").unwrap();
    while engine.step_sync().unwrap() {}
    let text = pdftotext(engine.current_pdf_bytes());
    assert!(
        text.contains("First [1]") && text.contains("Alpha"),
        "{text}"
    );

    let mut edit = |file: &str, old: &str, new: &str| {
        let source = sources.get_mut(file).unwrap();
        let start = source.find(old).unwrap();
        source.replace_range(start..start + old.len(), new);
        engine
            .apply_edit(ids[file], start..start + old.len(), new)
            .unwrap();
        while engine.step_sync().unwrap() {}
        assert_qpdf_check(engine.current_pdf_bytes(), "citations");
        let text = pdftotext(engine.current_pdf_bytes());
        (text, engine.diagnostics().to_vec())
    };

    let (text, _) = edit("refs.bib", "Alpha", "Gamma");
    assert!(text.contains("Gamma") && !text.contains("Alpha"), "{text}");

    let (text, _) = edit("main.tex", "\\cite{one}", "\\cite{one,two}");
    assert!(
        text.contains("First [1, 2]") && text.contains("Beta"),
        "{text}"
    );

    // A faulty entry is reported at its line and leaves the other citations alone.
    let (text, diagnostics) = edit("refs.bib", "{Beta},", "{Beta}");
    assert!(text.contains("Gamma"), "{text}");
    let error = diagnostics.iter().find(|d| d.message.contains("BibTeX"));
    let location = error.and_then(|d| d.location).expect("a located error");
    assert_eq!(location.line, 1, "{error:?}");

    let (text, diagnostics) = edit("refs.bib", "{Beta}", "{Beta},");
    assert!(
        text.contains("First [1, 2]") && text.contains("Beta"),
        "{text}"
    );
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
}
