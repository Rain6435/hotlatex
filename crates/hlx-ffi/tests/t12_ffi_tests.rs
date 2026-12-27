#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::ffi::{CStr, CString};
use std::io::Write as _;
use std::process::Command;
use std::ptr;
use std::slice;
use std::sync::atomic::{AtomicUsize, Ordering};

use hlx_ffi::{
    HlxBackendKind, HlxByteBuf, HlxDiagnosticList, HlxDiagnosticView, HlxDirtyRect, HlxEngine,
    HlxExportProfile, HlxLocationList, HlxPatch, HlxPdfDate, HlxPdfLocation, HlxPixmap, HlxRect,
    HlxSourceHit, HlxStatus, hlx_apply_edit, hlx_backward_sync, hlx_byte_buf_data,
    hlx_byte_buf_free, hlx_byte_buf_len, hlx_diagnostic_list_free, hlx_diagnostic_list_get,
    hlx_diagnostic_list_len, hlx_drive_background, hlx_engine_config_default,
    hlx_engine_diagnostics, hlx_engine_free, hlx_engine_new, hlx_engine_page_count,
    hlx_export_config_default, hlx_export_pdf, hlx_forward_sync, hlx_last_error_message,
    hlx_location_list_free, hlx_location_list_get, hlx_location_list_len, hlx_mount_file,
    hlx_open_root, hlx_patch_base_offset, hlx_patch_bytes, hlx_patch_dirty_rect_count,
    hlx_patch_dirty_rect_get, hlx_patch_free, hlx_patch_revision, hlx_pixmap_free,
    hlx_pixmap_height, hlx_pixmap_origin_x, hlx_pixmap_origin_y, hlx_pixmap_rgba, hlx_pixmap_width,
    hlx_render_region, hlx_set_viewport,
};

static TEMP_COUNTER: AtomicUsize = AtomicUsize::new(0);

fn write_temp_pdf(bytes: &[u8], label: &str) -> std::path::PathBuf {
    let id = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let path =
        std::env::temp_dir().join(format!("hlx_t12_{label}_{}_{id}.pdf", std::process::id()));
    let mut f = std::fs::File::create(&path).unwrap();
    f.write_all(bytes).unwrap();
    f.flush().unwrap();
    path
}

fn assert_qpdf_clean(pdf_bytes: &[u8], label: &str) {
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
        "qpdf --check failed for `{label}`:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        stderr.trim().is_empty(),
        "qpdf --check emitted stderr for `{label}`:\n{stderr}"
    );
    assert!(
        !stdout.contains("WARNING"),
        "qpdf --check emitted WARNING for `{label}`:\n{stdout}"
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
    pdf_bytes.windows(5).filter(|w| *w == b"%%EOF").count()
}

fn last_error_string() -> String {
    // SAFETY: `hlx_last_error_message` always returns a valid null-terminated C string pointer.
    unsafe { CStr::from_ptr(hlx_last_error_message()) }
        .to_string_lossy()
        .into_owned()
}

fn line_col_of(text: &str, byte_offset: usize) -> (u32, u32) {
    let mut line = 0u32;
    let mut col = 0u32;
    for b in &text.as_bytes()[..byte_offset] {
        if *b == b'\n' {
            line += 1;
            col = 0;
        } else {
            col += 1;
        }
    }
    (line, col)
}

#[test]
fn null_pointer_and_free_null_safety() {
    // SAFETY: All `hlx_*` entrypoints in this test either accept NULL as a safe no-op or validate
    // NULL pointers and return `HLX_ERR_NULL_PTR`; `&mut len` points to live initialized stack memory.
    unsafe {
        hlx_engine_free(ptr::null_mut());
        hlx_patch_free(ptr::null_mut());
        hlx_pixmap_free(ptr::null_mut());
        hlx_byte_buf_free(ptr::null_mut());
        hlx_location_list_free(ptr::null_mut());
        hlx_diagnostic_list_free(ptr::null_mut());

        assert_eq!(hlx_engine_page_count(ptr::null()), 0);
        assert_eq!(hlx_patch_revision(ptr::null()), 0);
        assert_eq!(hlx_patch_base_offset(ptr::null()), 0);
        assert_eq!(hlx_patch_dirty_rect_count(ptr::null()), 0);
        let mut len = 99usize;
        assert!(hlx_patch_bytes(ptr::null(), &mut len).is_null());
        assert_eq!(len, 0);
        len = 99;
        assert!(hlx_byte_buf_data(ptr::null(), &mut len).is_null());
        assert_eq!(len, 0);
        assert_eq!(hlx_byte_buf_len(ptr::null()), 0);
        assert_eq!(hlx_location_list_len(ptr::null()), 0);
        assert_eq!(hlx_diagnostic_list_len(ptr::null()), 0);
        assert_eq!(hlx_pixmap_width(ptr::null()), 0);
        assert_eq!(hlx_pixmap_height(ptr::null()), 0);
        assert_eq!(hlx_pixmap_origin_x(ptr::null()), 0);
        assert_eq!(hlx_pixmap_origin_y(ptr::null()), 0);
        len = 99;
        assert!(hlx_pixmap_rgba(ptr::null(), &mut len).is_null());
        assert_eq!(len, 0);

        assert_eq!(
            hlx_engine_new(ptr::null(), ptr::null_mut()),
            HlxStatus::HLX_ERR_NULL_PTR
        );
        assert_eq!(
            hlx_mount_file(
                ptr::null_mut(),
                ptr::null(),
                ptr::null(),
                0,
                ptr::null_mut()
            ),
            HlxStatus::HLX_ERR_NULL_PTR
        );
        assert_eq!(
            hlx_open_root(ptr::null_mut(), ptr::null(), ptr::null_mut()),
            HlxStatus::HLX_ERR_NULL_PTR
        );
        assert_eq!(
            hlx_set_viewport(ptr::null_mut(), 0, 0),
            HlxStatus::HLX_ERR_NULL_PTR
        );
        assert_eq!(
            hlx_apply_edit(ptr::null_mut(), 0, 0, 0, ptr::null(), 0, ptr::null_mut()),
            HlxStatus::HLX_ERR_NULL_PTR
        );
        assert_eq!(
            hlx_drive_background(ptr::null_mut(), ptr::null_mut()),
            HlxStatus::HLX_ERR_NULL_PTR
        );
        assert_eq!(
            hlx_engine_diagnostics(ptr::null(), ptr::null_mut()),
            HlxStatus::HLX_ERR_NULL_PTR
        );
        assert_eq!(
            hlx_forward_sync(ptr::null(), 0, 0, 0, ptr::null_mut()),
            HlxStatus::HLX_ERR_NULL_PTR
        );
        assert_eq!(
            hlx_backward_sync(
                ptr::null(),
                0,
                0.0,
                0.0,
                1.0,
                ptr::null_mut(),
                ptr::null_mut()
            ),
            HlxStatus::HLX_ERR_NULL_PTR
        );
        assert_eq!(
            hlx_render_region(
                ptr::null_mut(),
                0,
                HlxRect {
                    x: 0.0,
                    y: 0.0,
                    width: 10.0,
                    height: 10.0,
                },
                72.0,
                ptr::null_mut()
            ),
            HlxStatus::HLX_ERR_NULL_PTR
        );
        assert_eq!(
            hlx_export_pdf(ptr::null(), ptr::null(), ptr::null_mut()),
            HlxStatus::HLX_ERR_NULL_PTR
        );
        assert_eq!(
            hlx_patch_dirty_rect_get(ptr::null(), 0, ptr::null_mut()),
            HlxStatus::HLX_ERR_NULL_PTR
        );
        assert_eq!(
            hlx_location_list_get(ptr::null(), 0, ptr::null_mut()),
            HlxStatus::HLX_ERR_NULL_PTR
        );
        assert_eq!(
            hlx_diagnostic_list_get(ptr::null(), 0, ptr::null_mut()),
            HlxStatus::HLX_ERR_NULL_PTR
        );
    }
    assert!(!last_error_string().is_empty());
}

#[test]
fn invalid_utf8_vfs_compliance_and_render_error_codes() {
    let bad_path = [0xFFu8, 0x00u8];
    let missing = CString::new("missing.tex").unwrap();
    let main_name = CString::new("main.tex").unwrap();
    let doc = "\\documentclass{article}\n\\begin{document}\nHello FFI.\n\\end{document}\n";
    let bad_utf8 = [0x80u8, 0x81u8];

    // SAFETY: Every pointer passed to `hlx_*` references a valid local variable, CString, or
    // handle owned by this test function, and `engine` is freed before return.
    unsafe {
        let mut engine: *mut HlxEngine = ptr::null_mut();
        assert_eq!(hlx_engine_new(ptr::null(), &mut engine), HlxStatus::HLX_OK);
        assert!(!engine.is_null());

        // Invalid UTF-8 path.
        let mut file_id = 0u32;
        assert_eq!(
            hlx_mount_file(
                engine,
                bad_path.as_ptr().cast(),
                ptr::null(),
                0,
                &mut file_id
            ),
            HlxStatus::HLX_ERR_INVALID_UTF8
        );

        // Non-existent root -> HLX_ERR_VFS.
        let mut buf: *mut HlxByteBuf = ptr::null_mut();
        assert_eq!(
            hlx_open_root(engine, missing.as_ptr(), &mut buf),
            HlxStatus::HLX_ERR_VFS
        );
        assert!(buf.is_null());

        // Render before open_root -> HLX_ERR_RENDER.
        let mut pixmap: *mut HlxPixmap = ptr::null_mut();
        assert_eq!(
            hlx_render_region(
                engine,
                0,
                HlxRect {
                    x: 0.0,
                    y: 0.0,
                    width: 100.0,
                    height: 100.0,
                },
                72.0,
                &mut pixmap
            ),
            HlxStatus::HLX_ERR_RENDER
        );

        // Mount valid doc and open.
        assert_eq!(
            hlx_mount_file(
                engine,
                main_name.as_ptr(),
                doc.as_ptr(),
                doc.len(),
                &mut file_id
            ),
            HlxStatus::HLX_OK
        );
        assert_eq!(
            hlx_open_root(engine, main_name.as_ptr(), &mut buf),
            HlxStatus::HLX_OK
        );
        hlx_byte_buf_free(buf);

        // Invalid UTF-8 replacement in hlx_apply_edit.
        let mut patch: *mut HlxPatch = ptr::null_mut();
        assert_eq!(
            hlx_apply_edit(
                engine,
                file_id,
                0,
                0,
                bad_utf8.as_ptr().cast(),
                bad_utf8.len(),
                &mut patch
            ),
            HlxStatus::HLX_ERR_INVALID_UTF8
        );

        // Negative radius in hlx_backward_sync -> HLX_ERR_INVALID_ARG.
        let mut hit = HlxSourceHit {
            span_id: 0,
            file_id: 0,
            line: 0,
            col_utf8: 0,
            col_utf16: 0,
            byte_offset: 0,
            pdf_rect: HlxRect {
                x: 0.0,
                y: 0.0,
                width: 0.0,
                height: 0.0,
            },
            confidence: hlx_ffi::HlxMatchConfidence::HLX_MATCH_EXACT,
        };
        let mut found = true;
        assert_eq!(
            hlx_backward_sync(engine, 0, 10.0, 10.0, -5.0, &mut hit, &mut found),
            HlxStatus::HLX_ERR_INVALID_ARG
        );
        assert!(!found);

        // PDF/A-4 + PDF/UA-2 export without required title -> HLX_ERR_COMPLIANCE.
        let mut exp_cfg = hlx_export_config_default();
        exp_cfg.profile = HlxExportProfile::HLX_EXPORT_PDF_A4_UA2;
        let mut exp_buf: *mut HlxByteBuf = ptr::null_mut();
        assert_eq!(
            hlx_export_pdf(engine, &exp_cfg, &mut exp_buf),
            HlxStatus::HLX_ERR_COMPLIANCE
        );
        assert!(exp_buf.is_null());

        // Invalid DPI -> HLX_ERR_RENDER.
        assert_eq!(
            hlx_render_region(
                engine,
                0,
                HlxRect {
                    x: 0.0,
                    y: 0.0,
                    width: 100.0,
                    height: 100.0,
                },
                0.0,
                &mut pixmap
            ),
            HlxStatus::HLX_ERR_RENDER
        );

        hlx_engine_free(engine);
    }
}

#[test]
fn full_c_abi_roundtrip_with_qpdf() {
    let mut cfg = hlx_engine_config_default();
    cfg.has_doc_seed = true;
    cfg.doc_seed = [42u8; 16];
    cfg.max_revisions = 50;
    cfg.max_dead_byte_ratio = 10.0;

    let mut doc = String::from(
        "\\documentclass[10pt]{article}\n\
         \\usepackage{geometry}\n\
         \\geometry{letterpaper,margin=1in}\n\
         \\begin{document}\n\
         \\section{Page One}\n\
         First page content.\n\
         \\newpage\n\
         \\section{Page Two}\n\
         Body text containing \\underline{EDIT_TOKEN_0} for incremental streaming.\n\
         \\newpage\n\
         \\section{Page Three}\n\
         Third page remains untouched.\n\
         \\newpage\n\
         \\section{Page Four}\n\
         Fourth page remains untouched.\n\
         \\end{document}\n",
    );

    let main_name = CString::new("main.tex").unwrap();
    let title = CString::new("HotLaTeX FFI Round-Trip").unwrap();
    let author = CString::new("HotLaTeX").unwrap();
    let lang = CString::new("en-US").unwrap();

    // SAFETY: All pointers reference valid local variables, CStrings, or live handles owned by
    // this test. Borrowed slice pointers returned by `hlx_*_data` / `hlx_patch_bytes` /
    // `hlx_pixmap_rgba` are copied or inspected before their owning handle is freed.
    let (stream_pdf, export_pdf) = unsafe {
        let mut engine: *mut HlxEngine = ptr::null_mut();
        assert_eq!(hlx_engine_new(&cfg, &mut engine), HlxStatus::HLX_OK);

        let mut file_id = 0u32;
        assert_eq!(
            hlx_mount_file(
                engine,
                main_name.as_ptr(),
                doc.as_ptr(),
                doc.len(),
                &mut file_id
            ),
            HlxStatus::HLX_OK
        );

        let mut init_buf: *mut HlxByteBuf = ptr::null_mut();
        assert_eq!(
            hlx_open_root(engine, main_name.as_ptr(), &mut init_buf),
            HlxStatus::HLX_OK
        );
        assert!(hlx_engine_page_count(engine) >= 4);

        let mut init_len = 0usize;
        let init_ptr = hlx_byte_buf_data(init_buf, &mut init_len);
        assert_eq!(init_len, hlx_byte_buf_len(init_buf));
        let mut stream_pdf = slice::from_raw_parts(init_ptr, init_len).to_vec();
        hlx_byte_buf_free(init_buf);

        assert_eq!(hlx_set_viewport(engine, 0, 3), HlxStatus::HLX_OK);

        let mut last_dirty = HlxDirtyRect {
            page_index: 0,
            rect: HlxRect {
                x: 0.0,
                y: 0.0,
                width: 0.0,
                height: 0.0,
            },
        };
        let mut final_offset = 0usize;
        let tokens = [
            "EDIT_TOKEN_0",
            "EDIT_TOKEN_1",
            "EDIT_TOKEN_2",
            "EDIT_TOKEN_3",
        ];
        for i in 0..3 {
            let start = doc.find(tokens[i]).unwrap();
            let end = start + tokens[i].len();
            let repl = tokens[i + 1];
            doc.replace_range(start..end, repl);
            final_offset = start;

            let mut patch: *mut HlxPatch = ptr::null_mut();
            assert_eq!(
                hlx_apply_edit(
                    engine,
                    file_id,
                    start,
                    end,
                    repl.as_ptr().cast(),
                    repl.len(),
                    &mut patch
                ),
                HlxStatus::HLX_OK
            );
            assert!(!patch.is_null());
            assert_eq!(hlx_patch_revision(patch), (i + 1) as u64);
            assert_eq!(hlx_patch_base_offset(patch), stream_pdf.len() as u64);

            let mut patch_len = 0usize;
            let patch_ptr = hlx_patch_bytes(patch, &mut patch_len);
            assert!(patch_len > 0 && patch_len < 15_360);
            let patch_bytes = slice::from_raw_parts(patch_ptr, patch_len);
            stream_pdf.extend_from_slice(patch_bytes);

            assert!(hlx_patch_dirty_rect_count(patch) > 0);
            assert_eq!(
                hlx_patch_dirty_rect_get(patch, 0, &mut last_dirty),
                HlxStatus::HLX_OK
            );
            hlx_patch_free(patch);
        }

        // Forward & backward sync round-trip.
        let (line, col) = line_col_of(&doc, final_offset);
        let mut locs: *mut HlxLocationList = ptr::null_mut();
        assert_eq!(
            hlx_forward_sync(engine, file_id, line, col, &mut locs),
            HlxStatus::HLX_OK
        );
        assert!(hlx_location_list_len(locs) > 0);
        let mut loc = HlxPdfLocation {
            page_index: 0,
            rect: HlxRect {
                x: 0.0,
                y: 0.0,
                width: 0.0,
                height: 0.0,
            },
            confidence: hlx_ffi::HlxMatchConfidence::HLX_MATCH_EXACT,
        };
        assert_eq!(hlx_location_list_get(locs, 0, &mut loc), HlxStatus::HLX_OK);
        hlx_location_list_free(locs);

        let mut hit = HlxSourceHit {
            span_id: 0,
            file_id: 0,
            line: 0,
            col_utf8: 0,
            col_utf16: 0,
            byte_offset: 0,
            pdf_rect: HlxRect {
                x: 0.0,
                y: 0.0,
                width: 0.0,
                height: 0.0,
            },
            confidence: hlx_ffi::HlxMatchConfidence::HLX_MATCH_EXACT,
        };
        let mut found = false;
        assert_eq!(
            hlx_backward_sync(
                engine,
                loc.page_index,
                loc.rect.x + loc.rect.width * 0.5,
                loc.rect.y + loc.rect.height * 0.5,
                12.0,
                &mut hit,
                &mut found
            ),
            HlxStatus::HLX_OK
        );
        assert!(found);
        assert_eq!(hit.file_id, file_id);
        assert_eq!(hit.line, line);

        // Dirty region render.
        let mut pixmap: *mut HlxPixmap = ptr::null_mut();
        assert_eq!(
            hlx_render_region(
                engine,
                last_dirty.page_index,
                last_dirty.rect,
                144.0,
                &mut pixmap
            ),
            HlxStatus::HLX_OK
        );
        let w = hlx_pixmap_width(pixmap);
        let h = hlx_pixmap_height(pixmap);
        assert!(w > 0 && h > 0);
        let mut rgba_len = 0usize;
        let rgba_ptr = hlx_pixmap_rgba(pixmap, &mut rgba_len);
        assert_eq!(rgba_len, (w as usize) * (h as usize) * 4);
        let rgba = slice::from_raw_parts(rgba_ptr, rgba_len);
        assert!(
            rgba.as_chunks::<4>()
                .0
                .iter()
                .any(|px| px[0] < 250 || px[1] < 250 || px[2] < 250)
        );
        hlx_pixmap_free(pixmap);

        // Background drive + diagnostics check.
        let mut bg_patch: *mut HlxPatch = ptr::null_mut();
        assert_eq!(
            hlx_drive_background(engine, &mut bg_patch),
            HlxStatus::HLX_OK
        );
        hlx_patch_free(bg_patch);

        let mut diags: *mut HlxDiagnosticList = ptr::null_mut();
        assert_eq!(
            hlx_engine_diagnostics(engine, &mut diags),
            HlxStatus::HLX_OK
        );
        for i in 0..hlx_diagnostic_list_len(diags) {
            let mut view = HlxDiagnosticView {
                severity: hlx_ffi::HlxDiagnosticSeverity::HLX_DIAG_INFO,
                span_id: 0,
                has_location: false,
                file_id: 0,
                line: 0,
                col_utf8: 0,
                message: ptr::null(),
                suggestion: ptr::null(),
            };
            assert_eq!(
                hlx_diagnostic_list_get(diags, i, &mut view),
                HlxStatus::HLX_OK
            );
            assert_ne!(
                view.severity,
                hlx_ffi::HlxDiagnosticSeverity::HLX_DIAG_ERROR
            );
        }
        hlx_diagnostic_list_free(diags);

        // PDF/A-4 + PDF/UA-2 export.
        let mut exp_cfg = hlx_export_config_default();
        exp_cfg.profile = HlxExportProfile::HLX_EXPORT_PDF_A4_UA2;
        exp_cfg.title = title.as_ptr();
        exp_cfg.author = author.as_ptr();
        exp_cfg.language = lang.as_ptr();
        exp_cfg.has_creation_date = true;
        exp_cfg.creation_date = HlxPdfDate {
            year: 2026,
            month: 12,
            day: 25,
            hour: 12,
            minute: 0,
            second: 0,
            utc_offset_minutes: 0,
        };
        exp_cfg.has_mod_date = true;
        exp_cfg.mod_date = exp_cfg.creation_date;
        exp_cfg.doc_seed = [99u8; 16];

        let mut exp_buf: *mut HlxByteBuf = ptr::null_mut();
        assert_eq!(
            hlx_export_pdf(engine, &exp_cfg, &mut exp_buf),
            HlxStatus::HLX_OK
        );
        let mut exp_len = 0usize;
        let exp_ptr = hlx_byte_buf_data(exp_buf, &mut exp_len);
        let export_pdf = slice::from_raw_parts(exp_ptr, exp_len).to_vec();
        hlx_byte_buf_free(exp_buf);

        hlx_engine_free(engine);
        (stream_pdf, export_pdf)
    };

    assert_eq!(count_eof_markers(&stream_pdf), 4);
    assert_qpdf_clean(&stream_pdf, "ffi_incremental");

    assert!(export_pdf.starts_with(b"%PDF-2.0"));
    assert_eq!(count_eof_markers(&export_pdf), 1);
    assert_qpdf_clean(&export_pdf, "ffi_export_pdfa4_ua2");

    let qdf = qpdf_expand_qdf(&export_pdf, "ffi_export_pdfa4_ua2");
    assert!(qdf.contains("pdfaid:part"));
    assert!(qdf.contains("/OutputIntents"));
    assert!(qdf.contains("/MarkInfo"));
    assert!(qdf.contains("/Marked true"));
    assert!(qdf.contains("/Lang"));
    assert!(qdf.contains("/DisplayDocTitle true"));
    assert!(qdf.contains("/StructTreeRoot"));
    assert!(qdf.contains("/ParentTree"));
}

/// Runs the real worker with the document's own fonts, which the C ABI has no call to supply.
#[test]
#[ignore = "requires HLX_XETEX_BIN pointing to a checkpointable XeTeX/TeXpresso worker binary"]
fn tex_backend_embeds_the_real_fonts() {
    if std::env::var_os("HLX_XETEX_BIN").is_none() {
        eprintln!("HLX_XETEX_BIN is not set; skipping");
        return;
    }
    let path = CString::new("main.tex").unwrap();
    let source = "\\documentclass{article}\n\\begin{document}\nHello world: $\\alpha + x^2$\n\\end{document}\n";
    let mut config = hlx_engine_config_default();
    config.backend_kind = HlxBackendKind::HLX_BACKEND_CHECKPOINTED_TEX;

    // SAFETY: Every pointer passed to `hlx_*` references a valid local variable, CString, or
    // handle owned by this test function, and all handles are freed before return.
    let pdf = unsafe {
        let mut engine: *mut HlxEngine = ptr::null_mut();
        assert_eq!(hlx_engine_new(&config, &mut engine), HlxStatus::HLX_OK);
        let mut file_id = 0u32;
        assert_eq!(
            hlx_mount_file(
                engine,
                path.as_ptr(),
                source.as_ptr(),
                source.len(),
                &mut file_id
            ),
            HlxStatus::HLX_OK
        );
        let mut buf: *mut HlxByteBuf = ptr::null_mut();
        let status = hlx_open_root(engine, path.as_ptr(), &mut buf);
        let message = hlx_last_error_message();
        assert_eq!(
            status,
            HlxStatus::HLX_OK,
            "{:?}",
            (!message.is_null()).then(|| CStr::from_ptr(message))
        );
        let mut len = 0usize;
        let data = hlx_byte_buf_data(buf, &mut len);
        let pdf = slice::from_raw_parts(data, len).to_vec();
        hlx_byte_buf_free(buf);
        hlx_engine_free(engine);
        pdf
    };

    assert_qpdf_clean(&pdf, "ffi_tex_fonts");
    for font in ["LMRoman10-Regular", "CMMI10"] {
        assert!(
            pdf.windows(font.len()).any(|w| w == font.as_bytes()),
            "{font} is not in the PDF"
        );
    }
}
