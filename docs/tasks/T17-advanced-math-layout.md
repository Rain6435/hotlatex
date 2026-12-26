# T17: Advanced Math Layout Engine (`hlx-backend` — Milestone 6B)

- **Milestone:** M6 — Production LaTeX Parity (Deep Pure-Rust Engine & Real XeTeX/Tectonic Worker)
- **Crate(s):** `crates/hlx-backend`
- **Depends On:** T08, T13
- **Labels:** `milestone:6`, `track:6b`, `crate:hlx-backend`, `compiler`, `priority:critical`

---

## 1. Objective & Architectural Role

Upgrade the pure-Rust incremental math layouter in `crates/hlx-backend` from basic inline/display math (`^`, `_`, `\frac`, `\sqrt`) to **publication-grade academic mathematics**—covering matrices, stretchy `\left`/`\right` delimiters, stacked limits on big operators, math accents, multi-column `align`/`align*` environments with equation numbering, and `\text{...}`—while preserving `comemo` memoization, `SpanId` precision, and `StructTag::Formula { alt_latex }` for PDF/UA-2 accessibility.

---

## 2. Detailed Functional Specification

### 2.1 Stretchy Delimiters (`\left` / `\right` & `\big`/`\Big`/`\bigg`/`\Bigg`)
- Support `\left(` / `\right)`, `\left[` / `\right]`, `\left\{` / `\right\}`, `\left|` / `\right|`, `\left\|` / `\right\|`, `\left\langle` / `\right\rangle`, `\left\lfloor`/`\right\rfloor`, `\left\lceil`/`\right\rceil`, and invisible `\left.` / `\right.`.
- Compute enclosed content height + depth symmetrically around the math axis (`axis_height ≈ 0.25 em`) and render scaled glyph or piecewise vertical vector `Path`s (extensible brackets/parentheses/braces) with exact bounding boxes.
- Emit non-fatal `Diagnostic::Error` if `\left` and `\right` are mismatched (never panic while user is mid-typing!).

### 2.2 Matrix & Piecewise Environments
- Support `matrix`, `pmatrix`, `bmatrix`, `Bmatrix`, `vmatrix`, `Vmatrix`, `smallmatrix`, and `cases` (automatically wrapping with matching stretchy delimiters).
- Compute per-column max widths (centered for matrices; left-aligned for `cases` with column gap `1.0 em`) and per-row max ascent/descent, positioning every cell with its exact `SpanId`.

### 2.3 Big Operators & Stacked Limits
- Support `\sum`, `\prod`, `\coprod`, `\int`, `\iint`, `\iiint`, `\oint`, `\bigcup`, `\bigcap`, `\lim`, `\sup`, `\inf`, `\max`, `\min`, `\arg\min`, `\arg\max`.
- In **display style** (or with explicit `\limits`): stack subscript below and superscript above centered on the operator (except `\int` defaults to side limits unless `\limits` is given, matching TeX rules).
- In **inline style** (or with `\nolimits`): place limits as side sub/superscripts so line height stays clean.

### 2.4 Math Accents, Over/Under Constructions & Text-in-Math
- Accents: `\hat`, `\widehat`, `\bar`, `\overline`, `\underline`, `\tilde`, `\widetilde`, `\vec`, `\dot`, `\ddot`, `\overbrace`, `\underbrace` (with attached limits).
- Font & style commands in math: `\mathbf`, `\mathrm`, `\mathit`, `\mathcal`, `\mathbb` (mapping to Unicode Mathematical Alphanumeric Symbols / blackboard bold glyphs cleanly), `\text{...}` (switching back to upright text shaping via `rustybuzz`).
- Spacing commands: `\,`, `\:`, `\;`, `\!`, `\quad`, `\qquad`.

### 2.5 Multi-Row `align`, `align*`, `gather`, `gather*` & Equation Numbering
- Support `&`-aligned right/left pairs per row (`r l r l ...`), `\\` row breaks, `\nonumber` / `\notag`, and right-aligned automatic equation numbers `(1)`, `(2)` integrated with `\label{eq:...}` and `\eqref{eq:...}` / `\ref{eq:...}`!

---

## 3. Edge Cases & Constraints
- **Both parsers:** Must work identically under both `tree-sitter-parser` (native default) AND `--no-default-features` (`parser_pure.rs` for WASM!).
- **Memoization:** Wrap display-math and inline-math box layout in `#[comemo::memoize]` keyed on stable `SpanId` + content hash + math style so unchanged equations are cached in microseconds.
- **Zero `unsafe` & WASM-compatible:** `#![forbid(unsafe_code)]`, zero `.unwrap()`/`.expect()` in library code.

---

## 4. Non-Goals / Out of Scope
- Do **not** implement full OpenType `MATH` table glyph assembly parsing if not present in the bundled fallback font; cleanly fall back to vector `Path`s for stretchy delimiters/radicals/overbraces when OpenType `MATH` variants are absent.

---

## 5. Acceptance Criteria & Verification
1. **Comprehensive math test suite (`crates/hlx-backend/tests/t17_math_tests.rs`):**
   - Render a document containing `pmatrix`, `cases`, `\left(\frac{a}{b}\right)`, `\sum_{i=1}^{n} \frac{1}{i^2}`, `\hat{x}`, `\vec{v}`, `\text{for all } x \in \mathbb{R}`, and a 3-row `align` with `\label{eq:euler}` + `\eqref{eq:euler}`.
   - Assert exact bounding-box geometry (e.g., `\left(` height >= enclosed `\frac` height; matrix columns aligned; `\sum` display limits stacked above/below operator; `\eqref` converges to `(1)`).
   - Assert all math items carry `StructTag::Formula` and non-detached `SpanId`s.
2. **Error resilience test:** Mismatched `\left(` without `\right)` or unclosed `\begin{pmatrix}` emits a `Diagnostic` and still lays out surrounding paragraphs without panicking.
3. **Both parser modes & WASM:** `cargo test -p hlx-backend`, `cargo test -p hlx-backend --no-default-features`, and `cargo check --target wasm32-unknown-unknown --no-default-features -p hlx-backend` all exit `0`.
4. **Full workspace checks:** `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, and `cargo test --workspace` all exit `0`.
