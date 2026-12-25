# T03: Per-Page Scene Intermediate Representation & Diff Engine (`hlx-scene`)

- **Milestone:** M1 — Core Infrastructure, Scene IR & Spatial Index
- **Crate(s):** `hlx-scene`
- **Depends On:** T02
- **Labels:** `milestone:1`, `crate:hlx-scene`, `architecture`

---

## 1. Objective & Architectural Role

Define the **universal per-page Scene Graph IR (`PageScene`)** and **Page Diff Engine (`PageDiff`)** that decouples every LaTeX/TeX compiler backend (`hlx-backend`, `hlx-backend-tex`) from every consumer (`hlx-spatial`, `hlx-pdf-inc`, `hlx-render`).

Instead of compilers emitting monolithic PDFs directly, every backend emits `PageScene`s. `hlx-scene` deterministically hashes each page and its visual items so downstream PDF patching and rendering touch **only pages and regions whose visual output actually changed**.

---

## 2. Detailed Functional Specification

### 2.1 Coordinate System & Units
- Standardize strictly on **PDF User Space points (`pt`, 1/72 inch)** using `f32` or `f64` (recommend `f64` internally for layout precision, quantized/rounded deterministically before hashing so `-0.0` vs `+0.0` or `1e-12` jitter never causes spurious diffs).
- **Origin convention:** Define explicitly and document in crate root: **Top-left origin `(0, 0)` with `+x` right and `+y` down** inside `PageScene` (matching layout engines, screen renderers, and SyncTeX), with a single canonical conversion helper `to_pdf_coords(page_height_pt)` to PDF's bottom-left Y-up space in `hlx-pdf-inc`.
- Core geometric primitives: `Point { x, y }`, `Size { width, height }`, `Rect { x, y, width, height }` (with `union`, `intersects`, `contains`, `inflate`), `Transform2D` (6-element affine matrix `[a, b, c, d, e, f]`), `Color` (sRGB `Rgba8` / `Cmyk` / `Gray` for PDF/A compatibility).

### 2.2 Resource Handles
- `FontId(u32)`: Stable handle referencing a font face registered in a `ResourceRegistry` (metadata: family name, postscript name, style/weight, font binary bytes hash, units-per-em).
- `ImageId(u32)`: Stable handle referencing an embedded raster/vector image (PNG, JPEG, SVG, or embedded PDF Form XObject) with intrinsic pixel/point dimensions and `ContentHash`.

### 2.3 `PageScene` & `SceneItem` Primitives
Each `PageScene` represents one complete typeset page:
- `page_index: u32` (0-based)
- `size: Size` (MediaBox dimensions in `pt`, e.g., US Letter `612 × 792` or A4 `595.28 × 841.89`)
- `content_hash: SceneHash` (128-bit or 256-bit BLAKE3 hash computed canonically over `size` + all `items`)
- `items: Vec<SceneItem>` in deterministic paint order (back-to-front).

Every `SceneItem` wraps a `SceneKind` plus mandatory metadata:
- `id: ItemId` (stable hash-derived or structural ID for fine-grained item diffing)
- `bbox: Rect` (tight axis-aligned bounding box in page coordinates)
- `span: SpanId` (from `hlx-span`; links the visual element back to exact LaTeX source!)
- `struct_tag: Option<StructTag>` (optional semantic role for PDF/UA-2 Tagged PDF: `Heading(u8)`, `Paragraph`, `Formula { alt_latex: String }`, `Figure { alt_text: String }`, `Table`, `List`, `ListItem`, `Artifact` for headers/footers/page numbers)

Supported `SceneKind` variants:
1. **`GlyphRun`**:
   - `font: FontId`, `font_size_pt: f32`, `color: Color`, `origin: Point` (baseline origin)
   - `glyphs: Vec<PositionedGlyph>` where each glyph carries `glyph_id: u32`, `x_advance: f32`, `x_offset: f32`, `y_offset: f32`, and `unicode_cluster: String` (or compact range into run's `text: String` so `/ToUnicode` CMap and text selection are lossless!).
2. **`Path`**:
   - Vector path commands (`MoveTo`, `LineTo`, `CubicTo`, `Close`), optional `FillStyle` (color, fill rule: non-zero / even-odd), optional `StrokeStyle` (color, width, line cap, line join, dash array). Covers rules, fraction bars, underlines, borders, and TikZ vector drawings.
3. **`Image`**:
   - `image_id: ImageId`, `dest_rect: Rect`, `transform: Transform2D`.
4. **`LinkAnnotation`**:
   - `rect: Rect`, `target: LinkTarget` (`InternalPage { page, y_pt }`, `NamedDest(String)`, `ExternalUri(String)`).
5. **`Group`** (for affine transforms, clip paths, and opacity layers needed by TikZ/graphics):
   - `transform: Transform2D`, `clip: Option<Vec<PathCmd>>`, `opacity: f32`, `children: Vec<SceneItem>`.

### 2.4 Canonical Hashing & `DocumentScene` Diff Engine
1. **Canonical Hashing:**
   - Implement `compute_page_hash(&PageScene) -> SceneHash` that hashes normalized floating-point values (e.g., canonicalizing `-0.0` to `0.0` and rounding to `1e-4 pt` precision), `FontId`/`ImageId` content hashes, and all visual payloads.
   - **Important:** Metadata that does not affect visual appearance vs. metadata that affects accessibility/links must be clearly separated: provide both `visual_hash` (for pixel rendering) and `pdf_hash` (includes links + `StructTag`s for PDF patching).
2. **`DocumentDiff` Computation:**
   - Given `old_doc: &DocumentScene` and `new_doc: &DocumentScene`, compute `DocumentDiff`:
     - `unchanged_pages: Vec<u32>`
     - `modified_pages: Vec<PageModification>` (contains `page_index`, `visual_changed: bool`, `pdf_changed: bool`, `added_items`, `removed_items`, `moved_items`)
     - `inserted_pages: Vec<u32>`
     - `removed_pages: Vec<u32>`
     - `new_fonts: Vec<FontId>` and `new_images: Vec<ImageId>` (resources not present in `old_doc`).

---

## 3. Edge Cases & Constraints
- **Floating-point determinism:** Hashing raw `f32`/`f64` bits directly causes false cache misses on `-0.0` vs `+0.0` or `NaN`. Reject `NaN`/`Infinite` coordinates via validation (`SceneError::InvalidGeometry`) and canonicalize `-0.0` before hashing.
- **Nested `Group` bounding boxes:** `Group` `bbox` must accurately enclose the transformed `bbox` of all its children (clipped by `clip` if present).
- **Zero `unsafe` & WASM-compatible:** `#![forbid(unsafe_code)]`, serde-serializable for snapshot tests and IPC debugging.

---

## 4. Non-Goals / Out of Scope
- Do **not** generate PDF bytes or rasterize pixels here.
- Do **not** build R\*-trees here (that is `T04`).

---

## 5. Acceptance Criteria & Verification
1. **Hash stability test:** Identical `PageScene`s with `-0.0` vs `+0.0` coordinates produce identical `visual_hash` and `pdf_hash`.
2. **Diff precision test:** In a 50-page `DocumentScene`, modify one `GlyphRun` on page 25. Assert `DocumentDiff` reports 49 `unchanged_pages`, 1 `modified_pages` (page 25), and 0 `inserted_pages`/`removed_pages`.
3. **Structural shift test:** Insert a new page at index 10 in a 20-page document; assert `DocumentDiff` accurately identifies the insertion and minimal diff set.
4. **Serde round-trip test:** Serialize and deserialize complex `PageScene`s containing `GlyphRun`, `Path`, `Image`, `LinkAnnotation`, `Group`, and `StructTag`s with zero data loss.
5. `cargo test -p hlx-scene` passes with zero warnings.
