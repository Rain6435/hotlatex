# T13: WASM-Ready Portability for `hlx-backend` & `hlx-engine`

- **Milestone:** M5 — Interactive Web/WASM Hot-Reload Editor & SDK Packaging
- **Crate(s):** `crates/hlx-backend`, `crates/hlx-engine`, `.github/workflows/ci.yml`
- **Depends On:** T08, T10, T11
- **Labels:** `milestone:5`, `wasm`, `crate:hlx-backend`, `crate:hlx-engine`, `priority:critical`

---

## 1. Objective & Architectural Role

Currently, `hlx-vfs`, `hlx-span`, `hlx-scene`, `hlx-spatial`, `hlx-pdf-inc`, and `hlx-render` already compile cleanly to `wasm32-unknown-unknown`, while `hlx-backend` (which pulls in C-based `tree-sitter` + `codebook-tree-sitter-latex`) and `hlx-engine` (which spawns `std::thread` workers and uses `std::time::Instant`) are native-only.

This task makes the **entire pure-Rust compilation & orchestration stack** (`hlx-backend` + `hlx-engine`) compile cleanly to `wasm32-unknown-unknown` with **zero C cross-compiler or WASI sysroot dependencies**, unlocking browser-native sub-25 ms hot-reloading in `T14` and `T15`.

---

## 2. Detailed Functional Specification

### 2.1 Feature-Gated Pure-Rust LaTeX CST Parser in `hlx-backend`
1. **Feature Flags in `crates/hlx-backend/Cargo.toml`:**
   - Add feature `tree-sitter-parser` (enabled in `default` on native targets, optional for WASM/pure-Rust builds) gating `tree-sitter` and `tree-sitter-latex`.
   - When `tree-sitter-parser` is disabled (or on `target_arch = "wasm32"`), use a **pure-Rust resilient incremental LaTeX CST parser** (`crates/hlx-backend/src/parser_pure.rs`) that produces the exact same internal CST / node tree structure and synchronizes cleanly with `hlx-span::SpanTable`!
2. **Pure-Rust Parser Capabilities (Parity with `T08`):**
   - Resilient tokenization & recursive-descent CST construction covering all `T08` constructs:
     - Comments (`%...\n`), commands (`\foo`, `\\`, `\%`, `\$`, `\{`, `\}`), optional `[...]` and mandatory `{...}` groups, environments (`\begin{env}...\end{env}`), blank-line paragraph breaks, inline math (`$...$`, `\(...\)`), display math (`$$...$$`, `\[...\]`), table cell/row separators (`&`, `\\`), and superscript/subscript (`^`, `_`).
   - **Never panics on incomplete/broken syntax:** Emits error CST nodes + exact `SpanId` / `line:col` diagnostics for unclosed `{`, unclosed `$`, mismatched `\begin`/`\end` environments, while parsing all surrounding valid blocks cleanly.
   - **Incremental re-parsing:** On `EditSummary`, re-parse only affected top-level blocks/paragraphs when possible and preserve stable `SpanId`s for unchanged sibling blocks so `comemo` achieves the same `> 95%` warm cache hit rate on WASM!

### 2.2 WASM-Safe `hlx-engine` Orchestrator
1. **Platform-Gated Threading & Timing in `crates/hlx-engine`:**
   - Gate `hlx-backend-tex` behind a cargo feature `tex-bridge` (enabled by default on `#[cfg(unix)]`, disabled on `wasm32` / `--no-default-features`).
   - Gate background `std::thread` worker spawning behind `#[cfg(not(target_arch = "wasm32"))]` (on `wasm32`, `HotLatexEngine` operates in deterministic single-threaded mode via `compile_viewport_now()`, `drive_background_convergence()`, and `step_sync()`—which will run inside a browser Web Worker in `T14`/`T15`).
   - Replace bare `std::time::Instant::now()` calls with a tiny internal `Clock` helper (using `std::time::Instant` on native and a deterministic/zero or `web-time` monotonic measurement on `wasm32`) so `wasm32-unknown-unknown` never panics at runtime (`Instant::now()` panics on `wasm32-unknown-unknown`!).

### 2.3 CI Verification Expansion
- Update `.github/workflows/ci.yml` WASM job to verify **all 8 pure-Rust crates** compile cleanly for `wasm32-unknown-unknown`:
  ```bash
  cargo check --target wasm32-unknown-unknown \
    -p hlx-vfs -p hlx-span -p hlx-scene -p hlx-spatial -p hlx-pdf-inc -p hlx-render
  cargo check --target wasm32-unknown-unknown --no-default-features \
    -p hlx-backend -p hlx-engine
  ```

---

## 3. Edge Cases & Constraints
- **Zero native regression:** Native builds (`cargo test --workspace`) keep `tree-sitter-parser` and `tex-bridge` enabled by default and must pass all existing `T01`–`T12` tests untouched.
- **No `Instant::now()` traps on WASM:** Audit every `std::time::Instant` call across `hlx-backend`, `hlx-engine`, `hlx-pdf-inc`, `hlx-render`, `hlx-spatial`—ensure zero calls remain unguarded on `wasm32-unknown-unknown`.
- **Zero `unsafe`:** Both `hlx-backend` and `hlx-engine` keep `#![forbid(unsafe_code)]`.

---

## 4. Non-Goals / Out of Scope
- Do **not** add `wasm-bindgen` bindings yet (that is `T14`, `hlx-wasm`).

---

## 5. Acceptance Criteria & Verification
1. **Pure-Rust parser parity test:** Run the `T08` test suite under `--no-default-features` (`cargo test -p hlx-backend --no-default-features`) and assert all 8 tests pass (including 50-page warm hot-reload `> 95%` cache hit rate, error resilience, `\ref`/TOC convergence, and `> 95%` source span coverage).
2. **Engine pure-Rust mode test:** `cargo test -p hlx-engine --no-default-features` passes all core hot-reload, compaction, and export tests.
3. **Full WASM target check:** Both `wasm32-unknown-unknown` check commands above exit `0` with zero warnings.
4. **Full native workspace regression check:** `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, and `cargo test --workspace` all exit `0`.
