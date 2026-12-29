#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::io::Write as _;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use hayro_syntax::Pdf as HayroPdf;
use hlx_backend_tex::{XdvBuilder, pt_to_sp};
use hlx_vfs::EmptyBundleProvider;
use hlx_wasm::{WasmCore, WasmEngineConfig, WasmExportMetadata, WasmPdfDate};

static TEMP_COUNTER: AtomicUsize = AtomicUsize::new(0);

fn write_temp_pdf(bytes: &[u8], label: &str) -> std::path::PathBuf {
    let id = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!(
        "hlx_t14_{}_{}_{}.pdf",
        label,
        std::process::id(),
        id
    ));
    let mut f = std::fs::File::create(&path).unwrap();
    f.write_all(bytes).unwrap();
    f.flush().unwrap();
    path
}

fn assert_qpdf_check(pdf_bytes: &[u8], label: &str) {
    let path = write_temp_pdf(pdf_bytes, label);
    let output = Command::new("qpdf")
        .arg("--check")
        .arg(&path)
        .output()
        .expect("qpdf must be installed");
    let _ = std::fs::remove_file(&path);

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "qpdf --check failed for `{label}` (status={}):\nstdout:\n{stdout}\nstderr:\n{stderr}",
        output.status
    );
    assert!(
        stderr.trim().is_empty(),
        "qpdf --check emitted warnings/errors on stderr for `{label}`:\n{stderr}"
    );
    assert!(
        !stdout.contains("WARNING"),
        "qpdf --check emitted WARNING on stdout for `{label}`:\n{stdout}"
    );
}

fn qpdf_expand_qdf(pdf_bytes: &[u8], label: &str) -> String {
    let in_path = write_temp_pdf(pdf_bytes, &format!("{label}_in"));
    let out_path = in_path.with_extension("qdf.pdf");
    let output = Command::new("qpdf")
        .args(["--qdf", "--object-streams=disable"])
        .arg(&in_path)
        .arg(&out_path)
        .output()
        .expect("qpdf must be installed");
    let expanded = std::fs::read(&out_path).unwrap_or_default();
    let _ = std::fs::remove_file(&in_path);
    let _ = std::fs::remove_file(&out_path);

    assert!(
        output.status.success(),
        "qpdf --qdf failed for `{label}`: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&expanded).into_owned()
}

fn count_eof_markers(pdf_bytes: &[u8]) -> usize {
    pdf_bytes
        .windows(5)
        .filter(|window| *window == b"%%EOF")
        .count()
}

fn build_multipage_document(pages: usize) -> String {
    let mut doc = String::with_capacity(pages * 512);
    doc.push_str("\\documentclass[10pt]{article}\n");
    doc.push_str("\\usepackage{amsmath,geometry}\n");
    doc.push_str("\\geometry{letterpaper,margin=1in}\n");
    doc.push_str("\\begin{document}\n");
    for page in 1..=pages {
        if page > 1 {
            doc.push_str("\\newpage\n");
        }
        doc.push_str(&format!(
            "\\section{{Section {page}}}\\label{{sec:p{page}}}\n"
        ));
        doc.push_str(&format!(
            "Opening paragraph on page {page} with \\underline{{EDIT_MARKER_{page:02}}} and ref \\ref{{sec:p1}}.\n\n"
        ));
        doc.push_str(
            "Supporting body text for deterministic layout, spatial indexing, and incremental PDF patches.\n\n",
        );
    }
    doc.push_str("\\end{document}\n");
    doc
}

fn line_col_of(text: &str, byte_offset: usize) -> (u32, u32) {
    let prefix = &text[..byte_offset];
    let line = prefix.bytes().filter(|&b| b == b'\n').count() as u32;
    let col = prefix
        .rfind('\n')
        .map_or(prefix.len(), |idx| prefix.len() - idx - 1) as u32;
    (line, col)
}

fn has_non_white_pixel(rgba: &[u8]) -> bool {
    rgba.as_chunks::<4>()
        .0
        .iter()
        .any(|px| px[0] < 250 || px[1] < 250 || px[2] < 250)
}

#[test]
fn multipage_open_three_incremental_edits_and_qpdf_check() {
    let mut core = WasmCore::new(WasmEngineConfig::default()).unwrap();
    let mut source = build_multipage_document(10);
    let file_id = core.mount_text_file("main.tex", &source).unwrap();

    let open = core.open_root("main.tex").unwrap();
    assert_eq!(open.revision, 0);
    assert_eq!(open.page_count, 10);
    assert_eq!(open.page_sizes.len(), 10);
    assert!(open.page_sizes[0].width_pt > 500.0);
    assert!(open.page_sizes[0].height_pt > 700.0);
    assert_eq!(open.pdf_bytes, core.current_pdf_bytes());
    assert_eq!(count_eof_markers(&open.pdf_bytes), 1);
    assert_qpdf_check(&open.pdf_bytes, "open_rev0");

    let mut assembled_pdf = open.pdf_bytes.clone();
    core.set_viewport(0, 1);

    let replacements = [
        ("EDIT_MARKER_01", "PATCHED_ONE_01"),
        ("PATCHED_ONE_01", "PATCHED_TWO_01"),
        ("PATCHED_TWO_01", "PATCHED_THREE_01"),
    ];

    for (idx, (needle, replacement)) in replacements.iter().enumerate() {
        let start = source.find(needle).expect("needle present in source");
        let end = start + needle.len();
        let expected_base = assembled_pdf.len() as u64;

        let patch = core.apply_edit(file_id, start, end, replacement).unwrap();
        source.replace_range(start..end, replacement);

        assert!(
            patch.changed,
            "edit {} should produce a PDF change",
            idx + 1
        );
        assert_eq!(patch.revision, (idx + 1) as u64);
        assert_eq!(patch.base_offset, expected_base);
        assert!(!patch.compacted);
        assert!(
            !patch.patch_bytes.is_empty(),
            "edit {} patch_bytes should be non-empty",
            idx + 1
        );
        assert!(
            patch.patch_bytes.len() < 15 * 1024,
            "edit {} patch_bytes too large: {} bytes (must be < 15 KB)",
            idx + 1,
            patch.patch_bytes.len()
        );
        assert!(
            !patch.dirty_rects.is_empty(),
            "edit {} should report at least one dirty rect",
            idx + 1
        );
        assert_eq!(patch.page_count, 10);

        assembled_pdf.extend_from_slice(&patch.patch_bytes);
        assert_eq!(assembled_pdf, core.current_pdf_bytes());
    }

    assert_eq!(count_eof_markers(&assembled_pdf), 4);
    assert_qpdf_check(&assembled_pdf, "after_3_edits");

    let parsed = HayroPdf::new(Arc::new(Arc::<[u8]>::from(assembled_pdf.as_slice())))
        .expect("hayro-syntax should parse incrementally patched PDF");
    assert_eq!(parsed.pages().len(), 10);
}

#[test]
fn forward_and_backward_sync_round_trip_after_edits() {
    let mut core = WasmCore::new(WasmEngineConfig::default()).unwrap();
    let mut source = build_multipage_document(4);
    let file_id = core.mount_text_file("main.tex", &source).unwrap();
    let _ = core.open_root("main.tex").unwrap();
    core.set_viewport(0, 1);

    let needle = "EDIT_MARKER_01";
    let replacement = "SYNC_TARGET_ALPHA";
    let start = source.find(needle).unwrap();
    let end = start + needle.len();
    let patch = core.apply_edit(file_id, start, end, replacement).unwrap();
    source.replace_range(start..end, replacement);
    assert!(patch.changed);

    let edited_offset = source.find(replacement).unwrap();
    let (line, col) = line_col_of(&source, edited_offset);

    let fwd = core.forward_sync(file_id, line, col).unwrap();
    assert!(!fwd.is_empty(), "forward_sync should locate edited line");
    let first = fwd[0];
    assert_eq!(first.page_index, 0);
    assert!(first.width > 0.0 && first.height > 0.0);

    let cx = first.x + first.width * 0.5;
    let cy = first.y + first.height * 0.5;
    let hit = core
        .backward_sync(first.page_index, cx, cy, 12.0)
        .unwrap()
        .expect("backward_sync should hit edited paragraph");

    assert_eq!(hit.file_id, file_id);
    assert_eq!(hit.line, line);
    let selected = &source[hit.byte_offset..hit.end_byte_offset];
    assert!(
        !selected.is_empty() && !selected.contains(char::is_whitespace),
        "a click on text should select one word, got {selected:?}"
    );
    assert!(hit.col_utf16 <= hit.col_utf8 || hit.col_utf8 > 0);
    assert!(hit.pdf_rect.width > 0.0 && hit.pdf_rect.height > 0.0);
}

#[test]
fn render_page_and_dirty_region_return_valid_rgba() {
    let mut core = WasmCore::new(WasmEngineConfig::default()).unwrap();
    let source = build_multipage_document(3);
    let file_id = core.mount_text_file("main.tex", &source).unwrap();
    let _ = core.open_root("main.tex").unwrap();
    core.set_viewport(0, 0);

    let full = core.render_page(0, 72.0).unwrap();
    assert!(full.width > 0 && full.height > 0);
    assert_eq!(full.offset_x, 0);
    assert_eq!(full.offset_y, 0);
    assert_eq!(full.rgba.len(), (full.width * full.height * 4) as usize);
    assert!(
        has_non_white_pixel(&full.rgba),
        "rendered full page should contain visible text pixels"
    );

    let needle = "EDIT_MARKER_01";
    let start = source.find(needle).unwrap();
    let end = start + needle.len();
    let patch = core
        .apply_edit(file_id, start, end, "RENDERED_UPDATE_MARKER")
        .unwrap();
    assert!(patch.changed);
    assert!(!patch.dirty_rects.is_empty());

    let dr = patch.dirty_rects[0];
    let region = core
        .render_region(dr.page_index, dr.x, dr.y, dr.width, dr.height, 96.0)
        .unwrap();
    assert!(region.width > 0 && region.height > 0);
    assert!(region.offset_x >= 0 && region.offset_y >= 0);
    assert_eq!(
        region.rgba.len(),
        (region.width * region.height * 4) as usize
    );
    assert!(
        has_non_white_pixel(&region.rgba),
        "rendered dirty region should contain visible pixels"
    );
}

#[test]
fn export_pdf_standard_and_pdf_a4_ua2_compliance() {
    let mut core = WasmCore::new(WasmEngineConfig::default()).unwrap();
    let source = build_multipage_document(2);
    let _ = core.mount_text_file("main.tex", &source).unwrap();
    let _ = core.open_root("main.tex").unwrap();

    // Standard PDF 2.0 export.
    let standard = core
        .export_pdf("standard", WasmExportMetadata::default())
        .unwrap();
    assert_eq!(count_eof_markers(&standard), 1);
    assert_qpdf_check(&standard, "export_standard");

    // Full PDF/A-4 + PDF/UA-2 export with required metadata.
    let meta = WasmExportMetadata {
        title: Some("HotLaTeX WASM Verification Report".to_owned()),
        author: Some("HotLaTeX Engine".to_owned()),
        subject: Some("Dual-conformance PDF/A-4 + PDF/UA-2 export test".to_owned()),
        keywords: Some(vec!["latex".to_owned(), "wasm".to_owned()]),
        language: Some("en-US".to_owned()),
        creator: Some("hotlatex-wasm-test".to_owned()),
        creation_date: Some(WasmPdfDate {
            year: 2026,
            month: 12,
            day: 26,
            hour: 12,
            minute: 0,
            second: 0,
            utc_offset_minutes: 0,
        }),
        mod_date: None,
    };
    let compliant = core.export_pdf("pdf-a4-ua2", meta).unwrap();
    assert_eq!(count_eof_markers(&compliant), 1);
    assert_qpdf_check(&compliant, "export_pdf_a4_ua2");

    let qdf = qpdf_expand_qdf(&compliant, "export_pdf_a4_ua2");
    for marker in [
        "pdfaid:part",
        "pdfuaid:part",
        "/OutputIntents",
        "/MarkInfo",
        "/StructTreeRoot",
        "/Lang",
    ] {
        assert!(
            qdf.contains(marker),
            "expected `{marker}` in expanded PDF/A-4+UA-2 export"
        );
    }

    // Missing title must fail with a structured COMPLIANCE_ERROR.
    let missing_title = WasmExportMetadata {
        title: None,
        language: Some("en-US".to_owned()),
        ..WasmExportMetadata::default()
    };
    let err = core
        .export_pdf("pdf-a4-ua2", missing_title)
        .expect_err("missing title must fail PDF/UA-2 compliance");
    assert_eq!(err.code(), "COMPLIANCE_ERROR");
    let details = err
        .details()
        .expect("compliance error must include details");
    assert!(
        details.issues.iter().any(|i| i.kind == "missingTitle"),
        "expected missingTitle issue, got: {:?}",
        details.issues
    );

    // Empty language must also fail compliance.
    let empty_lang = WasmExportMetadata {
        title: Some("Title".to_owned()),
        language: Some(String::new()),
        ..WasmExportMetadata::default()
    };
    let lang_err = core
        .export_pdf("pdf-ua2", empty_lang)
        .expect_err("empty language must fail PDF/UA-2 compliance");
    assert_eq!(lang_err.code(), "COMPLIANCE_ERROR");
    let lang_details = lang_err.details().unwrap();
    assert!(
        lang_details
            .issues
            .iter()
            .any(|i| i.kind == "missingLanguage"),
        "expected missingLanguage issue, got: {:?}",
        lang_details.issues
    );

    // Unknown export profile returns INVALID_ARGUMENT.
    let profile_err = core
        .export_pdf("pdf-x4", WasmExportMetadata::default())
        .expect_err("unknown profile must fail");
    assert_eq!(profile_err.code(), "INVALID_ARGUMENT");
}

#[test]
fn background_convergence_auto_compaction_and_error_guards() {
    // Invalid configuration fails cleanly.
    let bad_ver = WasmCore::new(WasmEngineConfig {
        pdf_version: Some("3.0".to_owned()),
        ..WasmEngineConfig::default()
    })
    .expect_err("invalid pdfVersion must fail");
    assert_eq!(bad_ver.code(), "INVALID_CONFIG");

    let bad_tile = WasmCore::new(WasmEngineConfig {
        tile_size_px: Some(0),
        ..WasmEngineConfig::default()
    })
    .expect_err("zero tile_size_px must fail");
    assert_eq!(bad_tile.code(), "INVALID_CONFIG");

    // Pre-open calls fail with DOCUMENT_NOT_OPENED.
    let mut core = WasmCore::new(WasmEngineConfig {
        max_revisions: Some(2),
        ..WasmEngineConfig::default()
    })
    .unwrap();
    assert_eq!(
        core.apply_edit(0, 0, 0, "x").unwrap_err().code(),
        "DOCUMENT_NOT_OPENED"
    );
    assert_eq!(
        core.drive_background().unwrap_err().code(),
        "DOCUMENT_NOT_OPENED"
    );
    assert_eq!(
        core.forward_sync(0, 0, 0).unwrap_err().code(),
        "DOCUMENT_NOT_OPENED"
    );
    assert_eq!(
        core.backward_sync(0, 0.0, 0.0, 5.0).unwrap_err().code(),
        "DOCUMENT_NOT_OPENED"
    );
    assert_eq!(
        core.render_page(0, 72.0).unwrap_err().code(),
        "DOCUMENT_NOT_OPENED"
    );
    assert_eq!(
        core.export_pdf("standard", WasmExportMetadata::default())
            .unwrap_err()
            .code(),
        "DOCUMENT_NOT_OPENED"
    );

    let mut source = build_multipage_document(3);
    let file_id = core.mount_text_file("main.tex", &source).unwrap();
    let _ = core.open_root("main.tex").unwrap();

    // Invalid edit range maps to VFS_ERROR.
    assert_eq!(
        core.apply_edit(file_id, source.len() + 10, source.len() + 20, "bad")
            .unwrap_err()
            .code(),
        "VFS_ERROR"
    );

    // Invalid geometry/DPI/radius map to INVALID_ARGUMENT.
    assert_eq!(
        core.backward_sync(0, f64::NAN, 0.0, 5.0)
            .unwrap_err()
            .code(),
        "INVALID_ARGUMENT"
    );
    assert_eq!(
        core.backward_sync(0, 0.0, 0.0, -1.0).unwrap_err().code(),
        "INVALID_ARGUMENT"
    );
    assert_eq!(
        core.render_region(0, 0.0, 0.0, -10.0, 10.0, 72.0)
            .unwrap_err()
            .code(),
        "INVALID_ARGUMENT"
    );
    assert_eq!(
        core.render_page(0, -72.0).unwrap_err().code(),
        "INVALID_ARGUMENT"
    );

    // No-op edit does not emit a patch.
    let noop = core.apply_edit(file_id, 0, 0, "").unwrap();
    assert!(!noop.changed);
    assert!(noop.patch_bytes.is_empty());

    // Two edits trigger auto-compaction on drive_background (max_revisions = 2).
    let start1 = source.find("EDIT_MARKER_01").unwrap();
    let end1 = start1 + "EDIT_MARKER_01".len();
    assert!(
        core.apply_edit(file_id, start1, end1, "COMPACT_ONE")
            .unwrap()
            .changed
    );
    source.replace_range(start1..end1, "COMPACT_ONE");

    let start2 = source.find("COMPACT_ONE").unwrap();
    let end2 = start2 + "COMPACT_ONE".len();
    assert!(
        core.apply_edit(file_id, start2, end2, "COMPACT_TWO")
            .unwrap()
            .changed
    );
    source.replace_range(start2..end2, "COMPACT_TWO");

    let bg = core.drive_background().unwrap();
    assert!(bg.compacted, "expected idle compaction at max_revisions=2");
    assert!(bg.changed);
    assert_eq!(bg.base_offset, 0);
    assert_eq!(bg.revision, 0);
    assert_eq!(bg.patch_bytes, core.current_pdf_bytes());
    assert_eq!(count_eof_markers(&bg.patch_bytes), 1);
    assert_qpdf_check(&bg.patch_bytes, "after_compaction");

    // Renderer remains usable after compaction reload.
    let rendered = core.render_page(0, 72.0).unwrap();
    assert!(rendered.width > 0 && rendered.height > 0);
    assert!(has_non_white_pixel(&rendered.rgba));
}

#[test]
fn max_dead_byte_ratio_preserves_incremental_revisions_on_two_page_doc() {
    for bad_ratio in [-1.0_f32, f32::NAN, f32::INFINITY] {
        let err = WasmCore::new(WasmEngineConfig {
            max_dead_byte_ratio: Some(bad_ratio),
            ..WasmEngineConfig::default()
        })
        .expect_err("invalid maxDeadByteRatio must fail");
        assert_eq!(err.code(), "INVALID_CONFIG");
    }

    let mut core = WasmCore::new(WasmEngineConfig {
        pdf_version: Some("2.0".to_owned()),
        max_revisions: Some(64),
        max_dead_byte_ratio: Some(8.0),
        ..WasmEngineConfig::default()
    })
    .unwrap();

    let mut source = "\
\\documentclass[10pt]{article}
\\begin{document}
\\section{First Page}
Plain text body paragraph with EDIT_ONE_TOKEN and no rules or underlines.

\\newpage
\\section{Second Page}
Second page body text to keep the live document realistic across edits.
\\end{document}
"
    .to_owned();

    let file_id = core.mount_text_file("main.tex", &source).unwrap();
    let open = core.open_root("main.tex").unwrap();
    assert_eq!(open.page_count, 2);
    assert_eq!(count_eof_markers(&open.pdf_bytes), 1);

    let full = core.render_page(0, 96.0).unwrap();
    let dark_pixels = full
        .rgba
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|px| px[0] < 180 && px[1] < 180 && px[2] < 180 && px[3] == 255)
        .count();
    assert!(
        dark_pixels >= 500,
        "expected >= 500 dark text pixels on page 0, got {dark_pixels}"
    );

    // Edit 1 + background convergence should preserve revision 1 (no early compaction).
    let start1 = source.find("EDIT_ONE_TOKEN").unwrap();
    let end1 = start1 + "EDIT_ONE_TOKEN".len();
    let p1 = core
        .apply_edit(file_id, start1, end1, "EDIT_TWO_TOKEN")
        .unwrap();
    source.replace_range(start1..end1, "EDIT_TWO_TOKEN");
    assert!(p1.changed);
    assert_eq!(p1.revision, 1);
    assert!(!p1.compacted);
    let bg1 = core.drive_background().unwrap();
    assert!(!bg1.compacted, "expected rev 1 not to compact at ratio 8.0");
    assert_eq!(bg1.revision, 1);
    assert_eq!(count_eof_markers(core.current_pdf_bytes()), 2);

    // Edit 2 + background convergence should preserve revision 2.
    let start2 = source.find("EDIT_TWO_TOKEN").unwrap();
    let end2 = start2 + "EDIT_TWO_TOKEN".len();
    let p2 = core
        .apply_edit(file_id, start2, end2, "EDIT_THREE_TOKEN")
        .unwrap();
    source.replace_range(start2..end2, "EDIT_THREE_TOKEN");
    assert!(p2.changed);
    assert_eq!(p2.revision, 2);
    assert!(!p2.compacted);
    let bg2 = core.drive_background().unwrap();
    assert!(!bg2.compacted, "expected rev 2 not to compact at ratio 8.0");
    assert_eq!(bg2.revision, 2);
    assert_eq!(count_eof_markers(core.current_pdf_bytes()), 3);

    assert_qpdf_check(core.current_pdf_bytes(), "two_page_ratio_8");
}

#[test]
fn test_host_tex_engine_supplies_the_pages() {
    let page = |number: i32, height: f64| {
        let mut xdv = XdvBuilder::new();
        if number == 1 {
            xdv.preamble(7, "wasm");
        }
        xdv.bop(number).down4(pt_to_sp(100.0));
        xdv.set_rule(pt_to_sp(height), pt_to_sp(50.0)).eop();
        xdv.into_bytes()
    };
    let files = Arc::new(EmptyBundleProvider);
    let mut core = WasmCore::with_tex_engine(WasmEngineConfig::default(), files).unwrap();
    let source = "\\documentclass{article}\\begin{document}A\\end{document}";
    let file_id = core.mount_text_file("main.tex", source).unwrap();
    core.tex_page(&page(1, 10.0), &[]).unwrap();
    assert_eq!(core.open_root("main.tex").unwrap().page_count, 1);

    core.tex_checkpoint().unwrap();
    core.tex_page(&page(2, 10.0), &[]).unwrap();
    core.tex_finished("").unwrap();
    let patch = core.drive_background().unwrap();
    assert!(patch.changed && patch.converged);
    assert_eq!(patch.page_count, 2);

    core.tex_rewind(1).unwrap();
    core.tex_page(&page(2, 20.0), &[]).unwrap();
    core.tex_finished("").unwrap();
    core.apply_edit(file_id, 39, 39, "B").unwrap();
    let patch = core.drive_background().unwrap();
    assert!(patch.dirty_rects.iter().all(|dirty| dirty.page_index == 1));
    assert!(!patch.dirty_rects.is_empty());
}

#[test]
fn test_tex_pages_need_an_engine_for_them() {
    let core = WasmCore::new(WasmEngineConfig::default()).unwrap();
    assert!(core.tex_page(&[], &[]).is_err());
}

#[test]
fn test_figures_are_converted_for_pdftex() {
    let files = Arc::new(EmptyBundleProvider);
    let core = WasmCore::with_tex_engine(WasmEngineConfig::default(), files).unwrap();
    let source = b"%!PS-Adobe-3.0 EPSF-3.0\n%%BoundingBox: 0 0 9 9\n0 0 5 5 rectfill\n";
    let figure = core.convert_figure(source).unwrap();
    assert!(figure.pdf.unwrap().starts_with(b"%PDF-"));
    assert_eq!(figure.warnings, Vec::<String>::new());

    let other = core.convert_figure(b"text").unwrap();
    assert_eq!(other.pdf, None);
    assert_eq!(other.warnings.len(), 1);

    let core = WasmCore::new(WasmEngineConfig::default()).unwrap();
    assert!(core.convert_figure(source).is_err());
    assert!(core.tex_pdf_page(&[], "", &[]).is_err());
}
