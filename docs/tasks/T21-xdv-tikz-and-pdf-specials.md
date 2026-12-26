# T21: Full XDV & PDF-Special (`TikZ` / `pgf` / `xcolor` / `hyperref`) Graphics Lowering (`hlx-backend-tex` — Milestone 6A)

- **Milestone:** M6 — Production LaTeX Parity (Deep Pure-Rust Engine & Real XeTeX/Tectonic Worker)
- **Crate(s):** `crates/hlx-backend-tex`, `crates/hlx-scene` (only if minor additive IR extensions are needed)
- **Depends On:** T20
- **Labels:** `milestone:6`, `track:6a`, `crate:hlx-backend-tex`, `rendering`, `compiler`

---

## 1. Objective & Architectural Role

Real-world LaTeX papers using **`TikZ` / `PGFPlots`**, **`xcolor`**, **`hyperref`**, **`beamer`**, and **`graphicx` (PDF figures)** emit rich XeTeX `xxx1..4` (`pdf:*` and `color`) specials inside `.xdv` streams. Currently, `xdv_to_scene` handles basic glyphs, rules, and simple specials.

This task upgrades `xdv_to_scene` in `crates/hlx-backend-tex` to **faithfully lower XeTeX/PGF/TikZ/xcolor/hyperref specials into `hlx-scene::PageScene`**, enabling real TikZ vector diagrams, colored Beamer slides, and embedded PDF figures to stream incrementally through `hlx-pdf-inc` and `hlx-render`!

---

## 2. Detailed Functional Specification

### 2.1 Color Stack Specials (`color push` / `color pop` / `pdf:bcolor` / `pdf:ecolor`)
- Maintain a graphics color stack during XDV page interpretation supporting:
  - `rgb r g b`, `gray g`, `cmyk c m y k`, `RGB r g b` (0–255), and standard named colors (`black`, `white`, `red`, `green`, `blue`, `cyan`, `magenta`, `yellow`, `gray`).
  - Apply active fill/stroke color to all subsequent `GlyphRun`s, `set_rule` rectangles, and `Path`s until `color pop` / `pdf:ecolor`.

### 2.2 PDF Content-Stream Literal Specials (`pdf:literal` / `pdf:code` / `pdf:bt` / `pdf:et`)
TikZ and PGFPlots emit raw PDF drawing operators inside `pdf:literal` / `pdf:code` specials (`direct`, `page`, or current-point relative):
- Implement a safe, pure-Rust PDF operator subset parser translating PGF/TikZ operators into `hlx-scene::SceneKind::Path` and `SceneKind::Group`:
  - Graphics state stack: `q` (save), `Q` (restore), `cm` (affine `Transform2D`).
  - Path construction: `m` (moveto), `l` (lineto), `c` (cubic bezier), `v`/`y` (bezier shorthands), `re` (rectangle), `h` (closepath).
  - Path styling: `w` (line width), `J` (line cap), `j` (line join), `M` (miter limit), `d` (dash array + phase), `rg`/`RG` (sRGB fill/stroke), `g`/`G` (gray), `k`/`K` (CMYK).
  - Path painting & clipping: `S`, `s`, `f`, `F`, `f*`, `B`, `B*`, `b`, `b*`, `n`, `W`, `W*`.
- Properly anchor relative `pdf:literal` coordinates at TeX's current `(h, v)` cursor position (converting TeX scaled points `sp` → `pt` and Y-direction cleanly).
- Emit a structured non-fatal warning on exotic/unsupported PDF literal operators rather than failing the whole page.

### 2.3 Hyperref Annotations & Destinations (`pdf:ann` / `pdf:bann` / `pdf:eann` / `pdf:dest`)
- Parse `pdf:dest` named destinations (`(name) [@xpos @ypos]`) into a document destination table.
- Parse `pdf:bann` … `pdf:eann` link bounding boxes (tracking all glyphs/boxes inside the span) and `pdf:ann` explicit rectangles, emitting `hlx-scene::SceneKind::LinkAnnotation` for both external URIs (`/URI (...)`) and internal named destinations (`/D (...)` resolved to `LinkTarget::InternalPage`).

### 2.4 Embedded PDF Figures (`pic_file` / `pdf:image`)
- When an XDV `pic_file` or `pdf:image` references a `.pdf` figure (e.g., a Matplotlib/Inkscape vector figure included via `\includegraphics{plot.pdf}`):
  - Parse the referenced PDF page via `hayro-syntax` / `hayro-interpret` (or register it in `ResourceRegistry` as an embedded vector/raster `Image` with its `ContentHash` and MediaBox) so it renders crisply in both `hlx-pdf-inc` and `hlx-render`!

---

## 3. Edge Cases & Constraints
- **Malformed/unbalanced `q`/`Q` or `color push`/`pop`:** Guard stack depth (max 128) and auto-close unbalanced groups at `EOP` so a broken TikZ macro mid-edit never corrupts subsequent pages!
- **Coordinate precision:** Canonicalize floating-point values so unchanged TikZ diagrams produce identical `PageScene::visual_hash` and do **not** trigger unnecessary incremental PDF patches.
- **Zero `unsafe` in XDV/special parser submodules.**

---

## 4. Non-Goals / Out of Scope
- Do **not** implement PostScript (`ps:`) interpreter specials (XeTeX/PGF natively uses `pdf:` specials, not `ps:`).

---

## 5. Acceptance Criteria & Verification
1. **TikZ/PGF literal lowering test:** Feed a fixture XDV stream containing real TikZ-generated `pdf:literal` operators (`q`, `cm`, `rg`, `w`, `d`, `m`, `l`, `c`, `h`, `B`, `W n`, `Q`) → assert emitted `PageScene` contains exact `Group` transforms, `Path` curves, colors, and clip paths, AND renders cleanly via `hlx-pdf-inc` + `qpdf --check` + `hlx-render`.
2. **Color stack & `hyperref` test:** Feed XDV with nested `color push rgb 1 0 0` / `color pop`, `pdf:dest`, and `pdf:bann`..`pdf:eann` → assert colored `GlyphRun`s and resolved internal/external `LinkAnnotation`s.
3. **Embedded PDF figure test:** Feed XDV `pic_file` referencing a generated 1-page vector `.pdf` figure → assert it registers cleanly in `ResourceRegistry`, lowers into `PageScene`, and passes `qpdf --check` after `hlx-pdf-inc` emission.
4. **Unbalanced state resilience test:** Feed unbalanced `q` / `color push` at `EOP` → gracefully auto-closes with zero panics.
5. **Workspace checks:** `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, and `cargo test --workspace` all exit `0`.
