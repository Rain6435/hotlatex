# T11: Incremental Tile & Page PDF Rasterizer (`hlx-render`)

- **Milestone:** M4 — Orchestrator, Incremental Renderer & Embeddable C FFI SDK
- **Crate(s):** `hlx-render`
- **Depends On:** T04, T06
- **Labels:** `milestone:4`, `crate:hlx-render`, `rendering`, `performance`

---

## 1. Objective & Architectural Role

Implement **`hlx-render`**, a pure-Rust, WASM-compatible **incremental PDF & tile rasterizer** powered by **`hayro` (`hayro` + `hayro-syntax` + `hayro-interpret`)**.

Rather than re-rendering an entire PDF document or even an entire 4K page bitmap when one word changes, `hlx-render` maintains a **per-page tile cache** (e.g., `256 × 256 px` or `512 × 512 px` RGBA8 tiles) and re-rasterizes **only tiles intersecting the `DirtyRect`s** computed by `hlx-spatial`, giving smooth, flicker-free 60+ FPS live previews.

---

## 2. Detailed Functional Specification

### 2.1 Tile Cache Architecture (`TiledPageSurface`)
- Partition each rendered page at a given `(scale_dpi, rotation)` into a uniform grid of RGBA8 tiles (default `tile_size_px = 256`, configurable).
- Store tiles in a bounded LRU `TileCache` (configurable memory budget, e.g., default `128 MiB`) keyed by `TileKey { page_index: u32, zoom_bucket: u16, tile_x: u16, tile_y: u16 }`.
- Track `page_revision: HashMap<u32, u64>` so unchanged pages never invalidate their cached tiles when another page receives an incremental PDF revision!

### 2.2 Incremental PDF Reloading (`IncrementalPdfRenderer`)
1. **Load / Update from `IncrementalPdfSession`:**
   - `load_pdf(&mut self, pdf_bytes: Arc<[u8]>) -> Result<(), RenderError>`: Parses the PDF via `hayro-syntax` (which supports `/Prev` incremental update chains and `/Type /XRef` streams).
   - `apply_invalidation(&mut self, pdf_bytes: Arc<[u8]>, dirty_pages: &[(u32, Vec<Rect>)]) -> Result<Vec<TileKey>, RenderError>`:
     - Updates the underlying `hayro::Pdf` handle.
     - **Does NOT flush the entire tile cache!**
     - For each `(page_index, dirty_rects)`: converts each `Rect` (in `pt`) to pixel coordinates at the active zoom level, computes the exact intersecting `TileKey`s, and marks **only those tiles** stale.
     - Returns the list of invalidated `TileKey`s so the host viewer knows exactly which screen tiles to re-composite.
2. **Tile & Page Rendering API:**
   - `render_tile(&mut self, key: TileKey) -> Result<Arc<RgbaTile>, RenderError>`:
     - On cache hit (fresh tile): returns cached `Arc<RgbaTile>` in $O(1)$.
     - On cache miss / stale tile: configures a clipped `hayro::RenderSettings` viewport transform matching the tile's exact pixel rect, rasterizes only that clipped region into a `256 × 256 × 4` RGBA8 buffer, stores it in the LRU cache, and returns it.
   - `render_page_region(&mut self, page_index: u32, clip_rect_pt: Rect, dpi: f32) -> Result<RgbaPixmap, RenderError>`:
     - Convenience API for viewers that composite arbitrary dirty rects directly onto a GPU texture or HTML5 Canvas (`putImageData`) without fixed tiles.

### 2.3 Visual Overlay Helpers (Optional Pure-Data Layer)
- Provide helper `highlight_rects_to_pixels(rects: &[Rect], dpi: f32) -> Vec<PixelRect>` so host viewers can draw forward-sync cursor highlights and search match overlays aligned cleanly to rendered tiles without pixel-rounding drift.

---

## 3. Edge Cases & Constraints
- **HiDPI / Fractional Scaling:** Handle fractional device pixel ratios (e.g., `1.25x`, `1.5x`, `2.0x`, `3.0x`) cleanly without hairline seams between adjacent tiles (align clip rects to integer pixel boundaries and apply matching subpixel translation).
- **Zoom Changes:** Changing zoom bucket invalidates tiles for the old zoom bucket (or lets LRU evict them) while keeping the latest parsed PDF handle intact.
- **Page Count Shrinkage:** When pages are removed from the document, evict all cached tiles with `page_index >= new_page_count`.
- **Memory Safety & Licensing:** Pure Rust (`#![forbid(unsafe_code)]`), permissive MIT/Apache-2.0 (`hayro`)—no AGPL dependencies, compiles cleanly to `wasm32-unknown-unknown`.

---

## 4. Non-Goals / Out of Scope
- Do **not** create OS windows, OpenGL/Vulkan/wgpu swapchains, or GUI event loops—`hlx-render` outputs CPU RGBA8 pixel buffers (`RgbaTile` / `RgbaPixmap`) that any host UI (Metal, Vulkan, Skia, WebGPU, Canvas2D, SDL) can upload directly.

---

## 5. Acceptance Criteria & Verification
1. **Partial tile invalidation test:** Render a full 1-page PDF at 150 DPI into `256 × 256` tiles (e.g., ~25 tiles). Apply an incremental PDF update modifying 1 line of text with a small `DirtyRect`. Assert `apply_invalidation` invalidates **$\le 20\%$ of tiles** (and 0 tiles on all other pages).
2. **Visual equivalence test:** Compare a full-page rasterization against stitching all tiles after an incremental partial-tile update; assert **100% pixel-exact equivalence** (zero seams or clipping artifacts).
3. **LRU memory bound test:** Set `TileCache` budget to `2 MiB`, render 20 pages at 150 DPI; assert cache memory never exceeds `2 MiB` + 1 tile.
4. **WASM compilation check:** `cargo check -p hlx-render --target wasm32-unknown-unknown` exits `0`.
5. `cargo test -p hlx-render` passes with zero warnings.
