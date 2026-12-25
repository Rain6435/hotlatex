# T01: Workspace Scaffolding, Build Hygiene & CI Pipeline

- **Milestone:** M1 — Core Infrastructure, Scene IR & Spatial Index
- **Crate(s):** Workspace root (`Cargo.toml`, `.github/workflows/ci.yml`, `crates/hlx-*` stubs)
- **Depends On:** None
- **Labels:** `milestone:1`, `infrastructure`, `priority:critical`

---

## 1. Objective & Architectural Role

Establish the Cargo workspace layout, unified dependency pinning, compiler safety/lint gates, and GitHub Actions CI pipeline for **`hotlatex` (`hlx`)**. Every subsequent task (`T02`–`T12`) will build inside this workspace and rely on its shared dependency versions, lint policies, and verification tooling (including `qpdf` for PDF structural verification).

---

## 2. Detailed Functional Specification

### 2.1 Cargo Workspace Structure
Create a virtual Cargo workspace at repository root with `resolver = "2"` and `edition = "2024"` (or MSRV pinned explicitly in `rust-toolchain.toml`, minimum Rust `1.88+` / `1.92+` compatible with `pdf-writer`, `krilla`, and `hayro`).

Create stub library crates (each with `Cargo.toml` and minimal `src/lib.rs`) for:
1. `crates/hlx-vfs`
2. `crates/hlx-span`
3. `crates/hlx-scene`
4. `crates/hlx-spatial`
5. `crates/hlx-pdf-inc`
6. `crates/hlx-backend`
7. `crates/hlx-backend-tex`
8. `crates/hlx-render`
9. `crates/hlx-engine`
10. `crates/hlx-ffi` (configured with `crate-type = ["cdylib", "staticlib", "rlib"]`)

### 2.2 Workspace-Level Lint & Safety Policy
Configure `[workspace.lints.rust]` and `[workspace.lints.clippy]` in root `Cargo.toml` and inherit via `[lints] workspace = true` in every crate:
- **Memory safety:** Enable `#![forbid(unsafe_code)]` at crate root in all pure-Rust crates (`hlx-vfs`, `hlx-span`, `hlx-scene`, `hlx-spatial`, `hlx-pdf-inc`, `hlx-backend`, `hlx-render`, `hlx-engine`). Only `hlx-ffi` and `hlx-backend-tex` may omit `forbid(unsafe_code)` and must instead enable `#![deny(unsafe_op_in_unsafe_fn)]` and require `// SAFETY:` justification comments.
- **Correctness & style:** Deny `clippy::all`, `clippy::unwrap_used` (outside tests), `clippy::expect_used` (outside tests), `missing_debug_implementations`, and `unreachable_pub`.
- **Deterministic formatting:** Provide a `rustfmt.toml` with explicit `edition`, `max_width = 100`, and `imports_granularity` settings.

### 2.3 Centralized Workspace Dependencies
Declare `[workspace.dependencies]` in root `Cargo.toml` for shared foundational crates so no version drift occurs across crates:
- Error handling: `thiserror`
- Hashing: `blake3`, `xxhash-rust` (or `rustc-hash`)
- Serialization / diagnostics: `serde`, `tracing`
- Spatial indexing: `rstar`
- Incremental memoization: `comemo`
- PDF writing & rendering: `pdf-writer`, `krilla`, `hayro`, `hayro-syntax`
- Parsing: `tree-sitter`, `tree-sitter-latex`
- Benchmarking: `criterion`
- FFI header generation: `cbindgen`

*(Note: Individual crate stubs only depend on what they need; do not pull heavy crates into leaf crates like `hlx-span`.)*

### 2.4 Shared Diagnostic & Error Conventions
Document and enforce across the workspace:
- Every crate defines its own strongly-typed error enum using `thiserror::Error`.
- No panicking on malformed user input (LaTeX syntax errors, missing files, corrupt PDFs, out-of-bounds coordinates). All fallible operations return `Result<T, E>` or structured `Diagnostic` values.

### 2.5 GitHub Actions CI Workflow (`.github/workflows/ci.yml`)
Create a CI workflow running on `push` to `main` and all `pull_request` events:
1. **Format check:** `cargo fmt --all -- --check`
2. **Lint check:** `cargo clippy --workspace --all-targets -- -D warnings`
3. **Test suite:** `cargo test --workspace` on `ubuntu-latest` (with `qpdf` installed via `apt-get` so Phase 2+ PDF conformance tests run automatically in CI).
4. **WASM compilation check:** Verify pure-Rust core crates (`hlx-vfs`, `hlx-span`, `hlx-scene`, `hlx-spatial`, `hlx-pdf-inc`) compile cleanly for `wasm32-unknown-unknown`.

---

## 3. Edge Cases & Constraints
- Ensure `.gitignore` ignores `/target`, `**/*.rs.bk`, temporary `.pdf`/`.aux`/`.log` test artifacts, and OS junk files.
- Do not commit `Cargo.lock` conflicts or machine-specific paths.
- Ensure `hlx-backend-tex` compiles cleanly on non-Unix platforms (using `#[cfg(unix)]` gating for future Unix-specific code).

---

## 4. Non-Goals / Out of Scope
- Do **not** implement business logic inside any `hlx-*` crate yet; only workspace scaffolding, crate manifests, lint configuration, and CI.

---

## 5. Acceptance Criteria & Verification
1. `cargo check --workspace --all-targets` exits `0`.
2. `cargo test --workspace` exits `0`.
3. `cargo clippy --workspace --all-targets -- -D warnings` exits `0`.
4. `cargo fmt --all -- --check` exits `0`.
5. `cargo check -p hlx-vfs -p hlx-span -p hlx-scene -p hlx-spatial -p hlx-pdf-inc --target wasm32-unknown-unknown` exits `0`.
6. `.github/workflows/ci.yml` is valid YAML and passes all jobs on GitHub Actions.
