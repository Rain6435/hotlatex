# hotlatex (`hlx`) — Agent Project Rules

`hotlatex` (`hlx`) is an embeddable Rust + C ABI hot-reloading LaTeX-to-PDF engine.
Read `ARCHITECTURE.md` and your assigned `docs/tasks/TXX-*.md` spec before writing code.

## Crate Dependency Hierarchy (Strictly Acyclic)
- **Leaf crates:** `hlx-vfs`, `hlx-span`, `hlx-ps`, `hlx-index`, `hlx-shell`
- **IR & Spatial:** `hlx-scene` (depends on `hlx-vfs`, `hlx-span`) → `hlx-spatial` (depends on `hlx-scene`, `hlx-span`)
- **PDF Engine:** `hlx-pdf-inc` (depends on `hlx-scene`)
- **Backends:** `hlx-backend` (depends on `hlx-vfs`, `hlx-span`, `hlx-scene`) → `hlx-backend-tex` (depends on `hlx-backend`, `hlx-vfs`, `hlx-span`, `hlx-scene`, `hlx-ps`) → `hlx-backend-wasmtex` (depends on `hlx-backend-tex`, `hlx-backend`, `hlx-ps`, `hlx-index`, `hlx-shell`, `hlx-vfs`, `hlx-span`)
- **Renderer & Orchestrator:** `hlx-render` (depends on `hlx-scene`, `hlx-spatial`, `hlx-pdf-inc`), `hlx-engine` (wires all core crates + `CompilerBackend`)
- **C SDK:** `hlx-ffi` (depends on `hlx-engine`, `hlx-render`, `hlx-pdf-inc`, `hlx-spatial`)

Never introduce reverse dependencies or circular crate edges.

## Non-Negotiable Engineering Standards
1. **Memory Safety:** `#![forbid(unsafe_code)]` is mandatory in `hlx-vfs`, `hlx-span`, `hlx-ps`, `hlx-index`, `hlx-shell`, `hlx-scene`, `hlx-spatial`, `hlx-pdf-inc`, `hlx-backend`, `hlx-backend-wasmtex`, `hlx-render`, and `hlx-engine`. Only `hlx-ffi` and `#[cfg(unix)]` shims in `hlx-backend-tex` may use `unsafe`, with `#![deny(unsafe_op_in_unsafe_fn)]` and a `// SAFETY:` comment on every `unsafe` block.
2. **Zero Panics on Input:** Never use `.unwrap()` or `.expect()` in library code (tests only). Malformed LaTeX, invalid UTF-8 ranges, missing files, or corrupt PDFs must return typed `thiserror` errors or `Diagnostic`s.
3. **Determinism:** Never read wall-clock time or OS randomness inside core crates (`hlx-scene`, `hlx-pdf-inc`, `hlx-backend`). Canonicalize `-0.0` floats before hashing. Identical inputs must produce byte-identical PDFs.
4. **Stay in Scope:** Implement only what your assigned `TXX` spec requires; respect its **Non-Goals / Out of Scope** section.

## Required Verification Before Opening a PR
Run all of these and ensure exit code `0`:
```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo check -p hlx-vfs -p hlx-span -p hlx-scene -p hlx-spatial -p hlx-pdf-inc --target wasm32-unknown-unknown
```
For PDF tasks (`T06`, `T07`, `T10`, `T12`), also activate the `hlx-pdf-verify` skill and validate generated PDFs with `qpdf --check`.
