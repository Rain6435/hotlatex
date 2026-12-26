# T19: Two-Column Layout (`twocolumn`), Float Placement & Rich Tables (`hlx-backend` — Milestone 6B)

- **Milestone:** M6 — Production LaTeX Parity (Deep Pure-Rust Engine & Real XeTeX/Tectonic Worker)
- **Crate(s):** `crates/hlx-backend`
- **Depends On:** T08, T13
- **Labels:** `milestone:6`, `track:6b`, `crate:hlx-backend`, `compiler`

---

## 1. Objective & Architectural Role

IEEE, ACM, NeurIPS, and CVPR papers overwhelmingly rely on **two-column layout**, **floating figures/tables** (`[htbp]`, `figure*`, `table*`), and **structured tables** (`p{width}`, `\multicolumn`, `booktabs`). This task adds full support for these core academic page-geometry features to `hlx-backend` while preserving `comemo` incremental caching and exact `SpanId` / `StructTag` fidelity.

---

## 2. Detailed Functional Specification

### 2.1 Multi-Column Layout (`twocolumn`)
- Support `\documentclass[twocolumn]{article}` (plus `\twocolumn` / `\onecolumn` switches).
- Column geometry:
  - Configurable `\columnsep` (default `18 pt` / `0.25 in`), `col_width = (text_width - column_sep) / 2`.
  - Full-width header span for `\maketitle` (and abstract if before two-column body) across both columns before switching to dual-column flow.
  - Flow left column top-to-bottom, then right column top-to-bottom on each page; balance final page columns cleanly when `\balance` or end-of-document is reached (optional/configurable, default clean left-then-right fill with balanced last page option).
  - Support `\newpage` (advances to next column in `twocolumn` mode, matching LaTeX!) and `\clearpage` (flushes floats and starts a new page).

### 2.2 Float Placement Queue (`figure`, `table`, `figure*`, `table*`)
- Parse placement specifiers `[h]`, `[t]`, `[b]`, `[p]`, `[H]`, `[htbp]` (default `[tbp]`).
- Maintain a deterministic per-pass `FloatQueue` during page breaking:
  - `[H]` / `[h]`: Place inline if remaining column height fits; otherwise defer to top of next column/page.
  - `[t]`: Reserve space at top of current/next column (or full-width top of page for starred `figure*` / `table*` in `twocolumn` mode!).
  - `[b]`: Reserve space at bottom of column with separator gap.
  - `\clearpage`: Flush all pending floats before continuing.
- Preserve `\caption{...}` numbering (`Figure 1:`, `Table 1:`), `\label`/`\ref` resolution, `StructTag::Figure { alt_text }`, and `StructTag::Table`.

### 2.3 Rich `tabular` & `booktabs` Tables
- Column specs: `l`, `c`, `r`, vertical rules `|`, and **fixed-width wrapped paragraph columns `p{<dim>}`** (supporting `cm`, `mm`, `in`, `pt`, `em`, `\linewidth`, `\columnwidth` fractions like `0.4\linewidth`).
- Cell & rule commands:
  - `\multicolumn{n}{spec}{content}` spanning `n` columns with custom alignment.
  - `\hline`, `\cline{i-j}`, and `booktabs` rules: `\toprule` (thick `0.8 pt` + vertical padding), `\midrule` (`0.5 pt` + padding), `\bottomrule` (`0.8 pt` + padding).
- Emit clean `Path` strokes for rules and `StructTag::Table` on table containers.

---

## 3. Edge Cases & Constraints
- **Oversized floats:** If a figure/table exceeds a full column/page height, place it on its own page with a `Diagnostic::Warning(OverfullVBox)` rather than infinitely looping in the float queue!
- **Memoization safety:** Key `layout_paragraph` on `col_width` so switching between 1-column and 2-column cleanly separates memoized cache entries.
- **Zero `unsafe` & WASM-compatible.**

---

## 4. Non-Goals / Out of Scope
- Do **not** implement arbitrary `multicol` ($N > 2$ columns) or `wrapfig` text wrapping around cutouts in v1.

---

## 5. Acceptance Criteria & Verification
1. **Two-column geometry test:** Compile a multi-page `\documentclass[twocolumn]{article}` with `\maketitle`, 20 paragraphs, and a `figure*` span. Assert:
   - `\maketitle` spans full text width; body paragraphs occupy two non-overlapping column x-ranges (`[margin_l, margin_l + col_w]` and `[margin_l + col_w + col_sep, margin_l + text_w]`).
   - `figure*` spans full page width at the top of its page without overlapping either column.
2. **Float deferral & `\clearpage` test:** Place a tall `[htbp]` figure near the bottom of column 1 → assert it defers cleanly to the top of column 2 / next page with zero overlap and accurate `Figure 1:` `\ref` resolution.
3. **Rich table test:** Compile a `tabular` with `p{2in}`, `\multicolumn{2}{c}{Header}`, `\toprule`, `\midrule`, `\cline{2-3}`, `\bottomrule` → assert wrapped lines inside `p{2in}` stay within `144 pt` width and rules render with expected coordinates.
4. **Full workspace & WASM checks:** `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, and `wasm32-unknown-unknown` checks all exit `0`.
