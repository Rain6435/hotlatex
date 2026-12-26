# T18: Native BibTeX Parser, Citation Resolution & Bibliography (`hlx-backend` — Milestone 6B)

- **Milestone:** M6 — Production LaTeX Parity (Deep Pure-Rust Engine & Real XeTeX/Tectonic Worker)
- **Crate(s):** `crates/hlx-backend`
- **Depends On:** T08, T13
- **Labels:** `milestone:6`, `track:6b`, `crate:hlx-backend`, `compiler`

---

## 1. Objective & Architectural Role

Eliminate the need for external `bibtex`/`biber` subprocesses in the pure-Rust engine by implementing a **pure-Rust, VFS-integrated, `comemo`-memoized BibTeX engine** inside `crates/hlx-backend`. Editing a `.bib` file or adding a `\cite{...}` in `.tex` dynamically updates in-text citations and the **References** section in milliseconds, complete with clickable internal PDF `LinkAnnotation`s.

---

## 2. Detailed Functional Specification

### 2.1 Pure-Rust `.bib` Parser (`crates/hlx-backend/src/bibtex.rs`)
- Load `.bib` files directly through `hlx-vfs` (supporting `\bibliography{refs}` resolving `refs.bib`, comma-separated multiple files `\bibliography{a,b}`, and `\addbibresource{refs.bib}`).
- Parse standard BibTeX syntax resiliently (never panicking on malformed entries):
  - Entry types: `@article`, `@inproceedings`, `@conference`, `@book`, `@incollection`, `@phdthesis`, `@mastersthesis`, `@techreport`, `@misc`, `@unpublished` (case-insensitive).
  - `@string{key = "value"}` macro expansion and `#` string concatenation.
  - `@preamble` and `@comment` handling.
  - Nested `{...}` and `"..."` field values, bare numeric values (`year = 2026`), and standard LaTeX accent escapes (`\"o`, `\'e`, `\~n`, `\c{c}`, `--`, `---`).
  - Author/editor name parsing (`Last, First` and `First Last`, split on case-insensitive `and`, handling `others` → *et al.*).
- Emit structured `Diagnostic`s with exact `(FileId, line:col)` on syntax errors or duplicate citation keys.

### 2.2 Citation Commands & Styles
- Support `\cite{key1,key2}`, `\cite[p.~42]{key1}`, `\citep`, `\citet`, and `\nocite{*}` / `\nocite{key}`.
- Support `\bibliographystyle{plain|unsrt|abbrv|alpha}`:
  - `plain`: Sorted alphabetically by author/year/title; numeric labels `[1]`, `[2]`.
  - `unsrt`: Ordered by first citation appearance; numeric labels `[1]`, `[2]`.
  - `abbrv`: Like `plain` with abbreviated first names (`D. E. Knuth`).
  - `alpha`: Author-year key labels (`[Knu84]`, `[Lam94]`) with disambiguation suffixes (`a`, `b`).
- Undefined citation keys render `[?]` and emit a non-fatal `Diagnostic::Warning` with fuzzy key suggestions (e.g., `did you mean 'knuth1984'?`).

### 2.3 Bibliography Layout, Links & Incremental Convergence
- At `\bibliography{...}` (or `\printbibliography`), emit a **References** heading (`StructTag::Heading(1)`) followed by hanging-indent formatted bibliography items (`StructTag::List` / `StructTag::ListItem`) with italic journals/book titles and proper punctuation.
- Emit clickable internal `LinkAnnotation`s from every in-text `[1]` citation to the exact `(page, y_pt)` of its bibliography entry!
- Integrate into `hlx-backend`'s `EvalWorld` (`#[comemo::track]`) and `converge_background` loop so:
  - Editing `.bib` invalidates only affected citations & the bibliography section via `hlx-vfs::DependencyRecorder`.
  - Editing an unrelated paragraph does **not** re-parse `.bib` or re-format the bibliography (`comemo` cache hit!).

---

## 3. Edge Cases & Constraints
- **Empty / missing `.bib` file:** Emit a clear `Diagnostic::Error` and render `[?]` without crashing.
- **Circular `@string` references:** Guard expansion depth cleanly.
- **Zero `unsafe` & WASM-compatible:** Works identically on native and `wasm32-unknown-unknown` (so the `web/` editor can mount `.bib` files too!).

---

## 4. Non-Goals / Out of Scope
- Do **not** implement full CSL (Citation Style Language) or Turing-complete `.bst` stack-machine execution in v1; the 4 built-in styles (`plain`, `unsrt`, `abbrv`, `alpha`) cover standard academic workflows cleanly.

---

## 5. Acceptance Criteria & Verification
1. **BibTeX parser & formatting unit tests:** Verify `@article`, `@inproceedings`, `@book`, `@string` + `#` concatenation, LaTeX accents, and author parsing across all 4 styles (`plain`, `unsrt`, `abbrv`, `alpha`).
2. **End-to-end citation & link convergence test:** Mount `main.tex` + `refs.bib`, cite 3 entries, assert numeric/alpha labels resolve, **References** section renders with exact entries, and every citation carries an internal `LinkAnnotation` targeting the bibliography entry's page.
3. **Incremental `.bib` hot-reload test:** Modify an author/title in `refs.bib` via `hlx-vfs`; assert `compile_viewport`/`converge_background` updates the bibliography and invalidates only affected pages.
4. **Fuzzy warning test:** Cite an unknown key `\cite{knuth1985}` when `knuth1984` exists → renders `[?]` and emits a warning suggesting `knuth1984`.
5. **Workspace & WASM checks:** `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, and `wasm32-unknown-unknown` checks all exit `0`.
