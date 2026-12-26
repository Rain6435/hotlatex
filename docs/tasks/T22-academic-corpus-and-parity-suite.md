# T22: Real-World Academic Paper Corpus, Visual Parity & Stress-Test Suite (Milestone 6 Capstone)

- **Milestone:** M6 — Production LaTeX Parity (Deep Pure-Rust Engine & Real XeTeX/Tectonic Worker)
- **Directory / Crate(s):** `tests/corpus/`, `crates/hlx-cli` (bench/parity subcommand polish), `.github/workflows/ci.yml`
- **Depends On:** T17, T18, T19, T21
- **Labels:** `milestone:6`, `track:6a`, `track:6b`, `benchmarks`, `priority:critical`

---

## 1. Objective & Architectural Role

Prove that `hotlatex` (`hlx`) handles **realistic, complex academic manuscripts** end-to-end—not just synthetic micro-tests. This capstone task adds a reproducible **Academic Paper Corpus** under `tests/corpus/` and an automated **Stress, Compliance & Visual Parity Test Suite** exercising every Milestone 1–6 capability (`T01`–`T21`).

---

## 2. Detailed Functional Specification

### 2.1 Reproducible Academic Paper Corpus (`tests/corpus/`)
Create 4 realistic, self-contained LaTeX test projects (with `.tex`, `.bib`, and small generated PNG/PDF vector figures):
1. **`ieee_twocolumn/`**: Two-column IEEE-style ML/systems paper featuring `\maketitle`, abstract, `\section`/`\subsection`, `align` equations with matrices & `\sum`/`\left`/`\right`, `booktabs` `tabular` with `p{...}` + `\multicolumn`, a full-width `figure*`, `\cite` + `refs.bib` (`plain` style), and cross-references (`\ref`, `\eqref`).
2. **`thesis_multifile/`**: 60-page multi-file thesis (`main.tex` + `\input{chapters/ch1.tex}`..`ch5.tex` + `refs.bib`) with `\tableofcontents`, lists, footnotes, equations, and bibliography—used to verify multi-file VFS dependency tracking and large-document hot-reload latency.
3. **`accessible_report/`**: Structured report with `H1`–`H3` headings, figures with `\alt` / captions, formulas, and tables—specifically validating **PDF/A-4 + PDF/UA-2** dual-conformance export.
4. **`tikz_slides/`**: Multi-slide document with TikZ/PGF vector graphics & colors (used by `hlx-backend-tex` when `HLX_XETEX_BIN` is available, and verified via XDV fixture tests in standard CI).

### 2.2 Automated End-to-End Verification & Regression Suite (`tests/corpus_integration.rs`)
Run automatically in `cargo test --workspace` (and CI):
1. **Full Pipeline Verification on Corpus 1–3 (`RustIncrementalBackend`):**
   - Cold compile → assert `0` fatal errors and expected page counts.
   - Apply 5 targeted single-paragraph/equation/citation edits (including editing `refs.bib` and editing `chapters/ch4.tex` in the 60-page thesis!):
     - Assert **incremental PDF patch size `< 15 KB`** on every body edit.
     - Assert **warm hot-reload latency `< 25 ms`** in release mode (`--release`).
     - Assert `qpdf --check` exits `0` with exact `%%EOF` revision count.
     - Assert `forward_sync` and `backward_sync` round-trip accurately on edited equations, citations, and two-column paragraphs.
     - Assert `hlx-render` dirty-tile rasterization matches full-page rasterization pixel-for-pixel.
   - Export each corpus doc with `ExportProfile::PdfA4AndUA2` → assert `qpdf --check` exits `0`, `%%EOF == 1`, uncompressed XMP + sRGB ICC + `/StructTreeRoot` + `/ToUnicode` text extraction via `pdftotext`.
2. **Real XeTeX Worker Parity Harness (`#[ignore]` unless `HLX_XETEX_BIN` is set):**
   - Compiles `ieee_twocolumn/` and `tikz_slides/` through `CheckpointedTexBackend`, measures `fork()` rollback latency on a mid-document edit, validates `qpdf --check`, and optionally computes rasterized visual similarity score against reference `xelatex` output.
3. **Update `web/` Templates (`web/src/templates/samples.ts`):**
   - Upgrade the browser editor's *Academic Paper* template to showcase the new T17–T19 features (two-column option, matrices, `align` with `\eqref`, `booktabs` table, and live `\cite` + mounted `refs.bib`!) so users immediately see publication-grade LaTeX hot-reloading in the browser!

---

## 3. Edge Cases & Constraints
- Keep corpus assets lightweight (total `< 200 KB` in git; generate large 60-page repetitive chapters cleanly or keep compact prose) so repo clone stays fast.
- Ensure all corpus tests run deterministically in CI without requiring external network access or TeX Live.

---

## 4. Non-Goals / Out of Scope
- Do **not** download external arXiv tarballs during `cargo test`.

---

## 5. Acceptance Criteria & Verification
1. `cargo test --workspace` runs and passes all corpus integration tests (including `qpdf --check` on live incremental PDFs and `PdfA4AndUA2` exports).
2. `cargo test --release --test corpus_integration` verifies `< 25 ms` warm hot-reload on the 60-page multi-file thesis and `< 15 KB` patch sizes.
3. `cd web && npm run test && npm run build` passes cleanly with the upgraded templates.
4. `cargo fmt --all -- --check` and `cargo clippy --workspace --all-targets -- -D warnings` exit `0`.
