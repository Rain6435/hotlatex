# T12: Embeddable C ABI SDK (`hlx-ffi`), C Harness & End-to-End Benchmarks

- **Milestone:** M4 — Orchestrator, Incremental Renderer & Embeddable C FFI SDK
- **Crate(s):** `hlx-ffi`, `examples/c_embed`, `benches/`
- **Depends On:** T07, T10, T11
- **Labels:** `milestone:4`, `crate:hlx-ffi`, `c-abi`, `benchmarks`, `priority:critical`

---

## 1. Objective & Architectural Role

Package the entire `hotlatex` (`hlx`) engine as a **production-ready embeddable C/Rust SDK** with:
1. A stable, panic-safe, opaque-handle **C ABI (`libhlx_ffi.so` / `.dylib` / `.a`)** and auto-generated **`include/hotlatex.h`** via `cbindgen`.
2. A standalone **C integration harness (`examples/c_embed/main.c`)** proving that a pure C application can embed the framework, stream LaTeX edits, receive incremental PDF patches, query live bidirectional locations, render dirty tiles, and export a compliant PDF/A-4 + PDF/UA-2 file.
3. A comprehensive **Criterion benchmark suite** validating all end-to-end latency and patch-size budgets.

---

## 2. Detailed Functional Specification

### 2.1 C ABI Design Rules (`hlx-ffi`)
1. **Panic Safety:** Wrap every `extern "C"` entrypoint in `std::panic::catch_unwind`; **never** unwind across FFI boundaries. On internal panic, set thread-local last error and return `HLX_ERR_INTERNAL_PANIC`.
2. **Null & Pointer Safety:** Validate all pointer arguments for null; document ownership and lifetime explicitly in every function doc comment (which `cbindgen` emits into `include/hotlatex.h`).
3. **Error Model:**
   - `HlxStatus` enum (`HLX_OK = 0`, `HLX_ERR_NULL_PTR`, `HLX_ERR_INVALID_UTF8`, `HLX_ERR_VFS`, `HLX_ERR_COMPILE`, `HLX_ERR_PDF`, `HLX_ERR_COMPLIANCE`, `HLX_ERR_RENDER`, `HLX_ERR_INTERNAL_PANIC`).
   - `const char* hlx_last_error_message(void)` returning a null-terminated thread-local diagnostic string.

### 2.2 Required C API Surface (`include/hotlatex.h`)
- **Opaque Handles:** `HlxEngine`, `HlxPatch`, `HlxPixmap`, `HlxByteBuf`, `HlxLocationList`, `HlxDiagnosticList`.
- **Lifecycle:**
  - `HlxStatus hlx_engine_new(const HlxEngineConfig* config, HlxEngine** out_engine)`
  - `void hlx_engine_free(HlxEngine* engine)`
- **VFS & Editing:**
  - `HlxStatus hlx_mount_file(HlxEngine* engine, const char* path, const uint8_t* data, size_t len, uint32_t* out_file_id)`
  - `HlxStatus hlx_open_root(HlxEngine* engine, const char* root_path, HlxByteBuf** out_initial_pdf)`
  - `HlxStatus hlx_set_viewport(HlxEngine* engine, uint32_t start_page, uint32_t end_page)`
  - `HlxStatus hlx_apply_edit(HlxEngine* engine, uint32_t file_id, size_t start_byte, size_t end_byte, const char* replacement, size_t replacement_len, HlxPatch** out_patch)`
  - `HlxStatus hlx_drive_background(HlxEngine* engine, HlxPatch** out_patch)`
- **Patch & Buffer Inspection:**
  - `uint64_t hlx_patch_revision(const HlxPatch* patch)`
  - `uint64_t hlx_patch_base_offset(const HlxPatch* patch)`
  - `const uint8_t* hlx_patch_bytes(const HlxPatch* patch, size_t* out_len)`
  - `size_t hlx_patch_dirty_rect_count(const HlxPatch* patch)`
  - `HlxStatus hlx_patch_dirty_rect_get(const HlxPatch* patch, size_t index, HlxDirtyRect* out_rect)`
  - `void hlx_patch_free(HlxPatch* patch)` / `void hlx_byte_buf_free(HlxByteBuf* buf)`
- **Live Spatial Sync:**
  - `HlxStatus hlx_forward_sync(const HlxEngine* engine, uint32_t file_id, uint32_t line, uint32_t col, HlxLocationList** out_locs)`
  - `HlxStatus hlx_backward_sync(const HlxEngine* engine, uint32_t page_index, double x_pt, double y_pt, double radius_pt, HlxSourceHit* out_hit, bool* out_found)`
  - `void hlx_location_list_free(HlxLocationList* list)`
- **Incremental Rendering:**
  - `HlxStatus hlx_render_region(HlxEngine* engine, uint32_t page_index, HlxRect rect_pt, float dpi, HlxPixmap** out_pixmap)`
  - `void hlx_pixmap_free(HlxPixmap* pixmap)`
- **Compacted / Standards-Compliant Export:**
  - `HlxStatus hlx_export_pdf(const HlxEngine* engine, const HlxExportConfig* config, HlxByteBuf** out_pdf)`

### 2.3 Header Generation (`build.rs` + `cbindgen.toml`)
- Configure `cbindgen` in `crates/hlx-ffi/build.rs` (or a checked-in `cbindgen.toml` + CI drift check) so `include/hotlatex.h` is always valid C11 (and `extern "C"` guarded for C++).

### 2.4 C Embedder Example (`examples/c_embed/main.c`)
Write a clean C11 program compiled with `cc -Wall -Wextra -Werror` linking `libhlx_ffi` that:
1. Initializes `HlxEngine`, mounts a multi-page LaTeX document, and writes Revision 0 to `out.pdf`.
2. Applies 3 incremental edits, appending each `HlxPatch`'s raw bytes directly to `out.pdf` at `base_offset` (proving true zero-rewrite streaming!).
3. Runs `hlx_forward_sync` and `hlx_backward_sync` on the edited text and asserts non-empty, round-tripping coordinates.
4. Renders the dirty region via `hlx_render_region` and asserts non-empty RGBA pixels.
5. Calls `hlx_export_pdf` with `HLX_EXPORT_PDF_A4_UA2` and writes `export.pdf`.
6. Frees all handles cleanly (zero leaks under AddressSanitizer / Valgrind).

### 2.5 End-to-End Benchmark Suite (`benches/hot_reload.rs`)
Implement Criterion benchmarks measuring:
1. Cold compile vs. warm keystroke hot-reload latency (50-page doc, editing page 40).
2. Incremental PDF patch byte size & generation latency (100-page doc).
3. Per-page R\*-tree rebuild & `forward_sync` / `backward_sync` latency.
4. Incremental dirty-tile rasterization vs. full-page rasterization speedup.

---

## 3. Edge Cases & Constraints
- **Memory leak zero-tolerance:** Every `hlx_*_free` must accept `NULL` as a safe no-op (standard C convention).
- **ABI stability:** All `#[repr(C)]` structs must use fixed-width integer types (`uint32_t`, `uint64_t`, `size_t`) and explicit field layouts.
- **CI Integration:** Update `.github/workflows/ci.yml` to compile and execute `examples/c_embed/main.c`, run `qpdf --check` on both `out.pdf` (incrementally appended from C!) and `export.pdf`, and verify `include/hotlatex.h` matches `cbindgen` output.

---

## 4. Non-Goals / Out of Scope
- Do **not** write language bindings for Python/Node/Swift yet (those can be layered trivially on top of `include/hotlatex.h` in future milestones).

---

## 5. Acceptance Criteria & Verification
1. `cargo build --workspace --release` produces `libhlx_ffi` (`cdylib` + `staticlib`) and valid `include/hotlatex.h`.
2. `cc -std=c11 -Wall -Wextra -Werror examples/c_embed/main.c -I include -L target/debug -lhlx_ffi` compiles and runs with exit code `0`.
3. `qpdf --check out.pdf` (the C-appended incremental PDF) and `qpdf --check export.pdf` (the compacted PDF/A-4 + PDF/UA-2 export) both exit `0` with zero warnings.
4. `cargo bench --no-run` compiles all Criterion benchmarks cleanly, and a benchmark run confirms:
   - Warm 50-page hot-reload (parse + layout + spatial + incremental PDF patch): **< 25 ms**
   - Incremental PDF patch size for single-paragraph edit: **< 15 KB**.
5. Full workspace CI (`fmt`, `clippy`, `test`, `wasm32`, `c_embed`, `qpdf`) passes green.
