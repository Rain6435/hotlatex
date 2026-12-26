# T14: WebAssembly Bindings Crate (`hlx-wasm` via `wasm-bindgen`)

- **Milestone:** M5 — Interactive Web/WASM Hot-Reload Editor & SDK Packaging
- **Crate(s):** `crates/hlx-wasm`, root `Cargo.toml`, `.github/workflows/ci.yml`
- **Depends On:** T13
- **Labels:** `milestone:5`, `wasm`, `crate:hlx-wasm`, `priority:critical`

---

## 1. Objective & Architectural Role

Create **`crates/hlx-wasm`**, the official WebAssembly + TypeScript SDK wrapping `hlx-engine` and `hlx-render` via `wasm-bindgen`. It exposes the complete hot-reloading LaTeX-to-PDF pipeline—incremental editing, ISO 32000-2 §7.5.6 delta PDF patches, live bidirectional spatial sync, dirty-rect RGBA pixel rendering, and PDF/A-4 + PDF/UA-2 export—directly to browser Web Workers with ergonomic TypeScript types.

---

## 2. Detailed Functional Specification

### 2.1 Crate Configuration (`crates/hlx-wasm`)
- Add `crates/hlx-wasm` to workspace `members` in root `Cargo.toml` with `crate-type = ["cdylib", "rlib"]`.
- Enforce `#![forbid(unsafe_code)]`, `[lints] workspace = true`, and zero `.unwrap()`/`.expect()` in library code.
- Dependencies: `hlx-engine` (`default-features = false`), `hlx-render`, `hlx-pdf-inc`, `hlx-scene`, `hlx-spatial`, `hlx-vfs`, `wasm-bindgen`, `js-sys`, `serde`, `serde-wasm-bindgen`.
- Ensure `crates/hlx-wasm` compiles cleanly on both `wasm32-unknown-unknown` AND native host (`cargo check --workspace` / `cargo test --workspace`) so workspace CI never breaks!

### 2.2 Public JS/TS API Surface (`WasmHotLatexEngine`)
Export `#[wasm_bindgen] pub struct WasmHotLatexEngine` holding `HotLatexEngine` + `IncrementalPdfRenderer` (initialized lazily or on `open_root`):

1. **Lifecycle & Configuration:**
   - `#[wasm_bindgen(constructor)] pub fn new(config_js: JsValue) -> Result<WasmHotLatexEngine, JsValue>`
     - Accepts optional config object `{ pdfVersion?: "1.7" | "2.0", maxRevisions?: number, tileSizePx?: number, tileCacheBudgetMiB?: number }`.
2. **VFS & Document Open:**
   - `mount_file(&mut self, path: &str, bytes: &[u8]) -> Result<u32, JsValue>` (returns `file_id`)
   - `mount_text_file(&mut self, path: &str, text: &str) -> Result<u32, JsValue>`
   - `open_root(&mut self, root_path: &str) -> Result<JsValue, JsValue>`
     - Returns typed JS object `{ pageCount, revision: 0, pdfBytes: Uint8Array, pageSizes: Array<{ widthPt, heightPt }>, diagnostics }`.
     - Automatically loads Revision 0 into `IncrementalPdfRenderer`.
3. **Viewport & Live Incremental Editing:**
   - `set_viewport(&mut self, start_page: u32, end_page: u32)`
   - `apply_edit(&mut self, file_id: u32, start_byte: usize, end_byte: usize, replacement: &str) -> Result<JsValue, JsValue>`
     - Runs fast-path viewport compile + spatial index rebuild + ISO 32000-2 incremental PDF patch + `IncrementalPdfRenderer::apply_invalidation`.
     - Returns `{ revision, baseOffset, patchBytes: Uint8Array, dirtyRects: Array<{ pageIndex, x, y, width, height }>, invalidatedTiles, diagnostics, pageCount, latencyMs, compacted }`.
   - `drive_background(&mut self) -> Result<JsValue, JsValue>`
     - Runs background convergence (`\ref`, TOC, remaining pages) + auto-compaction if threshold reached; returns same patch payload (or `{ changed: false, converged: true }`).
4. **Live Bidirectional Spatial Sync:**
   - `forward_sync(&self, file_id: u32, line: u32, col: u32) -> Result<JsValue, JsValue>`
     - Returns `Array<{ pageIndex, x, y, width, height, confidence }>`.
   - `backward_sync(&self, page_index: u32, x_pt: f64, y_pt: f64, radius_pt: f64) -> Result<JsValue, JsValue>`
     - Returns `{ fileId, line, colUtf8, colUtf16, byteOffset, pdfRect, confidence } | null`.
5. **Incremental Dirty-Region & Tile Rendering:**
   - `render_region(&mut self, page_index: u32, x_pt: f64, y_pt: f64, width_pt: f64, height_pt: f64, dpi: f32) -> Result<JsValue, JsValue>`
     - Returns `{ width: u32, height: u32, offsetX: i32, offsetY: i32, rgba: Uint8ClampedArray }` ready for `new ImageData(rgba, width, height)` and `ctx.putImageData(img, offsetX, offsetY)`!
   - `render_page(&mut self, page_index: u32, dpi: f32) -> Result<JsValue, JsValue>`
     - Renders full page at `dpi` (used for initial paint or zoom changes).
6. **PDF Access & Compliant Export:**
   - `current_pdf_bytes(&self) -> Uint8Array` (live session PDF with all appended revisions).
   - `export_pdf(&self, profile: &str, metadata_js: JsValue) -> Result<Uint8Array, JsValue>`
     - Supports `"standard"`, `"pdf-a4"`, `"pdf-ua2"`, `"pdf-a4-ua2"`.

### 2.3 Error Serialization
- Convert all internal `EngineError` / `RenderError` / `PdfError` values into structured JS Error objects with `{ code, message, details? }` (never panic or trap WASM linear memory!).

---

## 3. Edge Cases & Constraints
- **Memory transfers:** Use `js_sys::Uint8Array::from(...)` and `js_sys::Uint8ClampedArray::from(...)` cleanly so pixel buffers and PDF patches transfer efficiently out of WASM linear memory (and can be zero-copy transferred via `postMessage(msg, [buf.buffer])` from a Web Worker in `T15`).
- **Bundle size discipline:** Configure `[profile.release]` / crate-level notes for `opt-level = "z"` or `"s"` on WASM builds without hurting native benchmark release speed.
- **Zero `unsafe`.**

---

## 4. Non-Goals / Out of Scope
- Do **not** build the HTML/CSS/TypeScript frontend UI here (that is `T15`).

---

## 5. Acceptance Criteria & Verification
1. **WASM compilation check:** `cargo check -p hlx-wasm --target wasm32-unknown-unknown` and `cargo build -p hlx-wasm --target wasm32-unknown-unknown --release` exit `0`.
2. **Native unit tests:** Write thorough Rust unit tests in `crates/hlx-wasm/tests/` exercising the shared non-JS-wrapped wrapper logic (open → 3 edits → incremental patch size < 15 KB → `forward_sync`/`backward_sync` → `render_region` non-empty RGBA → `export_pdf("pdf-a4-ua2")` passing `qpdf --check`).
3. **CI update:** Add `cargo check -p hlx-wasm --target wasm32-unknown-unknown` to `.github/workflows/ci.yml`.
4. **Full workspace checks:** `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, and `cargo test --workspace` all exit `0`.
