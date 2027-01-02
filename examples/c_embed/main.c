#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "hotlatex.h"

#define MAX_DOC_BYTES 16384
#define MAX_PATCH_BYTES 15360

static void fail(const char *msg, HlxStatus status) {
    fprintf(stderr, "ERROR: %s (status=%d, detail=%s)\n", msg, (int)status,
            hlx_last_error_message());
    exit(1);
}

static void compute_line_col(const char *src, size_t byte_offset, uint32_t *out_line,
                             uint32_t *out_col) {
    uint32_t line = 0;
    uint32_t col = 0;
    for (size_t i = 0; i < byte_offset; i++) {
        if (src[i] == '\n') {
            line++;
            col = 0;
        } else {
            col++;
        }
    }
    *out_line = line;
    *out_col = col;
}

static bool replace_token(char *buf, size_t *len, size_t cap, const char *needle,
                          const char *replacement, size_t *out_start, size_t *out_end) {
    char *pos = strstr(buf, needle);
    if (pos == NULL) {
        return false;
    }
    size_t start = (size_t)(pos - buf);
    size_t needle_len = strlen(needle);
    size_t repl_len = strlen(replacement);
    size_t end = start + needle_len;

    if (*len - needle_len + repl_len + 1 > cap) {
        return false;
    }

    memmove(buf + start + repl_len, buf + end, *len - end + 1);
    memcpy(buf + start, replacement, repl_len);
    *len = *len - needle_len + repl_len;
    *out_start = start;
    *out_end = end;
    return true;
}

static HlxEngine *create_full_latex_engine(const HlxEngineConfig *cfg, const char *tex_dir) {
    HlxWasmTexConfig wt_cfg = hlx_wasmtex_config_default();
    /* Pass a local folder built by tools/xetex-wasm, or NULL to download files on demand. */
    wt_cfg.tex_dir = tex_dir;
    wt_cfg.use_module_cache = true;

    HlxEngine *engine = NULL;
    HlxStatus st = hlx_engine_new_wasmtex(cfg, &wt_cfg, &engine);
    if (st != HLX_OK || engine == NULL) {
        fail("hlx_engine_new_wasmtex failed", st);
    }
    return engine;
}

int main(int argc, char **argv) {
    const char *tex_dir = NULL;
    bool use_wasmtex = false;
    for (int i = 1; i < argc; i++) {
        if (strcmp(argv[i], "--wasmtex") == 0) {
            use_wasmtex = true;
        } else if (strcmp(argv[i], "--tex-dir") == 0 && i + 1 < argc) {
            use_wasmtex = true;
            tex_dir = argv[++i];
        } else {
            fprintf(stderr, "Usage: %s [--wasmtex | --tex-dir <path>]\n", argv[0]);
            return 2;
        }
    }

    /* 1. Verify NULL-safety of free helpers and error reporting. */
    hlx_engine_free(NULL);
    hlx_patch_free(NULL);
    hlx_pixmap_free(NULL);
    hlx_byte_buf_free(NULL);
    hlx_location_list_free(NULL);
    hlx_diagnostic_list_free(NULL);

    HlxStatus st = hlx_engine_new(NULL, NULL);
    if (st != HLX_ERR_NULL_PTR) {
        fail("expected HLX_ERR_NULL_PTR for NULL out_engine", st);
    }

    /* 2. Initialize engine with default configuration and deterministic seed. */
    HlxEngineConfig cfg = hlx_engine_config_default();
    cfg.has_doc_seed = true;
    for (size_t i = 0; i < 16; i++) {
        cfg.doc_seed[i] = (uint8_t)(i + 1u);
    }
    /* Keep all 3 incremental edits uncompacted so out.pdf holds 4 %%EOF markers. */
    cfg.max_revisions = 50;
    cfg.max_dead_byte_ratio = 10.0f;

    HlxEngine *engine = NULL;
    if (use_wasmtex) {
        engine = create_full_latex_engine(&cfg, tex_dir);
    } else {
        /*
         * To use full LaTeX (pdfTeX, XeTeX, LuaHBTeX in WebAssembly) instead of the built-in
         * engine, call create_full_latex_engine(&cfg, tex_dir) or set:
         *   cfg.backend_kind = HLX_BACKEND_WASM_TEX;
         * Run this example with `--wasmtex` (downloads on demand) or `--tex-dir <path>`.
         */
        st = hlx_engine_new(&cfg, &engine);
        if (st != HLX_OK || engine == NULL) {
            fail("hlx_engine_new failed", st);
        }
    }

    /* 3. Mount a 4-page LaTeX document. */
    const char *initial_doc =
        "\\documentclass[10pt]{article}\n"
        "\\usepackage{geometry}\n"
        "\\geometry{letterpaper,margin=1in}\n"
        "\\begin{document}\n"
        "\\section{Introduction}\n"
        "Opening page of the HotLaTeX C11 embedder integration harness.\n"
        "\\newpage\n"
        "\\section{Interactive Editing}\n"
        "This paragraph contains \\underline{EDIT_MARKER_ALPHA} for live incremental updates and spatial sync.\n\n"
        "Supporting content on page two exercises sub-page dirty rectangle invalidation.\n"
        "\\newpage\n"
        "\\section{Rendering Verification}\n"
        "Page three stays unchanged during targeted edits on page two.\n"
        "\\newpage\n"
        "\\section{Archival Export}\n"
        "Page four validates balanced page trees and standards-compliant PDF/A-4 + PDF/UA-2 export.\n"
        "\\end{document}\n";

    char doc_buf[MAX_DOC_BYTES];
    size_t doc_len = strlen(initial_doc);
    if (doc_len + 1 > sizeof(doc_buf)) {
        fprintf(stderr, "ERROR: initial document exceeds buffer size\n");
        hlx_engine_free(engine);
        return 1;
    }
    memcpy(doc_buf, initial_doc, doc_len + 1);

    uint32_t file_id = 0;
    st = hlx_mount_file(engine, "main.tex", (const uint8_t *)doc_buf, doc_len, &file_id);
    if (st != HLX_OK) {
        hlx_engine_free(engine);
        fail("hlx_mount_file failed", st);
    }

    /* 4. Open root document and write Revision 0 to out.pdf. */
    HlxByteBuf *init_pdf = NULL;
    st = hlx_open_root(engine, "main.tex", &init_pdf);
    if (st != HLX_OK || init_pdf == NULL) {
        hlx_engine_free(engine);
        fail("hlx_open_root failed", st);
    }

    uint32_t page_count = hlx_engine_page_count(engine);
    if (page_count < 4) {
        fprintf(stderr, "ERROR: expected at least 4 pages, got %u\n", page_count);
        hlx_byte_buf_free(init_pdf);
        hlx_engine_free(engine);
        return 1;
    }

    size_t rev0_len = 0;
    const uint8_t *rev0_bytes = hlx_byte_buf_data(init_pdf, &rev0_len);
    if (rev0_bytes == NULL || rev0_len == 0) {
        hlx_byte_buf_free(init_pdf);
        hlx_engine_free(engine);
        fail("initial PDF buffer is empty", HLX_ERR_PDF);
    }

    FILE *out_f = fopen("out.pdf", "w+b");
    if (out_f == NULL) {
        hlx_byte_buf_free(init_pdf);
        hlx_engine_free(engine);
        fprintf(stderr, "ERROR: failed to open out.pdf for writing\n");
        return 1;
    }

    if (fwrite(rev0_bytes, 1, rev0_len, out_f) != rev0_len) {
        fclose(out_f);
        hlx_byte_buf_free(init_pdf);
        hlx_engine_free(engine);
        fprintf(stderr, "ERROR: failed to write Revision 0 to out.pdf\n");
        return 1;
    }
    uint64_t written_len = (uint64_t)rev0_len;
    hlx_byte_buf_free(init_pdf);

    st = hlx_set_viewport(engine, 0, page_count - 1);
    if (st != HLX_OK) {
        fclose(out_f);
        hlx_engine_free(engine);
        fail("hlx_set_viewport failed", st);
    }

    /* 5. Apply 3 incremental edits and append each raw patch directly at base_offset. */
    const char *from_tokens[3] = {"EDIT_MARKER_ALPHA", "EDIT_MARKER_BETA_1", "EDIT_MARKER_GAMMA_2"};
    const char *to_tokens[3] = {"EDIT_MARKER_BETA_1", "EDIT_MARKER_GAMMA_2", "EDIT_MARKER_FINAL_3"};
    HlxDirtyRect last_dirty = {0};
    bool have_dirty = false;
    size_t final_marker_offset = 0;

    for (size_t i = 0; i < 3; i++) {
        size_t start_byte = 0;
        size_t end_byte = 0;
        if (!replace_token(doc_buf, &doc_len, sizeof(doc_buf), from_tokens[i], to_tokens[i],
                           &start_byte, &end_byte)) {
            fclose(out_f);
            hlx_engine_free(engine);
            fprintf(stderr, "ERROR: failed to locate token %s\n", from_tokens[i]);
            return 1;
        }
        final_marker_offset = start_byte;

        HlxPatch *patch = NULL;
        st = hlx_apply_edit(engine, file_id, start_byte, end_byte, to_tokens[i],
                            strlen(to_tokens[i]), &patch);
        if (st != HLX_OK || patch == NULL) {
            fclose(out_f);
            hlx_engine_free(engine);
            fail("hlx_apply_edit failed or returned NULL patch", st);
        }

        uint64_t rev = hlx_patch_revision(patch);
        uint64_t base_offset = hlx_patch_base_offset(patch);
        size_t patch_len = 0;
        const uint8_t *patch_bytes = hlx_patch_bytes(patch, &patch_len);

        if (rev != (uint64_t)(i + 1)) {
            fprintf(stderr, "ERROR: expected revision %zu, got %llu\n", i + 1,
                    (unsigned long long)rev);
            hlx_patch_free(patch);
            fclose(out_f);
            hlx_engine_free(engine);
            return 1;
        }
        if (base_offset != written_len) {
            fprintf(stderr, "ERROR: base_offset mismatch (got %llu, expected %llu)\n",
                    (unsigned long long)base_offset, (unsigned long long)written_len);
            hlx_patch_free(patch);
            fclose(out_f);
            hlx_engine_free(engine);
            return 1;
        }
        if (patch_bytes == NULL || patch_len == 0 || patch_len >= MAX_PATCH_BYTES) {
            fprintf(stderr, "ERROR: unexpected patch size %zu bytes\n", patch_len);
            hlx_patch_free(patch);
            fclose(out_f);
            hlx_engine_free(engine);
            return 1;
        }

        if (fseek(out_f, (long)base_offset, SEEK_SET) != 0 ||
            fwrite(patch_bytes, 1, patch_len, out_f) != patch_len) {
            hlx_patch_free(patch);
            fclose(out_f);
            hlx_engine_free(engine);
            fprintf(stderr, "ERROR: failed to append patch %zu to out.pdf\n", i + 1);
            return 1;
        }
        written_len += (uint64_t)patch_len;

        size_t dirty_count = hlx_patch_dirty_rect_count(patch);
        if (dirty_count == 0) {
            fprintf(stderr, "ERROR: expected at least one dirty rect for edit %zu\n", i + 1);
            hlx_patch_free(patch);
            fclose(out_f);
            hlx_engine_free(engine);
            return 1;
        }
        st = hlx_patch_dirty_rect_get(patch, 0, &last_dirty);
        if (st != HLX_OK) {
            hlx_patch_free(patch);
            fclose(out_f);
            hlx_engine_free(engine);
            fail("hlx_patch_dirty_rect_get failed", st);
        }
        have_dirty = true;
        printf("patch rev=%llu base_offset=%llu bytes=%zu dirty_rects=%zu page=%u\n",
               (unsigned long long)rev, (unsigned long long)base_offset, patch_len, dirty_count,
               last_dirty.page_index);
        hlx_patch_free(patch);
    }

    if (fclose(out_f) != 0) {
        hlx_engine_free(engine);
        fprintf(stderr, "ERROR: failed to close out.pdf\n");
        return 1;
    }

    if (!have_dirty) {
        hlx_engine_free(engine);
        fail("no dirty rect captured from edits", HLX_ERR_COMPILE);
    }

    /* 6. Live bidirectional spatial sync round-trip on the edited marker. */
    uint32_t marker_line = 0;
    uint32_t marker_col = 0;
    compute_line_col(doc_buf, final_marker_offset, &marker_line, &marker_col);

    HlxLocationList *locs = NULL;
    st = hlx_forward_sync(engine, file_id, marker_line, marker_col, &locs);
    if (st != HLX_OK || locs == NULL) {
        hlx_engine_free(engine);
        fail("hlx_forward_sync failed", st);
    }
    size_t loc_count = hlx_location_list_len(locs);
    if (loc_count == 0) {
        hlx_location_list_free(locs);
        hlx_engine_free(engine);
        fail("hlx_forward_sync returned 0 locations", HLX_ERR_COMPILE);
    }

    HlxPdfLocation loc = {0};
    st = hlx_location_list_get(locs, 0, &loc);
    if (st != HLX_OK || loc.rect.width <= 0.0 || loc.rect.height <= 0.0) {
        hlx_location_list_free(locs);
        hlx_engine_free(engine);
        fail("invalid forward sync bounding box", st);
    }
    hlx_location_list_free(locs);

    double cx = loc.rect.x + loc.rect.width * 0.5;
    double cy = loc.rect.y + loc.rect.height * 0.5;
    HlxSourceHit hit = {0};
    bool found = false;
    st = hlx_backward_sync(engine, loc.page_index, cx, cy, 12.0, &hit, &found);
    if (st != HLX_OK || !found) {
        hlx_engine_free(engine);
        fail("hlx_backward_sync failed to hit forward-synced location", st);
    }
    if (hit.file_id != file_id || hit.line != marker_line) {
        fprintf(stderr, "ERROR: backward sync mismatch (got file=%u line=%u, expected file=%u line=%u)\n",
                hit.file_id, hit.line, file_id, marker_line);
        hlx_engine_free(engine);
        return 1;
    }
    printf("sync ok: src(%u:%u) -> pdf(page=%u, x=%.1f, y=%.1f, w=%.1f, h=%.1f) -> src(%u:%u)\n",
           marker_line, marker_col, loc.page_index, loc.rect.x, loc.rect.y, loc.rect.width,
           loc.rect.height, hit.line, hit.col_utf8);

    /* 7. Incremental dirty-region rasterization. */
    HlxPixmap *pixmap = NULL;
    st = hlx_render_region(engine, last_dirty.page_index, last_dirty.rect, 144.0f, &pixmap);
    if (st != HLX_OK || pixmap == NULL) {
        hlx_engine_free(engine);
        fail("hlx_render_region failed", st);
    }

    uint32_t pw = hlx_pixmap_width(pixmap);
    uint32_t ph = hlx_pixmap_height(pixmap);
    size_t rgba_len = 0;
    const uint8_t *rgba = hlx_pixmap_rgba(pixmap, &rgba_len);
    size_t expected_len = (size_t)pw * (size_t)ph * 4u;
    if (pw == 0 || ph == 0 || rgba == NULL || rgba_len != expected_len) {
        fprintf(stderr, "ERROR: invalid pixmap %ux%u (len=%zu expected=%zu)\n", pw, ph, rgba_len,
                expected_len);
        hlx_pixmap_free(pixmap);
        hlx_engine_free(engine);
        return 1;
    }

    bool has_ink = false;
    for (size_t i = 0; i + 3 < rgba_len; i += 4) {
        if (rgba[i] < 250 || rgba[i + 1] < 250 || rgba[i + 2] < 250) {
            has_ink = true;
            break;
        }
    }
    if (!has_ink) {
        hlx_pixmap_free(pixmap);
        hlx_engine_free(engine);
        fail("rendered dirty region contains no visible ink pixels", HLX_ERR_RENDER);
    }
    printf("render ok: page=%u pixmap=%ux%u (%zu bytes RGBA)\n", last_dirty.page_index, pw, ph,
           rgba_len);
    hlx_pixmap_free(pixmap);

    /* 8. Drive background convergence & check diagnostics. */
    HlxPatch *bg_patch = NULL;
    st = hlx_drive_background(engine, &bg_patch);
    if (st != HLX_OK) {
        hlx_engine_free(engine);
        fail("hlx_drive_background failed", st);
    }
    hlx_patch_free(bg_patch);

    HlxDiagnosticList *diags = NULL;
    st = hlx_engine_diagnostics(engine, &diags);
    if (st != HLX_OK || diags == NULL) {
        hlx_engine_free(engine);
        fail("hlx_engine_diagnostics failed", st);
    }
    size_t diag_count = hlx_diagnostic_list_len(diags);
    for (size_t i = 0; i < diag_count; i++) {
        HlxDiagnosticView view = {0};
        st = hlx_diagnostic_list_get(diags, i, &view);
        if (st != HLX_OK) {
            hlx_diagnostic_list_free(diags);
            hlx_engine_free(engine);
            fail("hlx_diagnostic_list_get failed", st);
        }
        if (view.severity == HLX_DIAG_ERROR) {
            fprintf(stderr, "ERROR: unexpected compiler error diagnostic: %s\n", view.message);
            hlx_diagnostic_list_free(diags);
            hlx_engine_free(engine);
            return 1;
        }
    }
    hlx_diagnostic_list_free(diags);

    /* 9. Export dual-conformance PDF/A-4 + PDF/UA-2 document to export.pdf. */
    HlxExportConfig export_cfg = hlx_export_config_default();
    export_cfg.profile = HLX_EXPORT_PDF_A4_UA2;
    export_cfg.title = "HotLaTeX C11 Embedder Demo";
    export_cfg.author = "HotLaTeX SDK";
    export_cfg.subject = "End-to-end C ABI verification";
    export_cfg.language = "en-US";
    export_cfg.creator = "hotlatex-c-embed";
    export_cfg.has_creation_date = true;
    export_cfg.creation_date = (HlxPdfDate){
        .year = 2026,
        .month = 12,
        .day = 25,
        .hour = 12,
        .minute = 0,
        .second = 0,
        .utc_offset_minutes = 0,
    };
    export_cfg.has_mod_date = true;
    export_cfg.mod_date = export_cfg.creation_date;
    for (size_t i = 0; i < 16; i++) {
        export_cfg.doc_seed[i] = (uint8_t)(0xA0u + i);
    }

    HlxByteBuf *export_buf = NULL;
    st = hlx_export_pdf(engine, &export_cfg, &export_buf);
    if (st != HLX_OK || export_buf == NULL) {
        hlx_engine_free(engine);
        fail("hlx_export_pdf failed", st);
    }

    size_t export_len = 0;
    const uint8_t *export_bytes = hlx_byte_buf_data(export_buf, &export_len);
    FILE *exp_f = fopen("export.pdf", "wb");
    if (exp_f == NULL || export_bytes == NULL || export_len == 0 ||
        fwrite(export_bytes, 1, export_len, exp_f) != export_len) {
        if (exp_f != NULL) {
            fclose(exp_f);
        }
        hlx_byte_buf_free(export_buf);
        hlx_engine_free(engine);
        fprintf(stderr, "ERROR: failed to write export.pdf\n");
        return 1;
    }
    if (fclose(exp_f) != 0) {
        hlx_byte_buf_free(export_buf);
        hlx_engine_free(engine);
        fprintf(stderr, "ERROR: failed to close export.pdf\n");
        return 1;
    }
    printf("export ok: export.pdf (%zu bytes, PDF/A-4 + PDF/UA-2)\n", export_len);

    hlx_byte_buf_free(export_buf);
    hlx_engine_free(engine);

    printf("hotlatex c_embed finished successfully (out.pdf=%llu bytes, pages=%u)\n",
           (unsigned long long)written_len, page_count);
    return 0;
}
