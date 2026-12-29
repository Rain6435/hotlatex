#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::io::Write as _;
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use hayro_syntax::Pdf as HayroPdf;
use hlx_backend::{BackendError, CompileMetrics, CompileOutput, CompilerBackend};
use hlx_engine::{
    CancelToken, CompactionPolicy, DiagnosticCode, DocumentMetadata, EngineConfig, EngineEvent,
    ExportConfig, ExportProfile, HotLatexEngine, PdfDate, PdfVersion, Severity,
};
use hlx_pdf_inc::verify_xref_chain;
use hlx_scene::{
    Color, ContentHash, FontDescriptor, FontStyle, GlyphRun, PageScene, Point, PositionedGlyph,
    Rect, ResourceRegistry, SceneItem, SceneKind, Size, SpanId, StructTag,
};
use hlx_span::{ByteRange, LineIndex, SpanTable};
use hlx_vfs::{FileId, Vfs};

static TEMP_COUNTER: AtomicUsize = AtomicUsize::new(0);

fn write_temp_pdf(bytes: &[u8], label: &str) -> std::path::PathBuf {
    let id = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!(
        "hlx_t10_{}_{}_{}.pdf",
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

fn build_30_page_document() -> String {
    let mut doc = String::with_capacity(32_000);
    doc.push_str("\\documentclass[10pt]{article}\n");
    doc.push_str("\\usepackage{amsmath,geometry}\n");
    doc.push_str("\\geometry{letterpaper,margin=1in}\n");
    doc.push_str("\\begin{document}\n");
    for page in 1..=30 {
        if page > 1 {
            doc.push_str("\\newpage\n");
        }
        doc.push_str(&format!(
            "\\section{{Chapter {page}}}\\label{{sec:p{page}}}\n"
        ));
        doc.push_str(&format!(
            "Page {page} opening paragraph with unique marker PAGE_{page:02}_TOKEN for spatial sync verification.\n\n"
        ));
        for p in 1..=3 {
            doc.push_str(&format!(
                "Supporting paragraph {p} on page {page} keeps each page realistically populated for incremental PDF and layout caching benchmarks.\n\n"
            ));
        }
    }
    doc.push_str("\\end{document}\n");
    doc
}

fn line_col_of(text: &str, byte_offset: usize) -> (u32, u32) {
    let line_idx = LineIndex::new(text);
    let lc = line_idx.offset_to_line_col(byte_offset).unwrap();
    (lc.line, lc.col_utf8)
}

fn build_valid_1x1_png() -> Vec<u8> {
    // Minimal valid 1x1 RGB PNG (CRC verified).
    use std::vec;
    let mut png = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    let push_chunk = |out: &mut Vec<u8>, ctype: &[u8; 4], data: &[u8]| {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        out.extend_from_slice(ctype);
        out.extend_from_slice(data);
        let mut crc: u32 = 0xFFFF_FFFF;
        for &b in ctype.iter().chain(data.iter()) {
            crc ^= u32::from(b);
            for _ in 0..8 {
                let mask = (crc & 1).wrapping_neg();
                crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
            }
        }
        out.extend_from_slice(&(!crc).to_be_bytes());
    };
    let ihdr = [0, 0, 0, 1, 0, 0, 0, 1, 8, 2, 0, 0, 0];
    push_chunk(&mut png, b"IHDR", &ihdr);
    // Zlib-compressed single RGB scanline: filter=0, R=255, G=0, B=0.
    let idat = [
        0x78, 0x9C, 0x63, 0xF8, 0xCF, 0xC0, 0x00, 0x00, 0x03, 0x01, 0x01, 0x00,
    ];
    push_chunk(&mut png, b"IDAT", &idat);
    push_chunk(&mut png, b"IEND", &[]);
    png
}

#[test]
fn end_to_end_30_page_hot_reload_coalescing_and_sync() {
    let src = build_30_page_document();
    let mut engine = HotLatexEngine::new(EngineConfig::default()).unwrap();
    let root_id = engine
        .mount_file("main.tex", src.as_bytes().to_vec())
        .unwrap();

    let init = engine.open_root("main.tex").unwrap();
    assert_eq!(init.root_file, root_id);
    assert_eq!(init.page_count, 30, "expected exactly 30 pages");
    assert_eq!(count_eof_markers(&init.pdf_bytes), 1);
    assert_qpdf_check(&init.pdf_bytes, "e2e_rev0");
    let xref_r0 = verify_xref_chain(&init.pdf_bytes).unwrap();
    assert_eq!(xref_r0.revisions.len(), 1);
    assert!(HayroPdf::new(Arc::new(init.pdf_bytes.clone())).is_ok());

    // Set viewport to 1-based page 20 (0-based index 19).
    engine.set_viewport(19..=19);
    assert_eq!(engine.viewport(), 19..=19);

    // Apply 5 rapid edits on page 20 to verify coalescing into a single viewport compile.
    let mut current_src = src.clone();
    let mut last_needle = "PAGE_20_TOKEN".to_owned();
    for step in 1..=5 {
        let next_token = format!("EDITED_V{step}_PAGE20");
        let start = current_src.find(&last_needle).expect("token present");
        let end = start + last_needle.len();
        let ticket = engine.apply_edit(root_id, start..end, &next_token).unwrap();
        assert!(!ticket.was_noop);
        assert_eq!(ticket.edit_revision, step as u64);
        current_src.replace_range(start..end, &next_token);
        last_needle = next_token;
    }

    let patch = engine
        .compile_viewport_now()
        .unwrap()
        .expect("expected RevisionPatch for viewport edit");
    assert_eq!(patch.revision, 1);
    assert_eq!(patch.dirty_pages, vec![19]);
    assert!(
        patch.appended_bytes.len() < 15 * 1024,
        "expected incremental patch < 15 KB, got {} bytes",
        patch.appended_bytes.len()
    );
    assert_eq!(
        patch.base_byte_offset as usize + patch.appended_bytes.len(),
        engine.current_pdf_bytes().len()
    );

    let metrics = engine.metrics();
    assert_eq!(metrics.total_edits_applied, 5);
    assert_eq!(metrics.viewport_compiles, 1);
    assert_eq!(metrics.coalesced_edits, 4);

    let events = engine.poll_events();
    let vp_events: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            EngineEvent::ViewportUpdated {
                revision,
                patch,
                dirty_rects,
                latency_ms,
                ..
            } => Some((*revision, patch, dirty_rects, *latency_ms)),
            _ => None,
        })
        .collect();
    assert_eq!(
        vp_events.len(),
        1,
        "expected single coalesced ViewportUpdated"
    );

    let (rev, ev_patch, dirty_rects, latency_ms) = vp_events[0];
    assert_eq!(rev, 1);
    assert_eq!(ev_patch.dirty_pages, vec![19]);
    assert!(
        dirty_rects.len() == 1 && dirty_rects[0].0 == 19 && !dirty_rects[0].1.is_empty(),
        "expected non-empty dirty rects strictly on page 19, got: {dirty_rects:?}"
    );
    #[cfg(not(debug_assertions))]
    assert!(
        latency_ms < 25.0,
        "expected release-mode fast-path latency < 25ms, got {latency_ms:.2}ms"
    );
    let _ = latency_ms;

    // Validate live multi-revision PDF structurally with qpdf and hayro-syntax.
    assert_eq!(count_eof_markers(engine.current_pdf_bytes()), 2);
    assert_qpdf_check(engine.current_pdf_bytes(), "e2e_rev1");
    let xref_r1 = verify_xref_chain(engine.current_pdf_bytes()).unwrap();
    assert_eq!(xref_r1.revisions.len(), 2);
    assert!(HayroPdf::new(Arc::new(engine.current_pdf_bytes().to_vec())).is_ok());
    assert_eq!(engine.page_count(), 30);

    // Spatial sync must reflect the newly edited text immediately BEFORE background convergence.
    let edited_offset = current_src.find("EDITED_V5_PAGE20").unwrap();
    let (edited_line, edited_col) = line_col_of(&current_src, edited_offset);
    let locs = engine.forward_sync(root_id, edited_line, edited_col);
    assert!(
        !locs.is_empty(),
        "expected non-empty forward_sync locations for edited line {edited_line}"
    );
    assert!(
        locs.iter().any(|l| l.page_index == 19),
        "expected forward_sync hit on page 19, got: {locs:?}"
    );
    let target_rect = locs.iter().find(|l| l.page_index == 19).unwrap().rect;
    let hit = engine
        .backward_sync(
            19,
            target_rect.x + target_rect.width * 0.5,
            target_rect.y + target_rect.height * 0.5,
            10.0,
        )
        .expect("expected backward_sync hit on edited text rect");
    assert_eq!(hit.location.file_id, root_id);
    assert_eq!(hit.location.line, edited_line);

    // Background convergence completes cleanly across all 30 pages.
    let _ = engine.drive_background_convergence().unwrap();
    let bg_events = engine.poll_events();
    assert!(bg_events.iter().any(|e| matches!(
        e,
        EngineEvent::BackgroundConverged {
            page_count: 30,
            converged: true,
            ..
        }
    )));
    assert_qpdf_check(engine.current_pdf_bytes(), "e2e_converged");
}

#[test]
fn error_preservation_syntax_error_and_fatal_backend_failure() {
    // Part A: Real RustIncrementalBackend syntax error recovery + exact span reporting.
    let src = build_30_page_document();
    let mut engine = HotLatexEngine::new(EngineConfig::default()).unwrap();
    let root_id = engine
        .mount_file("main.tex", src.as_bytes().to_vec())
        .unwrap();
    let _ = engine.open_root("main.tex").unwrap();
    engine.set_viewport(19..=19);

    let needle = "PAGE_20_TOKEN";
    let start = src.find(needle).unwrap();
    let end = start + needle.len();
    let broken_snippet = "\\textbf{unclosed broken token";
    let (expected_err_line, _) = line_col_of(&src, start);

    let _ = engine
        .apply_edit(root_id, start..end, broken_snippet)
        .unwrap();
    let _ = engine.compile_viewport_now().unwrap();

    // PDF must remain completely valid under qpdf.
    assert_qpdf_check(engine.current_pdf_bytes(), "err_recovery_broken");
    let events = engine.poll_events();
    let diag_ev = events
        .iter()
        .find_map(|e| match e {
            EngineEvent::DiagnosticsUpdated { diagnostics } => Some(diagnostics),
            _ => None,
        })
        .expect("expected DiagnosticsUpdated on broken syntax");
    let unclosed = diag_ev
        .iter()
        .find(|d| d.severity == Severity::Error && d.code == DiagnosticCode::UnclosedGroup)
        .expect("expected UnclosedGroup error diagnostic");
    let err_loc = unclosed.location.expect("expected exact source location");
    assert_eq!(err_loc.line, expected_err_line);

    // Fixing the closing brace immediately resumes clean incremental updates.
    let fixed_snippet = "\\textbf{fixed clean token}";
    let _ = engine
        .apply_edit(root_id, start..start + broken_snippet.len(), fixed_snippet)
        .unwrap();
    let recovery_patch = engine
        .compile_viewport_now()
        .unwrap()
        .expect("expected incremental recovery patch");
    assert!(
        recovery_patch.dirty_pages.contains(&19),
        "expected page 19 in dirty_pages, got {:?}",
        recovery_patch.dirty_pages
    );
    let rec_events = engine.poll_events();
    assert!(
        rec_events
            .iter()
            .any(|e| matches!(e, EngineEvent::ViewportUpdated { .. }))
    );
    assert!(
        !engine
            .diagnostics()
            .iter()
            .any(|d| d.severity == Severity::Error),
        "expected errors cleared after fix: {:?}",
        engine.diagnostics()
    );
    assert_qpdf_check(engine.current_pdf_bytes(), "err_recovery_fixed");

    // Part B: Fatal backend failure & empty output must preserve exact previous PDF bytes + spatial index.
    let fail_mode = Arc::new(AtomicUsize::new(0)); // 0=ok, 1=err, 2=empty
    let mock = FailingMockBackend {
        fail_mode: Arc::clone(&fail_mode),
        root_file: None,
        span_table: None,
        line_index: None,
    };
    let mut mock_engine =
        HotLatexEngine::with_backend(EngineConfig::default(), Box::new(mock)).unwrap();
    let mroot = mock_engine
        .mount_file("main.tex", b"hello world\n".to_vec())
        .unwrap();
    let init = mock_engine.open_root("main.tex").unwrap();
    let saved_pdf = init.pdf_bytes.clone();
    assert_qpdf_check(&saved_pdf, "mock_fatal_init");
    let saved_locs = mock_engine.forward_sync(mroot, 0, 0);
    assert!(!saved_locs.is_empty());

    // Fatal Err(BackendFailure)
    fail_mode.store(1, Ordering::SeqCst);
    let _ = mock_engine.apply_edit(mroot, 0..5, "crash").unwrap();
    let res = mock_engine.compile_viewport_now().unwrap();
    assert!(res.is_none());
    assert_eq!(mock_engine.current_pdf_bytes(), saved_pdf.as_slice());
    assert_eq!(mock_engine.forward_sync(mroot, 0, 0), saved_locs);
    let evs = mock_engine.poll_events();
    assert!(evs.iter().any(|e| matches!(
        e,
        EngineEvent::DiagnosticsUpdated { diagnostics }
            if diagnostics.iter().any(|d| d.severity == Severity::Error)
    )));

    // Empty CompileOutput (no valid PageScene)
    fail_mode.store(2, Ordering::SeqCst);
    let _ = mock_engine.apply_edit(mroot, 0..5, "empty").unwrap();
    let res2 = mock_engine.compile_viewport_now().unwrap();
    assert!(res2.is_none());
    assert_eq!(mock_engine.current_pdf_bytes(), saved_pdf.as_slice());
    assert_eq!(mock_engine.forward_sync(mroot, 0, 0), saved_locs);
    assert!(mock_engine.poll_events().iter().any(|e| matches!(
        e,
        EngineEvent::DiagnosticsUpdated { diagnostics }
            if diagnostics.iter().any(|d| d.severity == Severity::Error)
    )));
}

#[test]
fn auto_compaction_by_max_revisions_and_dead_byte_ratio() {
    // 1. Trigger by max_revisions = 5.
    let src = build_30_page_document();
    let cfg = EngineConfig {
        compaction_policy: CompactionPolicy {
            max_revisions: 5,
            max_dead_byte_ratio: 100.0,
        },
        ..EngineConfig::default()
    };
    let mut engine = HotLatexEngine::new(cfg).unwrap();
    let root_id = engine
        .mount_file("main.tex", src.as_bytes().to_vec())
        .unwrap();
    let _ = engine.open_root("main.tex").unwrap();
    engine.set_viewport(19..=19);

    let mut cur = src.clone();
    let mut prev_tok = "PAGE_20_TOKEN".to_owned();
    for i in 1..=6 {
        let next_tok = format!("COMPACT_REV_{i}_TOK");
        let start = cur.find(&prev_tok).unwrap();
        let end = start + prev_tok.len();
        let _ = engine.apply_edit(root_id, start..end, &next_tok).unwrap();
        let _ = engine.compile_viewport_now().unwrap();
        cur.replace_range(start..end, &next_tok);
        prev_tok = next_tok;
    }

    // Compaction MUST NOT run on the critical fast path.
    assert_eq!(engine.revision_count(), 6);
    assert_eq!(count_eof_markers(engine.current_pdf_bytes()), 7);
    let vp_events = engine.poll_events();
    assert!(
        !vp_events
            .iter()
            .any(|e| matches!(e, EngineEvent::SessionCompacted { .. })),
        "compaction must not run during compile_viewport_now"
    );

    // Idle/background convergence triggers automatic compaction.
    let _ = engine.drive_background_convergence().unwrap();
    let bg_events = engine.poll_events();
    let compacted = bg_events
        .iter()
        .find_map(|e| match e {
            EngineEvent::SessionCompacted {
                new_full_pdf_len,
                reclaimed_bytes,
            } => Some((*new_full_pdf_len, *reclaimed_bytes)),
            _ => None,
        })
        .expect("expected SessionCompacted event");
    assert_eq!(compacted.0, engine.current_pdf_bytes().len());
    assert!(compacted.1 > 0, "expected reclaimed_bytes > 0");
    assert_eq!(engine.revision_count(), 0);
    assert_eq!(count_eof_markers(engine.current_pdf_bytes()), 1);
    assert_qpdf_check(engine.current_pdf_bytes(), "auto_compacted");

    // 7th edit resumes incremental updates cleanly.
    let next_tok = "COMPACT_REV_7_TOK";
    let start = cur.find(&prev_tok).unwrap();
    let _ = engine
        .apply_edit(root_id, start..start + prev_tok.len(), next_tok)
        .unwrap();
    let p7 = engine.compile_viewport_now().unwrap().unwrap();
    assert_eq!(p7.revision, 1);
    assert_eq!(engine.revision_count(), 1);
    assert_eq!(count_eof_markers(engine.current_pdf_bytes()), 2);
    assert_qpdf_check(engine.current_pdf_bytes(), "post_compaction_rev1");

    // 2. Trigger by max_dead_byte_ratio even when max_revisions is very large.
    // With real bundled DejaVu font outlines embedded in Rev 0, 12 single-token edits
    // accumulate ~1.3% dead bytes relative to live bytes, so use a 0.01 threshold.
    let ratio_cfg = EngineConfig {
        compaction_policy: CompactionPolicy {
            max_revisions: 1000,
            max_dead_byte_ratio: 0.01,
        },
        ..EngineConfig::default()
    };
    let mut r_engine = HotLatexEngine::new(ratio_cfg).unwrap();
    let r_root = r_engine
        .mount_file("main.tex", src.as_bytes().to_vec())
        .unwrap();
    let _ = r_engine.open_root("main.tex").unwrap();
    r_engine.set_viewport(19..=19);

    let mut r_cur = src;
    let mut r_prev = "PAGE_20_TOKEN".to_owned();
    for i in 1..=12 {
        let next = format!("RATIO_EDIT_{i:02}_TOK");
        let st = r_cur.find(&r_prev).unwrap();
        let _ = r_engine
            .apply_edit(r_root, st..st + r_prev.len(), &next)
            .unwrap();
        let _ = r_engine.compile_viewport_now().unwrap();
        r_cur.replace_range(st..st + r_prev.len(), &next);
        r_prev = next;
    }
    assert!(
        r_engine.dead_byte_ratio() >= 0.01,
        "expected dead_byte_ratio >= 0.01, got {}",
        r_engine.dead_byte_ratio()
    );
    let _ = r_engine.drive_background_convergence().unwrap();
    assert!(
        r_engine
            .poll_events()
            .iter()
            .any(|e| matches!(e, EngineEvent::SessionCompacted { .. })),
        "expected ratio-triggered SessionCompacted"
    );
    assert_eq!(count_eof_markers(r_engine.current_pdf_bytes()), 1);
    assert_qpdf_check(r_engine.current_pdf_bytes(), "ratio_compacted");
}

#[test]
fn final_export_standard_pdf20_and_pdf_a4_ua2() {
    let src = "\
\\documentclass{article}
\\begin{document}
\\section{Compliance Export}
This document validates standard PDF 2.0 and dual PDF/A-4 + PDF/UA-2 export via hlx-engine.
\\end{document}
";
    let mut engine = HotLatexEngine::new(EngineConfig {
        pdf_version: PdfVersion::Pdf20,
        ..EngineConfig::default()
    })
    .unwrap();
    let _ = engine
        .mount_file("main.tex", src.as_bytes().to_vec())
        .unwrap();
    let _ = engine.open_root("main.tex").unwrap();

    let std_cfg = ExportConfig {
        profile: ExportProfile::StandardPdf20,
        metadata: DocumentMetadata {
            title: Some("HotLaTeX Standard Export".to_owned()),
            language: "en-US".to_owned(),
            ..DocumentMetadata::default()
        },
        doc_seed: [7u8; 16],
    };
    let std_pdf = engine.export_pdf(std_cfg.clone()).unwrap();
    assert!(std_pdf.starts_with(b"%PDF-2.0"));
    assert_eq!(count_eof_markers(&std_pdf), 1);
    assert_qpdf_check(&std_pdf, "export_std_pdf20");

    // Deterministic byte-identical export check.
    let std_pdf_2 = engine.export_pdf(std_cfg).unwrap();
    assert_eq!(std_pdf, std_pdf_2);

    let compliant_cfg = ExportConfig {
        profile: ExportProfile::PdfA4AndUA2,
        metadata: DocumentMetadata {
            title: Some("HotLaTeX Compliant Export".to_owned()),
            author: Some("HotLaTeX Engine".to_owned()),
            language: "en-US".to_owned(),
            creation_date: Some(PdfDate::utc(2026, 12, 25, 12, 0, 0).unwrap()),
            mod_date: Some(PdfDate::utc(2026, 12, 25, 12, 0, 0).unwrap()),
            ..DocumentMetadata::default()
        },
        doc_seed: [9u8; 16],
    };
    let compliant_pdf = engine.export_pdf(compliant_cfg).unwrap();
    assert!(compliant_pdf.starts_with(b"%PDF-2.0"));
    assert_eq!(count_eof_markers(&compliant_pdf), 1);
    assert_qpdf_check(&compliant_pdf, "export_pdfa4_ua2");

    let qdf = qpdf_expand_qdf(&compliant_pdf, "export_pdfa4_ua2");
    assert!(qdf.contains("pdfaid:part"), "missing pdfaid:part in XMP");
    assert!(qdf.contains("/OutputIntents"), "missing /OutputIntents");
    assert!(qdf.contains("/MarkInfo"), "missing /MarkInfo");
    assert!(qdf.contains("/Marked true"), "missing /Marked true");
    assert!(qdf.contains("/Lang"), "missing /Lang");
    assert!(
        qdf.contains("/DisplayDocTitle true"),
        "missing /DisplayDocTitle true"
    );
    assert!(qdf.contains("/StructTreeRoot"), "missing /StructTreeRoot");
    assert!(qdf.contains("/ParentTree"), "missing /ParentTree");
}

#[test]
fn threaded_worker_coalescing_cancellation_and_nonblocking_sync() {
    let src = build_30_page_document();
    let cfg = EngineConfig {
        enable_background_worker: true,
        debounce_ms: 40,
        ..EngineConfig::default()
    };
    let mut engine = HotLatexEngine::new(cfg).unwrap();
    let callback_count = Arc::new(AtomicUsize::new(0));
    let cb_clone = Arc::clone(&callback_count);
    engine.subscribe_events(move |_ev| {
        cb_clone.fetch_add(1, Ordering::SeqCst);
    });

    let root_id = engine
        .mount_file("main.tex", src.as_bytes().to_vec())
        .unwrap();
    let _ = engine.open_root("main.tex").unwrap();
    engine.set_viewport(19..=19);

    let mut cur = src.clone();
    let mut prev = "PAGE_20_TOKEN".to_owned();
    let mut tokens = Vec::new();
    for i in 1..=5 {
        let next = format!("WORKER_EDIT_{i}_TOK");
        let st = cur.find(&prev).unwrap();
        let prev_cancel = engine.active_cancel_token();
        let _ = engine
            .apply_edit(root_id, st..st + prev.len(), &next)
            .unwrap();
        assert!(
            prev_cancel.is_cancelled(),
            "previous CancelToken must be cancelled immediately on edit {i}"
        );
        tokens.push(engine.active_cancel_token());
        cur.replace_range(st..st + prev.len(), &next);
        prev = next;
    }

    // Immediate spatial sync must work without blocking on the background worker.
    let orig_offset = src.find("PAGE_01_TOKEN").unwrap();
    let (l0, c0) = line_col_of(&src, orig_offset);
    let locs = engine.forward_sync(root_id, l0, c0);
    assert!(!locs.is_empty());
    let rect = locs[0].rect;
    assert!(
        engine
            .backward_sync(
                0,
                rect.x + rect.width * 0.5,
                rect.y + rect.height * 0.5,
                10.0
            )
            .is_some()
    );

    // Wait for both ViewportUpdated and BackgroundConverged events.
    let mut saw_viewport = false;
    let mut saw_background = false;
    for _ in 0..20 {
        let evs = engine.wait_for_events(Duration::from_millis(500));
        for ev in evs {
            match ev {
                EngineEvent::ViewportUpdated { .. } => saw_viewport = true,
                EngineEvent::BackgroundConverged {
                    page_count: 30,
                    converged: true,
                    ..
                } => saw_background = true,
                _ => {}
            }
        }
        if saw_viewport && saw_background {
            break;
        }
    }
    assert!(saw_viewport, "expected ViewportUpdated from worker thread");
    assert!(
        saw_background,
        "expected BackgroundConverged from worker thread"
    );
    assert!(callback_count.load(Ordering::SeqCst) >= 2);
    assert_qpdf_check(engine.current_pdf_bytes(), "worker_converged");
}

#[test]
fn step_sync_cross_ref_convergence_and_mounted_image() {
    let main_tex = "\
\\documentclass{article}
\\usepackage{graphicx}
\\begin{document}
See Section \\ref{sec:target} on page \\pageref{sec:target}.

\\begin{figure}
\\includegraphics[width=40pt]{pixel.png}
\\caption{Embedded red pixel}
\\end{figure}

\\newpage
\\section{Target}\\label{sec:target}
Cross-reference target text.
\\end{document}
";
    let mut engine = HotLatexEngine::new(EngineConfig::default()).unwrap();
    let _ = engine
        .mount_file("pixel.png", build_valid_1x1_png())
        .unwrap();
    let root_id = engine
        .mount_file("main.tex", main_tex.as_bytes().to_vec())
        .unwrap();
    let init = engine.open_root("main.tex").unwrap();
    assert_eq!(init.page_count, 2);
    assert!(init.converged);
    assert_qpdf_check(&init.pdf_bytes, "step_sync_init");

    // Edit before \section{Target} to insert a new page and shift \ref / \pageref.
    let marker = "\\section{Target}";
    let pos = main_tex.find(marker).unwrap();
    let inserted = "\\section{Inserted}\nExtra content.\n\n\\newpage\n";
    let _ = engine.apply_edit(root_id, pos..pos, inserted).unwrap();

    // First step_sync runs the viewport fast path.
    assert!(engine.step_sync().unwrap());
    // Second step_sync runs background convergence.
    assert!(engine.step_sync().unwrap());
    // Third step_sync sees idle state.
    assert!(!engine.step_sync().unwrap());

    assert_eq!(engine.page_count(), 3);
    let evs = engine.poll_events();
    assert!(evs.iter().any(|e| matches!(
        e,
        EngineEvent::BackgroundConverged {
            page_count: 3,
            converged: true,
            ..
        }
    )));
    assert_qpdf_check(engine.current_pdf_bytes(), "step_sync_converged");
}

struct FailingMockBackend {
    fail_mode: Arc<AtomicUsize>,
    root_file: Option<FileId>,
    span_table: Option<SpanTable>,
    line_index: Option<LineIndex>,
}

impl FailingMockBackend {
    fn build_single_rect_output(&self) -> CompileOutput {
        let mut resources = ResourceRegistry::new();
        let page = PageScene::new(
            0,
            Size::US_LETTER,
            vec![
                SceneItem::new(
                    hlx_scene::ItemId::from_raw(1),
                    Rect::new(72.0, 72.0, 100.0, 20.0).unwrap(),
                    SpanId::from_raw(1),
                    Some(StructTag::Paragraph),
                    SceneKind::Path(hlx_scene::PathItem {
                        commands: vec![
                            hlx_scene::PathCmd::MoveTo(Point::new(72.0, 72.0).unwrap()),
                            hlx_scene::PathCmd::LineTo(Point::new(172.0, 72.0).unwrap()),
                            hlx_scene::PathCmd::LineTo(Point::new(172.0, 92.0).unwrap()),
                            hlx_scene::PathCmd::LineTo(Point::new(72.0, 92.0).unwrap()),
                            hlx_scene::PathCmd::Close,
                        ],
                        fill: Some(hlx_scene::FillStyle {
                            color: Color::BLACK,
                            rule: hlx_scene::FillRule::NonZero,
                        }),
                        stroke: None,
                    }),
                )
                .unwrap(),
            ],
            &resources,
        )
        .unwrap();
        let _ = &mut resources;
        let page_arc = Arc::new(page);
        CompileOutput {
            font_data: BTreeMap::new(),
            image_data: BTreeMap::new(),
            pages: vec![page_arc],
            updated_pages: vec![0],
            resources: Arc::new(resources),
            properties: Arc::default(),
            diagnostics: Vec::new(),
            converged: true,
            metrics: CompileMetrics::default(),
        }
    }
}

impl CompilerBackend for FailingMockBackend {
    fn open_root(&mut self, root_file: FileId, vfs: &Vfs) -> Result<(), BackendError> {
        let bytes = vfs.read_bytes(root_file)?;
        let text = std::str::from_utf8(&bytes).unwrap();
        let table =
            SpanTable::from_ranges(root_file, &[ByteRange::new(0, text.len()).unwrap()]).unwrap();
        let first_span = table.entries()[0].span_id;
        let _ = first_span;
        self.root_file = Some(root_file);
        self.span_table = Some(table);
        self.line_index = Some(LineIndex::new(text));
        Ok(())
    }

    fn notify_vfs_change(&mut self, _changed_files: &[FileId], _vfs: &Vfs) {}

    fn compile_viewport(
        &mut self,
        _vfs: &Vfs,
        _viewport_page: u32,
        _cancel: &CancelToken,
    ) -> Result<CompileOutput, BackendError> {
        match self.fail_mode.load(Ordering::SeqCst) {
            1 => Err(BackendError::BackendFailure("simulated fatal error".into())),
            2 => Ok(CompileOutput {
                font_data: BTreeMap::new(),
                image_data: BTreeMap::new(),
                pages: Vec::new(),
                updated_pages: Vec::new(),
                resources: Arc::new(ResourceRegistry::new()),
                properties: Arc::default(),
                diagnostics: Vec::new(),
                converged: false,
                metrics: CompileMetrics::default(),
            }),
            _ => Ok(self.build_single_rect_output_with_table_span()),
        }
    }

    fn converge_background(
        &mut self,
        vfs: &Vfs,
        cancel: &CancelToken,
    ) -> Result<CompileOutput, BackendError> {
        self.compile_viewport(vfs, 0, cancel)
    }

    fn span_table(&self, file_id: FileId) -> Option<SpanTable> {
        if self.root_file == Some(file_id) {
            self.span_table.clone()
        } else {
            None
        }
    }

    fn line_index(&self, file_id: FileId) -> Option<LineIndex> {
        if self.root_file == Some(file_id) {
            self.line_index.clone()
        } else {
            None
        }
    }
}

impl FailingMockBackend {
    fn build_single_rect_output_with_table_span(&self) -> CompileOutput {
        let mut out = self.build_single_rect_output();
        if let Some(span_id) = self
            .span_table
            .as_ref()
            .and_then(|t| t.entries().first().map(|e| e.span_id))
        {
            let resources = ResourceRegistry::new();
            let item = SceneItem::new(
                hlx_scene::ItemId::from_raw(1),
                Rect::new(72.0, 72.0, 100.0, 20.0).unwrap(),
                span_id,
                Some(StructTag::Paragraph),
                SceneKind::Path(hlx_scene::PathItem {
                    commands: vec![
                        hlx_scene::PathCmd::MoveTo(Point::new(72.0, 72.0).unwrap()),
                        hlx_scene::PathCmd::LineTo(Point::new(172.0, 72.0).unwrap()),
                        hlx_scene::PathCmd::LineTo(Point::new(172.0, 92.0).unwrap()),
                        hlx_scene::PathCmd::LineTo(Point::new(72.0, 92.0).unwrap()),
                        hlx_scene::PathCmd::Close,
                    ],
                    fill: Some(hlx_scene::FillStyle {
                        color: Color::BLACK,
                        rule: hlx_scene::FillRule::NonZero,
                    }),
                    stroke: None,
                }),
            )
            .unwrap();
            let page = PageScene::new(0, Size::US_LETTER, vec![item], &resources).unwrap();
            out.pages = vec![Arc::new(page)];
            out.resources = Arc::new(resources);
        }
        out
    }
}

#[allow(dead_code)]
fn _assert_send_unused(_: &Mutex<()>, _: &AtomicBool) {}

fn count_dark_text_pixels(rgba: &[u8]) -> usize {
    rgba.as_chunks::<4>()
        .0
        .iter()
        .filter(|px| px[0] < 180 && px[1] < 180 && px[2] < 180 && px[3] == 255)
        .count()
}

fn assert_no_paths_or_images(items: &[SceneItem]) {
    for item in items {
        match &item.kind {
            SceneKind::Path(_) => panic!("expected text-only scene with no Path items: {item:?}"),
            SceneKind::Image(_) => {
                panic!("expected text-only scene with no Image items: {item:?}")
            }
            SceneKind::Group(g) => assert_no_paths_or_images(&g.children),
            SceneKind::GlyphRun(_) | SceneKind::LinkAnnotation(_) => {}
        }
    }
}

fn run_pdftotext_if_available(pdf_bytes: &[u8], label: &str) -> Option<String> {
    let path = write_temp_pdf(pdf_bytes, label);
    let output = Command::new("pdftotext").arg(&path).arg("-").output();
    let _ = std::fs::remove_file(&path);
    match output {
        Ok(out) => {
            assert!(
                out.status.success(),
                "pdftotext failed for `{label}` (status={}): {}",
                out.status,
                String::from_utf8_lossy(&out.stderr)
            );
            Some(String::from_utf8_lossy(&out.stdout).into_owned())
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
        Err(err) => panic!("failed to run pdftotext for `{label}`: {err}"),
    }
}

#[test]
fn text_only_document_renders_visible_dark_text_pixels_live_and_compacted() {
    let source = "\
\\documentclass[11pt]{article}
\\begin{document}
\\section{Typography Check}
This paragraph contains only text with \\textbf{bold}, \\textit{italic}, and \\texttt{monospace} runs.

Standard ligatures appear in office, waffle, and flying while accents appear in café and résumé.

Inline math symbols render cleanly too: $\\alpha + \\beta = \\gamma$.
\\end{document}
";

    let mut engine = HotLatexEngine::new(EngineConfig::default()).unwrap();
    engine
        .mount_file("main.tex", source.as_bytes().to_vec())
        .unwrap();
    let initial = engine.open_root("main.tex").unwrap();
    assert_eq!(initial.page_count, 1);

    let doc = engine.current_document().expect("document must exist");
    assert_no_paths_or_images(&doc.pages[0].items);

    assert_qpdf_check(&initial.pdf_bytes, "text_only_live");

    let mut renderer =
        hlx_render::IncrementalPdfRenderer::new(hlx_render::RenderConfig::default()).unwrap();
    renderer
        .load_pdf(Arc::from(initial.pdf_bytes.as_slice()))
        .unwrap();
    let live_pixmap = renderer.render_page(0, 144.0).unwrap();
    let live_total = (live_pixmap.width as usize) * (live_pixmap.height as usize);
    let live_dark = count_dark_text_pixels(&live_pixmap.pixels);
    assert!(
        live_dark >= 1_000,
        "expected >= 1000 dark text pixels in live render, got {live_dark}"
    );
    assert!(
        live_dark < live_total / 2,
        "unexpectedly dark live page: {live_dark}/{live_total}"
    );

    let compacted = engine.export_pdf(ExportConfig::default()).unwrap();
    assert_eq!(count_eof_markers(&compacted), 1);
    assert_qpdf_check(&compacted, "text_only_compacted");

    renderer.load_pdf(Arc::from(compacted.as_slice())).unwrap();
    let compact_pixmap = renderer.render_page(0, 144.0).unwrap();
    let compact_total = (compact_pixmap.width as usize) * (compact_pixmap.height as usize);
    let compact_dark = count_dark_text_pixels(&compact_pixmap.pixels);
    assert!(
        compact_dark >= 1_000,
        "expected >= 1000 dark text pixels in compacted render, got {compact_dark}"
    );
    assert!(
        compact_dark < compact_total / 2,
        "unexpectedly dark compacted page: {compact_dark}/{compact_total}"
    );

    for (pdf, label) in [
        (&initial.pdf_bytes, "text_only_live_txt"),
        (&compacted, "text_only_compacted_txt"),
    ] {
        if let Some(extracted) = run_pdftotext_if_available(pdf, label) {
            for needle in [
                "bold",
                "italic",
                "monospace",
                "café",
                "résumé",
                "α",
                "β",
                "γ",
            ] {
                assert!(
                    extracted.contains(needle),
                    "expected `{needle}` in pdftotext output for `{label}`, got:\n{extracted}"
                );
            }
            assert!(
                extracted.contains("office")
                    || extracted.contains("o\u{FB00}ice")
                    || extracted.contains("of\u{FB01}ce")
                    || extracted.contains("o\u{FB03}ce"),
                "expected ligature word `office` in pdftotext output for `{label}`, got:\n{extracted}"
            );
        }
    }
}

/// Sets one glyph in a font that only [`CompileOutput::font_data`] provides. Each change to the
/// project switches to another font.
struct OwnFontBackend {
    padding: usize,
}

impl CompilerBackend for OwnFontBackend {
    fn open_root(&mut self, _root_file: FileId, _vfs: &Vfs) -> Result<(), BackendError> {
        Ok(())
    }

    fn notify_vfs_change(&mut self, _changed_files: &[FileId], _vfs: &Vfs) {
        self.padding += 4;
    }

    fn compile_viewport(
        &mut self,
        _vfs: &Vfs,
        _viewport_page: u32,
        _cancel: &CancelToken,
    ) -> Result<CompileOutput, BackendError> {
        // Trailing bytes don't change the font, but they give it a hash the engine doesn't know.
        let mut font =
            hlx_backend::builtin_font_bytes(hlx_backend::FontSlot::SerifRegular).to_vec();
        font.resize(font.len() + self.padding, 0);
        let content_hash = ContentHash::hash_bytes(&font);

        let mut resources = ResourceRegistry::new();
        let font_id = resources
            .register_font(FontDescriptor {
                family_name: "Own".to_owned(),
                postscript_name: "Own-Regular".to_owned(),
                style: FontStyle::Normal,
                weight: 400,
                content_hash,
                units_per_em: 1000,
            })
            .unwrap();
        let run = GlyphRun {
            font: font_id,
            font_size_pt: 40.0,
            color: Color::BLACK,
            origin: Point::new(72.0, 112.0).unwrap(),
            glyphs: vec![PositionedGlyph {
                glyph_id: 40,
                x_advance: 30.0,
                x_offset: 0.0,
                y_offset: 0.0,
                unicode_cluster: "x".to_owned(),
            }],
        };
        let item = SceneItem::new(
            hlx_scene::ItemId::from_raw(1),
            Rect::new(72.0, 72.0, 40.0, 40.0).unwrap(),
            SpanId::DETACHED,
            None,
            SceneKind::GlyphRun(run),
        )
        .unwrap();
        let page = PageScene::new(0, Size::US_LETTER, vec![item], &resources).unwrap();
        Ok(CompileOutput {
            font_data: BTreeMap::from([(content_hash, Arc::from(font))]),
            image_data: BTreeMap::new(),
            pages: vec![Arc::new(page)],
            updated_pages: vec![0],
            resources: Arc::new(resources),
            properties: Arc::default(),
            diagnostics: Vec::new(),
            converged: true,
            metrics: CompileMetrics::default(),
        })
    }

    fn converge_background(
        &mut self,
        vfs: &Vfs,
        cancel: &CancelToken,
    ) -> Result<CompileOutput, BackendError> {
        self.compile_viewport(vfs, 0, cancel)
    }

    fn span_table(&self, _file_id: FileId) -> Option<SpanTable> {
        None
    }

    fn line_index(&self, _file_id: FileId) -> Option<LineIndex> {
        None
    }
}

#[test]
fn fonts_loaded_by_the_backend_reach_the_pdf() {
    let mut engine = HotLatexEngine::with_backend(
        EngineConfig::default(),
        Box::new(OwnFontBackend { padding: 4 }),
    )
    .unwrap();
    let root = engine.mount_file("main.tex", b"x".to_vec()).unwrap();
    engine.open_root("main.tex").unwrap();

    let dark_pixels = |pdf: &[u8]| {
        let mut renderer =
            hlx_render::IncrementalPdfRenderer::new(hlx_render::RenderConfig::default()).unwrap();
        renderer.load_pdf(Arc::from(pdf)).unwrap();
        count_dark_text_pixels(&renderer.render_page(0, 144.0).unwrap().pixels)
    };
    assert_qpdf_check(engine.current_pdf_bytes(), "own_font_open");
    assert!(dark_pixels(engine.current_pdf_bytes()) > 100);

    // The edit brings a font that the engine has not seen yet.
    let revision = engine.current_pdf_bytes().len();
    engine.apply_edit(root, 0..1, "y").unwrap();
    while engine.step_sync().unwrap() {}
    assert!(engine.current_pdf_bytes().len() > revision);
    assert_qpdf_check(engine.current_pdf_bytes(), "own_font_edit");
    assert!(dark_pixels(engine.current_pdf_bytes()) > 100);
}

fn image_warnings(engine: &HotLatexEngine) -> Vec<String> {
    engine
        .diagnostics()
        .iter()
        .filter(|d| d.code == DiagnosticCode::MissingImage)
        .map(|d| {
            assert_eq!(d.severity, Severity::Warning);
            d.message.clone()
        })
        .collect()
}

fn count_pages(pdf: &[u8]) -> usize {
    HayroPdf::new(Arc::new(pdf.to_vec()))
        .expect("hayro parses the PDF")
        .pages()
        .len()
}

#[test]
fn an_unreadable_image_costs_only_that_image() {
    // Valid header, so the compiler places the picture, but the pixel data is cut off.
    let mut broken = build_valid_1x1_png();
    broken.truncate(40);

    let main_tex = "\
\\documentclass{article}
\\usepackage{graphicx}
\\begin{document}
First page.

\\begin{figure}
\\includegraphics[width=40pt]{broken.png}
\\end{figure}

\\newpage
Second page.

\\begin{figure}
\\includegraphics[width=40pt]{good.png}
\\end{figure}

\\newpage
Third page.
\\end{document}
";
    let mut engine = HotLatexEngine::new(EngineConfig {
        enable_background_worker: false,
        ..EngineConfig::default()
    })
    .unwrap();
    engine.mount_file("broken.png", broken.clone()).unwrap();
    engine
        .mount_file("good.png", build_valid_1x1_png())
        .unwrap();
    let root_id = engine
        .mount_file("main.tex", main_tex.as_bytes().to_vec())
        .unwrap();

    let init = engine.open_root("main.tex").unwrap();
    assert_eq!(init.page_count, 3);
    assert_eq!(count_pages(&init.pdf_bytes), 3);
    assert_qpdf_check(&init.pdf_bytes, "bad_image_first");
    let warnings = image_warnings(&engine);
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(warnings[0].contains("`broken.png`"), "{}", warnings[0]);
    assert!(warnings[0].contains("truncated PNG"), "{}", warnings[0]);
    assert!(init.diagnostics.iter().any(|d| d.message == warnings[0]));

    // An edit on another page: pages are added, the warning stays.
    let at = main_tex.find("Third page.").unwrap();
    engine
        .apply_edit(root_id, at..at, "Inserted.\n\n\\newpage\n")
        .unwrap();
    engine.set_viewport(0..=3);
    let patch = engine.compile_viewport_now().unwrap().expect("a revision");
    assert!(!patch.appended_bytes.is_empty());
    assert_eq!(image_warnings(&engine), warnings);
    engine.drive_to_convergence().unwrap();
    assert_eq!(image_warnings(&engine), warnings);
    assert_eq!(count_pages(engine.current_pdf_bytes()), 4);
    assert_qpdf_check(engine.current_pdf_bytes(), "bad_image_edited");

    // Standard export keeps every page; compliance profiles still refuse to drop a figure.
    let exported = engine.export_pdf(ExportConfig::default()).unwrap();
    assert_eq!(count_pages(&exported), 4);
    assert_qpdf_check(&exported, "bad_image_export");
    let again = engine.export_pdf(ExportConfig::default()).unwrap();
    assert_eq!(exported, again);
    for profile in [ExportProfile::PdfA4, ExportProfile::PdfUA2] {
        let mut config = ExportConfig {
            profile,
            ..ExportConfig::default()
        };
        config.metadata.title = Some("Title".to_string());
        assert!(engine.export_pdf(config).is_err(), "{profile:?}");
    }

    // Replacing the file removes the warning.
    let mut fixed = build_valid_1x1_png();
    fixed.extend_from_slice(b"new contents");
    engine.mount_file("broken.png", fixed).unwrap();
    // The built-in backend reads the file again once the figure's source changes.
    let at = main_tex.find("40pt]{broken").unwrap();
    engine.apply_edit(root_id, at..at + 2, "41").unwrap();
    engine.drive_to_convergence().unwrap();
    assert_eq!(image_warnings(&engine), Vec::<String>::new());
    assert_qpdf_check(engine.current_pdf_bytes(), "bad_image_fixed");
}

#[test]
fn an_image_broken_while_editing_is_reported_and_keeps_the_update() {
    let main_tex = "\
\\documentclass{article}
\\usepackage{graphicx}
\\begin{document}
Text.

\\end{document}
";
    let mut broken = build_valid_1x1_png();
    broken.truncate(40);
    let mut engine = HotLatexEngine::new(EngineConfig {
        enable_background_worker: false,
        ..EngineConfig::default()
    })
    .unwrap();
    engine.mount_file("broken.png", broken).unwrap();
    let root_id = engine
        .mount_file("main.tex", main_tex.as_bytes().to_vec())
        .unwrap();
    engine.open_root("main.tex").unwrap();
    assert!(image_warnings(&engine).is_empty());

    let at = main_tex.find("\\end{document}").unwrap();
    let figure = "\\begin{figure}\n\\includegraphics[width=40pt]{broken.png}\n\\end{figure}\n\n\
                  \\newpage\nMore.\n";
    engine.apply_edit(root_id, at..at, figure).unwrap();
    engine.set_viewport(0..=1);
    assert!(engine.compile_viewport_now().unwrap().is_some());
    assert_eq!(image_warnings(&engine).len(), 1);
    assert_eq!(engine.page_count(), 2);

    // Removing the picture removes the warning.
    engine
        .apply_edit(root_id, at..at + figure.len(), "")
        .unwrap();
    engine.drive_to_convergence().unwrap();
    assert!(image_warnings(&engine).is_empty());
}

#[test]
fn contents_can_be_replaced_by_other_encodings() {
    let mut engine = HotLatexEngine::new(EngineConfig {
        enable_background_worker: false,
        ..EngineConfig::default()
    })
    .unwrap();
    let source = "\\documentclass{article}\\begin{document}é\\end{document}";
    let root = engine
        .mount_file("main.tex", source.as_bytes().to_vec())
        .unwrap();
    engine.open_root("main.tex").unwrap();
    engine.apply_edit(root, 0..0, "% \n").unwrap();

    // Also after an edit, and nothing of the old text is left.
    let latin1 = b"\\documentclass{article}\\begin{document}\xe9\n\\end{document}";
    let ticket = engine.replace_contents(root, latin1.to_vec()).unwrap();
    assert!(!ticket.was_noop);
    assert_eq!(engine.line_index(root).unwrap().len(), latin1.len());
    assert!(engine.apply_edit(root, 0..0, "x").is_err());
    let again = engine.replace_contents(root, latin1.to_vec()).unwrap();
    assert!(again.was_noop);

    let changed = source.replace('é', "e");
    engine.replace_contents(root, changed.into_bytes()).unwrap();
    engine.drive_to_convergence().unwrap();
    assert!(engine.diagnostics().is_empty());
}
