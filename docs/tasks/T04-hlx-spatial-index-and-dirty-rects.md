# T04: Per-Page Spatial Location Index & Dirty-Rect Engine (`hlx-spatial`)

- **Milestone:** M1 — Core Infrastructure, Scene IR & Spatial Index
- **Crate(s):** `hlx-spatial`
- **Depends On:** T03
- **Labels:** `milestone:1`, `crate:hlx-spatial`, `performance`

---

## 1. Objective & Architectural Role

Build the **real-time bidirectional location engine** that maps LaTeX source positions to exact PDF coordinates (and vice versa) and computes sub-page **dirty rectangles (`DirtyRect`)** for incremental repainting.

Unlike traditional SyncTeX (which writes and re-parses a monolithic `.synctex.gz` file after a complete compile), `hlx-spatial` builds an **in-memory per-page R\*-tree (`rstar`)** directly from `PageScene`. When page $k$ is updated, only page $k$'s spatial index is rebuilt in $<1\text{ ms}$, keeping all other pages' indexes untouched and queryable even if downstream pages are still compiling or have syntax errors.

---

## 2. Detailed Functional Specification

### 2.1 Per-Page Spatial Index (`PageSpatialIndex`)
For each `PageScene`, construct a `PageSpatialIndex` containing:
1. **2D R\*-Tree (`rstar::RTree<SpatialEntry>`):**
   - Each `SpatialEntry` stores `bbox: Rect`, `span: SpanId`, `item_id: ItemId`, `depth: u16` (nesting depth inside `Group`s), and `kind_priority: u8` (`GlyphRun` > `Path`/`Image` > `Group`, so clicking text inside a framed box hits the text, not the outer frame).
   - Recursively flatten `Group` items by applying cumulative `Transform2D` to child bounding boxes so every leaf visual item is indexed in page-space coordinates.
   - Skip `SpanId::DETACHED` items (e.g., synthetic page decorations) from source mapping unless explicitly tagged.
2. **Reverse Span Index (`HashMap<SpanId, SmallVec<[Rect; 2]>>` or sorted `Vec`):**
   - Maps each `SpanId` present on this page to its exact bounding box(es) on the page (a single source paragraph or formula may produce multiple `GlyphRun` rects across lines).

### 2.2 Document-Level Spatial Index (`DocumentSpatialIndex`)
Maintains `pages: Vec<PageSpatialIndex>` and a lightweight global `span_to_pages: HashMap<SpanId, SmallVec<[u32; 2]>>` index.
- **`update_page(&mut self, page_scene: &PageScene)`:**
  - Removes old `span_to_pages` entries for `page_scene.page_index`, rebuilds only that page's `PageSpatialIndex`, and inserts new `span_to_pages` mappings.
  - Must handle page count growth/shrinkage cleanly (`truncate_pages`, `insert_page`, `remove_page`).

### 2.3 Forward & Backward Location Queries
1. **Forward Sync (`forward_lookup`):**
   - Input: `(file_id: FileId, byte_offset: usize)` (or `(file_id, line, col)` resolved via `hlx-span::LineIndex` and `SpanTable`).
   - Behavior:
     - Find the exact `SpanId` enclosing `byte_offset`. If that exact `SpanId` has no visual output (e.g., a comment, whitespace, or `\label{...}`), walk up to the nearest enclosing parent `SpanId` or nearest preceding/following sibling `SpanId` in the same file that *does* appear in `span_to_pages`.
     - Return `Vec<PdfLocation>` where `PdfLocation { page_index: u32, rect: Rect, confidence: MatchConfidence }` (`Exact`, `Enclosing`, `NearestSibling`).
     - Optionally coalesce adjacent glyph rects on the same line into clean highlight bands.
2. **Backward Sync (`backward_lookup`):**
   - Input: `(page_index: u32, point: Point, search_radius_pt: f64)`.
   - Behavior:
     - Query the page's R\*-tree for all `SpatialEntry`s containing `point`.
     - If multiple entries overlap, pick the smallest-area entry with highest `kind_priority` (and deepest `depth`).
     - If `point` falls in whitespace/margin (no exact containment), perform a nearest-neighbor query within `search_radius_pt` (e.g., `18.0 pt`) and return the closest entry with `MatchConfidence::Nearest`.
     - Resolve `entry.span` via `SpanTable` + `LineIndex` to return `Option<SourceHit { span, location: SourceLocation, pdf_rect: Rect, confidence }>`.

### 2.4 Sub-Page Dirty Rectangle Computation (`compute_dirty_rects`)
- Input: `old_page: &PageScene`, `new_page: &PageScene`, `padding_pt: f64`.
- Algorithm:
  1. If `old_page.visual_hash == new_page.visual_hash`, return empty `Vec<Rect>` immediately ($O(1)$).
  2. If `old_page.size != new_page.size`, return full page rect.
  3. Otherwise, diff visual items (by `ItemId` / item content hash): collect the bounding boxes of all removed items (from `old_page`), added items (from `new_page`), and modified/moved items (both old and new `bbox`).
  4. Inflate each rect by `padding_pt` (e.g. `2.0 pt` for anti-aliasing bleed), clamp to page bounds, and merge overlapping/adjacent rects into a minimal disjoint or near-disjoint set (if total dirty area exceeds 65% of page area, collapse to a single full-page `Rect`).

---

## 3. Edge Cases & Constraints
- **Empty pages:** Queries on an empty page must return `None` / empty `Vec` without error.
- **Degenerate rects:** Zero-width or zero-height rects (e.g., horizontal/vertical rules with 0 stroke) must be safely handled (expanded by stroke half-width or epsilon when indexed in `rstar`).
- **Performance budget:**
  - Single-page index rebuild (2,000 glyph runs): **< 1.0 ms**.
  - `forward_lookup` & `backward_lookup`: **< 50 µs**.
- **Zero `unsafe` & WASM-compatible.**

---

## 4. Non-Goals / Out of Scope
- Do **not** parse `.synctex.gz` files here (SyncTeX ingestion for the legacy TeX backend happens in `T09`, which translates SyncTeX boxes into `PageScene` `SpanId`s).

---

## 5. Acceptance Criteria & Verification
1. **Round-trip accuracy test:** For 500 positioned `GlyphRun`s on a page, clicking the center of every glyph run via `backward_lookup` returns its exact `SpanId`, and `forward_lookup` on that `SpanId` returns the exact `Rect`.
2. **Whitespace fallback test:** Clicking in the margin/between lines within `search_radius_pt` returns the nearest line with `MatchConfidence::Nearest`; clicking outside radius returns `None`.
3. **Dirty-rect precision test:** Editing 1 word on line 12 of a 40-line page produces a `DirtyRect` covering only line 12 (area < 10% of page), not the full page.
4. **Performance benchmark:** Verify `< 1 ms` rebuild on a 2,000-item synthetic page in release mode.
5. `cargo test -p hlx-spatial` passes with zero warnings.
