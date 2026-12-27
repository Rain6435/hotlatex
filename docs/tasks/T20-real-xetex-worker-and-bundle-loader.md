# T20: Real Checkpointed XeTeX / Tectonic Worker Integration & TeX Bundle Loader (`hlx-backend-tex` — Milestone 6A)

- **Milestone:** M6 — Production LaTeX Parity (Deep Pure-Rust Engine & Real XeTeX/Tectonic Worker)
- **Crate(s):** `crates/hlx-backend-tex`
- **Depends On:** T09, T16
- **Labels:** `milestone:6`, `track:6a`, `crate:hlx-backend-tex`, `compiler`, `unix`, `priority:critical`

---

## 1. Objective & Architectural Role

`T09` built and verified the `CheckpointedTexBackend` IPC protocol, logarithmic `fork()` snapshot manager, and XDV/SyncTeX streaming pipeline against an in-repo mock worker.

This task wires `hlx-backend-tex` to **real external XeTeX / TeXpresso / Tectonic worker binaries and real TeX Live / bundle asset trees**, adding real `SPIC`/`GPIC` image & embedded-PDF dimension probing, `kpathsea` / content-addressed bundle file lookup, and clean diagnostics when a worker or package is missing.

---

## 2. Detailed Functional Specification

### 2.1 Worker Discovery & Launch Adapter (`WorkerLauncher`)
- Support explicit `TexWorkerConfig::worker_binary: Option<PathBuf>`, falling back to automatic discovery:
  1. `HLX_XETEX_BIN` environment variable.
  2. `texpresso-xetex` on `PATH` (exact TeXpresso protocol compatibility!).
  3. Sibling binary next to `hlx` executable.
- `HandshakeMode::TeXpresso` (default) speaks the wire format of real `texpresso-xetex` binaries: `worker_args -texpresso <root>`, socket in `TEXPRESSO_FD`, messages as in TeXpresso's `sprotocol.c`. `HandshakeMode::HlxTex` is the native protocol.
- For native workers, pass clean environment/arguments (`.fmt` search paths, `TEXINPUTS`, `TEXMFCNF`, non-interactive mode, `-synctex=1`). Validate the handshake (`TEXPRESSOS01` / `TEXPRESSOC01`) with a configurable startup timeout (default `60 s`, because a TeXpresso worker builds its LaTeX format before the first handshake) so misconfigured binaries fail fast with an actionable `BackendError::WorkerHandshakeFailed`.

### 2.2 Real TeX Asset & Bundle Resolution (`TexAssetResolver`)
When the worker sends `OPEN(path, "r", file_id)`:
1. First check **`hlx-vfs`** in-memory dirty overlays and mounted project files (so unsaved editor changes ALWAYS win!).
2. Next check any configured **`hlx-vfs::BundleProvider`** (content-addressed TeX Live bundles, e.g., Tectonic/Eddocu-style bundle index).
3. Finally, if `allow_system_tex_search = true`, resolve via a cached `kpathsea` / `kpsewhich` (or indexed `texmf-dist` `ls-R` database parser in pure Rust—avoiding per-file subprocess spawning!).
4. Return `PASS` cleanly when a file is not found so TeX's own missing-package error handler runs and surfaces a structured diagnostic.

### 2.3 Real `SPIC` / `GPIC` Media & PDF Bounding-Box Probing
Implement actual media dimension probing inside `hlx-backend-tex` (replacing any stubbed probe):
- **PNG / JPEG:** Parse header dimensions + DPI cleanly in pure Rust (zero `unsafe`).
- **Embedded PDF figures (`.pdf` via `\includegraphics[page=k]{fig.pdf}`):** Parse `/MediaBox` / `/CropBox` of page `k` via `hayro-syntax` (bounded, cycle-guarded) and cache `(path, content_hash, kind, page) -> [x0, y0, x1, y1]` in the `SPIC`/`GPIC` table!
- Automatically invalidate cached bounds whenever the image/PDF file's `ContentHash` changes in `hlx-vfs`.

### 2.4 Auxiliary Convergence (`.aux` / `.toc` / `.bbl`) Across Snapshot Rollbacks
- Persist the latest converged `.aux` / `.toc` / `.bbl` buffers inside `SnapshotCoordinator` across `compile_viewport` and `converge_background` passes so fast-path viewport compiles reuse valid cross-reference labels immediately, while `converge_background` detects `.aux` `ContentHash` changes and runs up to 5 convergence passes automatically!

---

## 3. Edge Cases & Constraints
- **Missing worker binary:** Return a clear, helpful `BackendError::WorkerNotFound { searched_paths }` with install guidance (`texpresso-xetex` / `HLX_XETEX_BIN`).
- **Cross-platform gating:** All Unix process/socket logic stays behind `#[cfg(unix)]`; `ls-R` index parser & `SPIC`/`GPIC` PNG/JPEG/PDF probing are pure Rust (`#![forbid(unsafe_code)]` in those submodules) and testable on every platform.
- **Zero zombie processes:** Verify `waitpid` reaping on handshake timeout, worker crash, and `Drop`.

---

## 4. Non-Goals / Out of Scope
- Do **not** bundle a TeX Live installation or compile C++ XeTeX inside `cargo build`.

---

## 5. Acceptance Criteria & Verification
1. **`ls-R` index parser & 3-tier `OPEN` resolution tests:** Verify `hlx-vfs` overlay overrides bundle & `ls-R` system paths; verify missing files return `PASS`.
2. **Real `SPIC`/`GPIC` media probing tests:** Probe real PNG, JPEG, and multi-page PDF fixtures (via `hayro-syntax`) and verify exact `[x0, y0, x1, y1]` bounds, cache hits, and invalidation on `ContentHash` change.
3. **`.aux` convergence test (mock worker):** Verify a 2-pass `\ref` convergence updates `.aux` in memory and stabilizes with `converged = true`.
4. **Handshake timeout & crash cleanup test:** Spawn a dummy non-protocol binary → verify `WorkerHandshakeFailed` within timeout with zero zombie processes.
5. **Real-worker integration test (`#[ignore]` unless `HLX_XETEX_BIN` is set):** Compile a real multi-page LaTeX document with `amsmath` and verify incremental rollback and `qpdf --check` on the resulting `hlx-pdf-inc` output.
6. **Workspace checks:** `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, and `cargo test --workspace` all exit `0`.
