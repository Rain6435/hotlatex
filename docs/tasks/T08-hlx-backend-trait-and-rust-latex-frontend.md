# T08: `CompilerBackend` Trait & Pure-Rust Incremental LaTeX Frontend (`hlx-backend`)

- **Milestone:** M3 — Pluggable Compiler Backends (Dual-Track)
- **Crate(s):** `hlx-backend`
- **Depends On:** T03
- **Labels:** `milestone:3`, `crate:hlx-backend`, `compiler`, `priority:critical`

---

## 1. Objective & Architectural Role

Define the pluggable **`CompilerBackend` trait** and implement **Track 1: the Pure-Rust Incremental LaTeX Frontend (`RustIncrementalBackend`)**.

Why this backend comes first:
- Zero external TeX Live / C dependencies; runs deterministically on Linux, macOS, Windows, and WASM.
- Uses **`tree-sitter-latex`** for error-resilient incremental parsing (never crashes mid-keystroke on unclosed braces/environments) mapped onto `hlx-span`'s stable `SpanId`s.
- Uses **`comemo`** constrained memoization (Typst's proven incremental architecture) for paragraph shaping, line breaking, and page layout, achieving **sub-20 ms warm hot-reloads** and emitting `hlx-scene::PageScene`s directly.

---

## 2. Detailed Functional Specification

### 2.1 Pluggable `CompilerBackend` Trait
Define a clean, backend-agnostic trait so `hlx-engine` (`T10`) can swap between `RustIncrementalBackend` and `CheckpointedTexBackend` (`T09`) transparently:
- `open_root(&mut self, root_file: FileId, vfs: &Vfs) -> Result<(), BackendError>`
- `notify_vfs_change(&mut self, changed_files: &[FileId], vfs: &Vfs)`
- `compile_viewport(&mut self, vfs: &Vfs, viewport_page: u32, cancel: &CancelToken) -> Result<CompileOutput, BackendError>`
  - Fast-path compilation prioritizing up to `viewport_page` (stopping early or reusing memoized pages where possible).
- `converge_background(&mut self, vfs: &Vfs, cancel: &CancelToken) -> Result<CompileOutput, BackendError>`
  - Full document compilation + fixed-point convergence loop (max 5 passes) for cross-references (`\label`/`\ref`, `\tableofcontents`, page numbers).
- `CompileOutput` returns:
  - `document: DocumentScene` (or incremental `Vec<PageScene>` updates)
  - `resources: Arc<ResourceRegistry>`
  - `diagnostics: Vec<Diagnostic>` (compiler-grade diagnostics with `Severity`, `SpanId`, `SourceLocation`, error code, message, and optional fuzzy-match suggestion like `did you mean \textbf?`)
  - `converged: bool` and `metrics: CompileMetrics` (parse_us, layout_us, cache_hit_rate).

### 2.2 Resilient Incremental LaTeX Parser (`tree-sitter-latex` → CST)
1. Maintain a per-`FileId` `tree_sitter::Tree`. When `hlx-vfs` reports an `EditSummary`, call `tree.edit(...)` and incrementally re-parse only the affected AST region.
2. Synchronize CST nodes with `hlx-span::SpanTable` so unchanged paragraphs/sections keep **identical `SpanId`s**.
3. **Never halt on syntax errors:** Incomplete commands (e.g., `\textbf{hel` while typing) produce `Diagnostic::Error` entries AND degrade gracefully in the CST so all surrounding valid content still lays out and renders live!

### 2.3 Incremental Macro & Document Evaluation (`comemo`)
Implement a `#[comemo::track]`-annotated `EvalWorld` trait exposing `file_content(FileId)`, `font_metrics(FontId)`, and `aux_state()` (resolved `\label` → `(section_num, page_num)`).
Support the core LaTeX document constructs cleanly:
- **Preamble:** `\documentclass` (article/report defaults: paper size, margins, base font size), `\title`, `\author`, `\date`, `\newcommand` (0–9 args, scoped), `\usepackage` (recognize `amsmath`, `graphicx`, `hyperref`, `geometry`, `xcolor`, `fontspec`; warn gracefully on unsupported external packages instead of crashing).
- **Document structure:** `\begin{document}...\end{document}`, `\maketitle`, `\section`, `\subsection`, `\subsubsection` (numbered & starred `*`), `\tableofcontents`, `\input` / `\include` (via `hlx-vfs`).
- **Text & formatting:** Paragraphs (blank-line separated), `\textbf`, `\textit`, `\emph`, `\texttt`, `\underline`, `\textcolor`, font sizing (`\small`, `\large`, `\Huge`, etc.), `\footnote`, `itemize` / `enumerate` lists, `quote` / `verbatim` environments, `tabular` (basic column alignment `l`/`c`/`r`, `&`, `\\`, `\hline`).
- **Math layout (core):** Inline (`$...$`, `\(...\)`) and display (`$$...$$`, `\[...\]`, `equation`, `align`) supporting superscripts (`^`), subscripts (`_`), `\frac`, `\sqrt`, Greek letters & common operators (`\sum`, `\int`, `\alpha`..`\omega`, `\infty`, `\leq`, `\geq`, etc.) laid out as positioned `GlyphRun`s + `Path`s (fraction bars/radicals) with `StructTag::Formula { alt_latex }`.
- **Cross-references & graphics:** `\label`, `\ref`, `\pageref`, `\href`, `\url` (emitting `LinkAnnotation`s), `\includegraphics` (resolving PNG/JPEG dimensions via `hlx-vfs` and emitting `Image` items), `figure` environment with `\caption`.

### 2.4 Memoized Text Shaping, Line Breaking & Page Breaking
1. **Text Shaping:** Use `rustybuzz` (pure-Rust HarfBuzz port) + `ttf-parser` with bundled/configured OpenType fonts (e.g., Latin Modern / Liberation / Noto fallback) to produce exact positioned `GlyphRun`s with kerning and ligatures.
2. **Memoized Paragraph Layout (`#[comemo::memoize]`):**
   - Memoize `layout_paragraph(span_id, content_hash, max_width_pt, style, world)` using Knuth–Plass optimal line breaking (or greedy fallback when infeasible).
   - Unchanged paragraphs are retrieved from `comemo`'s cache in microseconds!
3. **Page Breaking & Pagination:**
   - Flow memoized vertical boxes (`VBox`es: headings, paragraph lines, display math, tables, figures) into pages with widow/orphan penalties and running page numbers (`StructTag::Artifact`).
   - Emit `PageScene`s where every visual item carries its exact `SpanId` and `StructTag`.
   - Support early exit after `viewport_page` during `compile_viewport`, while `converge_background` completes all remaining pages and re-runs if `\label`/`\ref` or TOC values changed.

---

## 3. Edge Cases & Constraints
- **Infinite macro recursion:** Guard `\newcommand` expansion depth (e.g., max depth 64) and emit `Diagnostic::Error(MacroRecursionLimit)` instead of stack-overflowing.
- **Cancellation:** Check `cancel: &CancelToken` (`AtomicBool`) at paragraph/page boundaries so stale compiles abort within `< 2 ms` when the user types another character.
- **Cache eviction:** Periodically call `comemo::evict(max_age)` after compilations so long editing sessions have bounded memory usage.
- **Zero `unsafe` & WASM-compatible.**

---

## 4. Non-Goals / Out of Scope
- Do **not** try to implement full TeX82 catcode/TikZ/BibLaTeX execution here—that is why Track 2 (`T09`, `hlx-backend-tex`) exists. Focus on rock-solid, fast, incremental layout for core LaTeX + clean extensibility.

---

## 5. Acceptance Criteria & Verification
1. **Warm hot-reload latency test:** On a synthetic 50-page LaTeX document (500+ paragraphs, headings, math, `\ref`s):
   - Initial cold compile completes cleanly and emits 50 `PageScene`s.
   - Edit 1 sentence on page 40 and call `compile_viewport(viewport_page = 40)`.
   - Assert **> 95% memoization cache hit rate** and warm compile latency **< 20 ms** in release mode.
2. **Error resilience test:** Introduce an unclosed `\textbf{broken` on page 2; assert `compile_viewport` still returns valid `PageScene`s + a `Diagnostic` pinpointing the exact `line:col` of the unclosed brace (zero panics).
3. **Cross-reference convergence test:** Add a `\section{New}` before an existing `\label{sec:results}` referenced on page 1; assert `converge_background` resolves the updated section/page number in $\le 3$ passes and marks `converged = true`.
4. **Source span coverage test:** Assert > 95% of non-artifact `GlyphRun`s carry a non-detached `SpanId` that maps back to their exact source line in `hlx-span`.
5. `cargo test -p hlx-backend` passes with zero warnings.
