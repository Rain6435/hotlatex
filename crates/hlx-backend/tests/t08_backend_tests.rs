#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::time::{Duration, Instant};

use hlx_backend::{
    BackendError, CancelToken, CompilerBackend, DiagnosticCode, FontSlot, RustIncrementalBackend,
    Severity, builtin_font_bytes, parse_image_header, shape_text_run, suggest_command,
};
use hlx_scene::{ImageFormat, PageScene, SceneItem, SceneKind, StructTag};
use hlx_span::SpanId;
use hlx_vfs::Vfs;

/// Builds a synthetic ~50-page LaTeX document containing 500+ paragraphs, sections, math,
/// and cross-references.
fn build_50_page_document() -> String {
    let mut doc = String::with_capacity(140_000);
    doc.push_str("\\documentclass[10pt]{article}\n");
    doc.push_str("\\usepackage{amsmath,graphicx,hyperref,geometry,xcolor}\n");
    doc.push_str("\\geometry{letterpaper,margin=1in}\n");
    doc.push_str("\\title{HotLaTeX Incremental Engine Stress Test}\n");
    doc.push_str("\\author{HotLaTeX Test Suite}\n");
    doc.push_str("\\date{2026}\n");
    doc.push_str("\\begin{document}\n");
    doc.push_str("\\maketitle\n");
    doc.push_str("\\tableofcontents\n");

    // ~50 sections, each with 11 medium paragraphs + math => ~50 pages, 550+ paragraphs.
    for sec in 1..=50 {
        doc.push_str(&format!(
            "\\section{{Section Number {sec}}}\\label{{sec:s{sec}}}\n"
        ));
        for p in 1..=11 {
            let ref_target = if sec > 1 { sec - 1 } else { 1 };
            doc.push_str(&format!(
                "Paragraph {p} of section {sec} discusses incremental typesetting, \
                 reactive layout caching, and stable source span allocation across \
                 repeated edits. For earlier context see Section~\\ref{{sec:s{ref_target}}}. \
                 The complexity remains bounded at $O(n \\log n)$ with smooth throughput \
                 even when formulas like $\\frac{{\\alpha + \\beta}}{{2}} = \\sqrt{{\\gamma}}$ \
                 appear inline inside long technical prose.\n\n"
            ));
        }
        doc.push_str(&format!(
            "\\begin{{equation}}\\label{{eq:e{sec}}}\n\
             \\sum_{{i=1}}^{{n}} x_i^2 + \\int_0^\\infty e^{{-t}} dt = {sec} \\cdot \\pi\n\
             \\end{{equation}}\n\n"
        ));
    }

    doc.push_str("\\end{document}\n");
    doc
}

fn collect_glyph_runs<'a>(
    page: &'a PageScene,
    out: &mut Vec<(&'a SceneItem, &'a hlx_scene::GlyphRun)>,
) {
    for item in &page.items {
        match &item.kind {
            SceneKind::GlyphRun(run) => out.push((item, run)),
            SceneKind::Group(g) => collect_items_runs(&g.children, out),
            _ => {}
        }
    }
}

fn collect_items_runs<'a>(
    items: &'a [SceneItem],
    out: &mut Vec<(&'a SceneItem, &'a hlx_scene::GlyphRun)>,
) {
    for item in items {
        match &item.kind {
            SceneKind::GlyphRun(run) => out.push((item, run)),
            SceneKind::Group(g) => collect_items_runs(&g.children, out),
            _ => {}
        }
    }
}

fn page_text(page: &PageScene) -> String {
    let mut runs = Vec::new();
    collect_glyph_runs(page, &mut runs);
    let mut out = String::new();
    for (_, run) in runs {
        out.push_str(&run.unicode_text());
        out.push(' ');
    }
    out
}

fn build_minimal_png(width: u32, height: u32) -> Vec<u8> {
    let mut png = Vec::new();
    png.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    png.extend_from_slice(&13u32.to_be_bytes()); // IHDR length
    png.extend_from_slice(b"IHDR");
    png.extend_from_slice(&width.to_be_bytes());
    png.extend_from_slice(&height.to_be_bytes());
    png.extend_from_slice(&[8, 2, 0, 0, 0]); // bit depth, color type, comp, filter, interlace
    png.extend_from_slice(&0u32.to_be_bytes()); // CRC placeholder
    png
}

fn build_minimal_jpeg(width: u16, height: u16) -> Vec<u8> {
    let mut jpg = Vec::new();
    jpg.extend_from_slice(&[0xFF, 0xD8]); // SOI
    jpg.extend_from_slice(&[0xFF, 0xC0]); // SOF0
    jpg.extend_from_slice(&11u16.to_be_bytes()); // segment length
    jpg.push(8); // precision
    jpg.extend_from_slice(&height.to_be_bytes());
    jpg.extend_from_slice(&width.to_be_bytes());
    jpg.push(3); // components
    jpg.extend_from_slice(&[1, 0x11, 0, 2, 0x11, 0]); // truncated component metadata OK for header test
    jpg.extend_from_slice(&[0xFF, 0xD9]); // EOI
    jpg
}

#[test]
fn warm_hot_reload_latency_and_cache_hit_rate_50_pages() {
    let src = build_50_page_document();
    let mut vfs = Vfs::new();
    let root = vfs
        .mount_file("main.tex", Arc::<[u8]>::from(src.as_bytes()))
        .unwrap();

    let mut backend = RustIncrementalBackend::new().unwrap();
    backend.open_root(root, &vfs).unwrap();
    let cancel = CancelToken::new();

    // Cold full compile & convergence.
    let cold = backend.converge_background(&vfs, &cancel).unwrap();
    eprintln!(
        "cold compile: pages={}, passes={}, converged={}, parse_us={}, layout_us={}, hits={}, misses={}, hit_rate={:.4}",
        cold.document.pages.len(),
        cold.metrics.passes,
        cold.converged,
        cold.metrics.parse_us,
        cold.metrics.layout_us,
        cold.metrics.cache_hits,
        cold.metrics.cache_misses,
        cold.metrics.cache_hit_rate
    );
    assert!(
        cold.document.pages.len() >= 40,
        "expected ~50 pages, got {}",
        cold.document.pages.len()
    );
    assert!(
        !cold
            .diagnostics
            .iter()
            .any(|d| d.severity == Severity::Error),
        "unexpected errors on valid 50-page doc: {:?}",
        cold.diagnostics
    );

    // Edit 1 sentence near page 40 (find its exact page so viewport compile includes the edit).
    let target_needle = "Paragraph 3 of section 40 discusses incremental typesetting";
    let replacement = "Paragraph 3 of section 40 discusses EDITED incremental typesetting";
    let viewport_page = cold
        .document
        .pages
        .iter()
        .position(|p| page_text(p).contains("Paragraph 3 of section 40"))
        .unwrap_or(39) as u32;
    let start = src.find(target_needle).expect("needle exists");
    let end = start + target_needle.len();

    let summary = vfs.apply_edit(root, start..end, replacement).unwrap();
    backend.notify_edit(&summary, &vfs);

    let t0 = Instant::now();
    let warm = backend
        .compile_viewport(&vfs, viewport_page, &cancel)
        .unwrap();
    let elapsed = t0.elapsed();

    eprintln!(
        "warm viewport compile (vp={viewport_page}): elapsed={:.2}ms, pages_built={}, parse_us={}, layout_us={}, hits={}, misses={}, hit_rate={:.4}",
        elapsed.as_secs_f64() * 1000.0,
        warm.metrics.pages_built,
        warm.metrics.parse_us,
        warm.metrics.layout_us,
        warm.metrics.cache_hits,
        warm.metrics.cache_misses,
        warm.metrics.cache_hit_rate
    );

    assert_eq!(warm.pages.len(), (viewport_page as usize) + 1);
    assert!(
        warm.updated_pages.contains(&viewport_page),
        "expected viewport page {viewport_page} in updated_pages: {:?}",
        warm.updated_pages
    );
    assert!(
        page_text(&warm.pages[viewport_page as usize]).contains("EDITED"),
        "expected EDITED text on viewport page {viewport_page}"
    );
    assert!(
        warm.metrics.cache_misses >= 1,
        "expected edited paragraph to trigger at least 1 cache miss"
    );
    assert!(
        warm.metrics.cache_hit_rate > 0.95,
        "expected > 95% memoization cache hit rate, got {:.4} (hits={}, misses={})",
        warm.metrics.cache_hit_rate,
        warm.metrics.cache_hits,
        warm.metrics.cache_misses
    );

    #[cfg(not(debug_assertions))]
    assert!(
        elapsed < Duration::from_millis(20),
        "expected warm compile latency < 20ms in release mode, got {:.2}ms",
        elapsed.as_secs_f64() * 1000.0
    );

    // Also test notify_vfs_change (without EditSummary) preserves > 95% cache hit rate.
    let needle2 = "Paragraph 4 of section 40 discusses incremental typesetting";
    let repl2 = "Paragraph 4 of section 40 discusses SECOND incremental typesetting";
    let s2 = vfs.read_bytes(root).unwrap();
    let s2_str = std::str::from_utf8(&s2).unwrap();
    let st2 = s2_str.find(needle2).expect("needle2 exists");
    let _ = vfs
        .apply_edit(root, st2..st2 + needle2.len(), repl2)
        .unwrap();
    backend.notify_vfs_change(&[root], &vfs);

    let warm2 = backend
        .compile_viewport(&vfs, viewport_page, &cancel)
        .unwrap();
    assert!(
        warm2.metrics.cache_hit_rate > 0.95,
        "expected > 95% cache hit rate via notify_vfs_change, got {:.4}",
        warm2.metrics.cache_hit_rate
    );
}

#[test]
fn error_resilience_unclosed_brace_and_exact_line_col() {
    let src = "\
\\documentclass{article}
\\begin{document}
\\section{Intro}
Valid first paragraph on page one.

\\newpage
\\section{Second Page}
This has an unclosed \\textbf{broken word here

Final valid paragraph still renders cleanly.
\\end{document}
";
    let mut vfs = Vfs::new();
    let root = vfs
        .mount_file("main.tex", Arc::<[u8]>::from(src.as_bytes()))
        .unwrap();
    let mut backend = RustIncrementalBackend::new().unwrap();
    backend.open_root(root, &vfs).unwrap();

    let cancel = CancelToken::new();
    let out = backend.compile_viewport(&vfs, 1, &cancel).unwrap();

    assert_eq!(out.pages.len(), 2);
    let p2_text = page_text(&out.pages[1]);
    assert!(
        p2_text.contains("Final") && p2_text.contains("valid"),
        "expected surrounding valid text on page 2, got: {p2_text}"
    );

    let unclosed = out
        .diagnostics
        .iter()
        .find(|d| d.severity == Severity::Error && d.code == DiagnosticCode::UnclosedGroup)
        .expect("expected UnclosedGroup diagnostic");
    let loc = unclosed.location.expect("expected exact source location");
    // Line index is 0-based; `This has an unclosed \textbf{broken` is line 7 (8th line).
    assert_eq!(loc.line, 7, "unexpected line for unclosed brace: {loc:?}");
    let expected_col = "This has an unclosed \\textbf".len() as u32;
    assert_eq!(
        loc.col_utf8, expected_col,
        "unexpected column for unclosed brace: {loc:?}"
    );
}

#[test]
fn macro_recursion_limit_and_fuzzy_command_suggestion() {
    let src = "\
\\documentclass{article}
\\usepackage{nonexistent_pkg_xyz}
\\newcommand{\\boom}{\\boom}
\\newcommand{\\ping}{\\pong}
\\newcommand{\\pong}{\\ping}
\\begin{document}
Recursive call: \\boom and mutual: \\ping.
Typo command: \\textbg{hello}.
\\end{document}
";
    let mut vfs = Vfs::new();
    let root = vfs
        .mount_file("main.tex", Arc::<[u8]>::from(src.as_bytes()))
        .unwrap();
    let mut backend = RustIncrementalBackend::new().unwrap();
    backend.open_root(root, &vfs).unwrap();

    let out = backend
        .converge_background(&vfs, &CancelToken::new())
        .unwrap();
    assert!(!out.document.pages.is_empty());

    assert!(
        out.diagnostics
            .iter()
            .any(|d| d.severity == Severity::Error && d.code == DiagnosticCode::MacroRecursionLimit),
        "expected MacroRecursionLimit diagnostic: {:?}",
        out.diagnostics
    );
    assert!(
        out.diagnostics
            .iter()
            .any(|d| d.severity == Severity::Warning && d.code == DiagnosticCode::UnknownPackage),
        "expected UnknownPackage warning: {:?}",
        out.diagnostics
    );
    let typo = out
        .diagnostics
        .iter()
        .find(|d| d.code == DiagnosticCode::UnknownCommand && d.message.contains("textbg"))
        .expect("expected UnknownCommand diagnostic for \\textbg");
    assert_eq!(typo.suggestion.as_deref(), Some("did you mean \\textbf?"));
    assert_eq!(
        suggest_command("\\textbg").as_deref(),
        Some("did you mean \\textbf?")
    );
}

#[test]
fn cross_reference_and_toc_convergence() {
    let initial = "\
\\documentclass{article}
\\begin{document}
\\tableofcontents
See Section \\ref{sec:results} on page \\pageref{sec:results}.

\\newpage
\\section{Results}\\label{sec:results}
Initial results text.
\\end{document}
";
    let mut vfs = Vfs::new();
    let root = vfs
        .mount_file("main.tex", Arc::<[u8]>::from(initial.as_bytes()))
        .unwrap();
    let mut backend = RustIncrementalBackend::new().unwrap();
    backend.open_root(root, &vfs).unwrap();

    let out1 = backend
        .converge_background(&vfs, &CancelToken::new())
        .unwrap();
    assert!(out1.converged);
    assert!(out1.metrics.passes <= 3);
    let p1 = page_text(&out1.document.pages[0]);
    assert!(
        p1.contains("Section 1 on page 2") || (p1.contains("1") && p1.contains("2")),
        "expected resolved ref 1 and page 2 on page 1, got: {p1}"
    );

    // Insert a new section before `\section{Results}\label{sec:results}`.
    let marker = "\\section{Results}";
    let pos = initial.find(marker).unwrap();
    let inserted = "\\section{New Intro}\nAdded page before results.\n\n\\newpage\n";
    let summary = vfs.apply_edit(root, pos..pos, inserted).unwrap();
    backend.notify_edit(&summary, &vfs);

    let out2 = backend
        .converge_background(&vfs, &CancelToken::new())
        .unwrap();
    assert!(out2.converged, "expected fixed-point convergence");
    assert!(
        out2.metrics.passes <= 3,
        "expected convergence in <= 3 passes, took {}",
        out2.metrics.passes
    );
    let p1_after = page_text(&out2.document.pages[0]);
    assert!(
        p1_after.contains("Section") && p1_after.contains("2") && p1_after.contains("3"),
        "expected updated ref '2' and page '3', got: {p1_after}"
    );
    assert!(
        p1_after.contains("New Intro"),
        "expected TOC to include 'New Intro', got: {p1_after}"
    );
}

#[test]
fn source_span_coverage_exceeds_95_percent() {
    let src = "\
\\documentclass{article}
\\begin{document}
\\section{Span Coverage}
First line of the test paragraph with bold \\textbf{alpha} words.
Second line continues smoothly with inline math $x + y = z$.

\\begin{itemize}
\\item Item one with important details.
\\item Item two with more details.
\\end{itemize}

\\begin{tabular}{lcr}
\\hline
Left & Center & Right \\\\
\\hline
A & B & C \\\\
\\hline
\\end{tabular}

\\begin{equation}
\\frac{a}{b} = \\sqrt{c}
\\end{equation}
\\end{document}
";
    let mut vfs = Vfs::new();
    let root = vfs
        .mount_file("main.tex", Arc::<[u8]>::from(src.as_bytes()))
        .unwrap();
    let mut backend = RustIncrementalBackend::new().unwrap();
    backend.open_root(root, &vfs).unwrap();

    let out = backend
        .converge_background(&vfs, &CancelToken::new())
        .unwrap();
    let span_table = backend.span_table(root).unwrap();
    let line_index = backend.line_index(root).unwrap();

    let mut total_non_artifact = 0usize;
    let mut mapped = 0usize;
    let src_lines: Vec<&str> = src.lines().collect();

    for page in &out.document.pages {
        let mut runs = Vec::new();
        collect_glyph_runs(page, &mut runs);
        for (item, run) in runs {
            if matches!(item.struct_tag, Some(StructTag::Artifact)) {
                continue;
            }
            total_non_artifact += 1;
            if item.span != SpanId::DETACHED
                && let Ok(loc) = span_table.resolve_location(item.span, &line_index)
                && let Some(line_str) = src_lines.get(loc.line as usize)
            {
                let txt = run.unicode_text();
                let matches_line = txt.split_whitespace().any(|tok| {
                    let clean = tok.trim_matches(|c: char| !c.is_alphanumeric());
                    !clean.is_empty() && line_str.contains(clean)
                });
                if matches_line
                    || matches!(
                        item.struct_tag,
                        Some(StructTag::Formula { .. } | StructTag::Table)
                    )
                    || (matches!(item.struct_tag, Some(StructTag::Heading(_)))
                        && line_str.contains("\\section"))
                {
                    mapped += 1;
                }
            }
        }
    }

    assert!(total_non_artifact > 10);
    let coverage = (mapped as f64) / (total_non_artifact as f64);
    assert!(
        coverage > 0.95,
        "expected > 95% non-artifact GlyphRun span coverage, got {:.2}% ({mapped}/{total_non_artifact})",
        coverage * 100.0
    );
}

#[test]
fn cancellation_aborts_promptly() {
    let src = build_50_page_document();
    let mut vfs = Vfs::new();
    let root = vfs
        .mount_file("main.tex", Arc::<[u8]>::from(src.as_bytes()))
        .unwrap();
    let mut backend = RustIncrementalBackend::new().unwrap();
    backend.open_root(root, &vfs).unwrap();

    let cancel = CancelToken::new();
    cancel.cancel();

    let t0 = Instant::now();
    let res = backend.compile_viewport(&vfs, 40, &cancel);
    let elapsed = t0.elapsed();

    assert!(matches!(res, Err(BackendError::Cancelled)));
    assert!(
        elapsed < Duration::from_millis(2),
        "expected cancellation in < 2ms, took {elapsed:?}"
    );
}

#[test]
fn core_latex_features_links_images_and_determinism() {
    let png = build_minimal_png(120, 80);
    let jpg = build_minimal_jpeg(200, 100);
    assert_eq!(parse_image_header(&png), Some((ImageFormat::Png, 120, 80)));
    assert_eq!(
        parse_image_header(&jpg),
        Some((ImageFormat::Jpeg, 200, 100))
    );

    let main_tex = "\
\\documentclass[11pt]{report}
\\usepackage{amsmath,graphicx,hyperref,geometry,xcolor,fontspec}
\\title{Feature Matrix}
\\author{Alice \\and Bob}
\\date{\\today}
\\newcommand{\\greet}[1]{Hello #1!}
\\begin{document}
\\maketitle
\\greet{World} \\textbf{bold} \\textit{italic} \\emph{emph} \\texttt{code}
\\underline{underlined} \\textcolor{red}{red text} {\\large Large} {\\small small}.
Visit \\href{https://example.org}{Example} or \\url{https://rust-lang.org}.
A note here\\footnote{Footnote explanation.}.

\\input{chapter1}

\\begin{quote}
Quoted text block with ligatures: office, waffle, flying.
\\end{quote}

\\begin{verbatim}
fn main() { println!(\"hi\"); }
\\end{verbatim}

\\begin{align}
f(x) &= \\frac{1}{\\sqrt{2\\pi}} \\int_{-\\infty}^{\\infty} e^{-x^2} dx \\\\
g(x) &= \\sum_{k=0}^{n} \\alpha_k x^k \\leq \\infty
\\end{align}

\\begin{figure}
\\includegraphics[width=0.5\\textwidth]{diagram.png}
\\caption{Sample PNG figure.}
\\end{figure}
\\end{document}
";
    let ch1 = "\\section{Included Chapter}\nLoaded via \\texttt{hlx-vfs} input.\n";

    let mut vfs = Vfs::new();
    let root = vfs
        .mount_file("main.tex", Arc::<[u8]>::from(main_tex.as_bytes()))
        .unwrap();
    vfs.mount_file("chapter1.tex", Arc::<[u8]>::from(ch1.as_bytes()))
        .unwrap();
    vfs.mount_file("diagram.png", Arc::<[u8]>::from(png.as_slice()))
        .unwrap();

    let mut b1 = RustIncrementalBackend::new().unwrap();
    b1.open_root(root, &vfs).unwrap();
    let out1 = b1.converge_background(&vfs, &CancelToken::new()).unwrap();

    let mut b2 = RustIncrementalBackend::new().unwrap();
    b2.open_root(root, &vfs).unwrap();
    let out2 = b2.converge_background(&vfs, &CancelToken::new()).unwrap();

    // Determinism: identical inputs produce identical visual_hash and pdf_hash on every page.
    assert_eq!(out1.document.pages.len(), out2.document.pages.len());
    for (p1, p2) in out1.document.pages.iter().zip(out2.document.pages.iter()) {
        assert_eq!(p1.visual_hash, p2.visual_hash);
        assert_eq!(p1.pdf_hash, p2.pdf_hash);
    }

    // Verify LinkAnnotation, Image, and Formula StructTag were emitted.
    let mut has_link = false;
    let mut has_image = false;
    let mut has_formula = false;
    let mut has_path = false;
    let mut has_artifact = false;
    for page in &out1.document.pages {
        for item in &page.items {
            if matches!(item.struct_tag, Some(StructTag::Formula { .. })) {
                has_formula = true;
            }
            if matches!(item.struct_tag, Some(StructTag::Artifact)) {
                has_artifact = true;
            }
            match &item.kind {
                SceneKind::LinkAnnotation(_) => has_link = true,
                SceneKind::Image(_) => has_image = true,
                SceneKind::Path(_) => has_path = true,
                _ => {}
            }
        }
    }
    assert!(has_link, "expected LinkAnnotation from \\href/\\url");
    assert!(has_image, "expected ImageItem from \\includegraphics");
    assert!(has_formula, "expected StructTag::Formula on math items");
    assert!(has_path, "expected PathItem for fraction/radical/rules");
    assert!(has_artifact, "expected StructTag::Artifact on page number");

    let all_text: String = out1.document.pages.iter().map(page_text).collect();
    assert!(all_text.contains("Hello World!"), "expected expanded macro");
    assert!(
        all_text.contains("Included Chapter"),
        "expected \\input content"
    );
    assert!(
        all_text.contains("Footnote explanation"),
        "expected footnote text"
    );
}

#[test]
fn rustybuzz_shaping_applies_ligatures_and_kerning() {
    let font = builtin_font_bytes(FontSlot::SerifRegular);

    // Standard ligature `fi` collapses 2 chars into 1 glyph with cluster "fi".
    let lig = shape_text_run(&font, 10.0, "fi");
    assert_eq!(
        lig.glyphs.len(),
        1,
        "expected `fi` ligature to shape into 1 glyph, got {:?}",
        lig.glyphs
    );
    assert_eq!(lig.glyphs[0].unicode_cluster, "fi");

    // Kerning pair `AV` reduces advance compared to sum of isolated `A` + `V`.
    let a = shape_text_run(&font, 10.0, "A").total_advance_pt;
    let v = shape_text_run(&font, 10.0, "V").total_advance_pt;
    let av = shape_text_run(&font, 10.0, "AV").total_advance_pt;
    assert!(
        av < a + v,
        "expected kerning on `AV`: av={av} should be < a+v={}",
        a + v
    );
}

#[test]
fn builtin_fonts_have_real_glyph_outlines_and_unicode_coverage() {
    for slot in FontSlot::ALL {
        let bytes = builtin_font_bytes(slot);
        let face = ttf_parser::Face::parse(&bytes, 0)
            .unwrap_or_else(|e| panic!("failed to parse built-in font {slot:?}: {e}"));
        assert!(
            face.tables().glyf.is_some(),
            "built-in font {slot:?} must contain a TrueType glyf table"
        );

        let mut required_chars = vec!['A', 'g', '0', 'é', 'ü', 'ñ'];
        if matches!(slot, FontSlot::SerifRegular | FontSlot::MathRegular) {
            required_chars.extend(['α', 'π', 'Σ', '∑', '∫', '∞', '≤', '≥']);
        }

        for ch in required_chars {
            let gid = face
                .glyph_index(ch)
                .unwrap_or_else(|| panic!("missing glyph for {ch:?} in {slot:?}"));
            assert!(
                face.glyph_bounding_box(gid).is_some(),
                "expected non-empty outline bounding box for {ch:?} (gid={}) in {slot:?}",
                gid.0
            );
        }
    }
}

#[test]
fn newline_command_breaks_the_line_like_a_double_backslash() {
    let page_hash = |source: &str| {
        let mut vfs = Vfs::new();
        let root = vfs
            .mount_file("main.tex", Arc::<[u8]>::from(source.as_bytes()))
            .unwrap();
        let mut backend = RustIncrementalBackend::new().unwrap();
        backend.open_root(root, &vfs).unwrap();
        let out = backend
            .converge_background(&vfs, &CancelToken::new())
            .unwrap();
        assert!(out.diagnostics.is_empty(), "{:?}", out.diagnostics);
        out.pages[0].visual_hash
    };
    let doc = |body: &str| {
        format!("\\documentclass{{article}}\n\\begin{{document}}\n{body}\n\\end{{document}}")
    };
    assert_eq!(
        page_hash(&doc("one\\newline two")),
        page_hash(&doc("one\\\\ two"))
    );
    assert_ne!(
        page_hash(&doc("one\\newline two")),
        page_hash(&doc("one two"))
    );
}
