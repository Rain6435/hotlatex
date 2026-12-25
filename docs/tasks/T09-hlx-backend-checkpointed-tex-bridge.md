# T09: Checkpointed TeX Bridge Backend (`hlx-backend-tex` — Track 2 Full LaTeX Compatibility)

- **Milestone:** M3 — Pluggable Compiler Backends (Dual-Track)
- **Crate(s):** `hlx-backend-tex`
- **Depends On:** T08
- **Labels:** `milestone:3`, `crate:hlx-backend-tex`, `compiler`, `unix`

---

## 1. Objective & Architectural Role

Implement **Track 2 (`CheckpointedTexBackend`)** conforming to `hlx-backend::CompilerBackend`, enabling **100% compatibility with real-world LaTeX documents** (IEEE/ACM/arXiv templates, TikZ, PGFPlots, Beamer, BibLaTeX) while preserving hot-reload speed via **process-level copy-on-write (`fork()`) memory snapshots** and **XDV-to-`PageScene` streaming translation**.

Modeled directly on **TeXpresso's proven client-server snapshot protocol** (`OPEN`, `READ -> FORK`, `SEEN`, `CHLD`, `SPIC`/`GPIC`, `FLSH`), this crate runs on Unix (Linux/macOS) behind `#[cfg(unix)]` (returning `BackendError::UnsupportedPlatform` on non-Unix targets).

---

## 2. Detailed Functional Specification

### 2.1 Wire Protocol & Snapshot Coordinator (`SnapshotCoordinator`)
Implement the binary IPC protocol over a Unix domain socketpair (`SCM_RIGHTS` for passing child socket FDs) between our Rust driver (`hlx-backend-tex`) and a checkpointable XeTeX/Tectonic worker process (e.g., `texpresso-xetex` or an embedded `tectonic` worker shim):
- **Handshake:** Exchange protocol version magic (`HLXTEX01` or TeXpresso-compatible `TEXPRESSOS01` / `TEXPRESSOC01` so existing `texpresso-xetex` binaries can be used immediately as a worker!).
- **Client → Server Messages:**
  - `OPEN(path, mode, file_id) -> DONE | PASS`: Serve reads from `hlx-vfs` overlays first (falling back to TeX Live / bundle); capture writes (`.xdv`, `.synctex`, `.aux`, `.log`) in memory buffers.
  - `READ(file_id, max_len) -> READ(bytes) | FORK`: Return buffered bytes from `hlx-vfs`, or instruct the worker to `fork()` a checkpoint before consuming further input!
  - `SEEN(file_id, byte_pos)`: Worker acknowledges exact input byte offset observed. **Critical invariant:** A snapshot is valid for an edit at `(file_id, edit_offset)` if and only if for every file read by that snapshot, `seen_pos <= edit_offset` (and no other read file's `ContentHash` changed).
  - `CHLD(pid, aux_fd) -> DONE`: Register newly forked child snapshot process and its dedicated Unix socket FD.
  - `WRIT(file_id, bytes) -> DONE`, `SEEK(file_id, pos) -> DONE`, `CLOS(file_id) -> DONE`.
  - `SPIC(path, kind, page, bounds[4])` / `GPIC(path, kind, page) -> bounds[4] | PASS`: Cache external image/PDF bounding boxes keyed by `(path, content_hash, kind, page)` to avoid rescanning graphics on incremental runs.
- **Server → Client Messages:**
  - `FLSH`: Instruct active worker to flush read-ahead buffers when VFS changes.

### 2.2 Logarithmic Snapshot Retention Policy
- Maintain a **Preamble Snapshot** immediately after `\begin{document}` (never evicted unless preamble lines change—eliminating 60–80% of compile overhead permanently!).
- Maintain **Logarithmic Body Snapshots** across pages/input byte offsets ($O(\log N)$ live sleeping processes, e.g., capped at `max_snapshots = 16`).
- On `notify_vfs_change`:
  1. Compute earliest invalidated `(FileId, byte_offset)`.
  2. Send `SIGTERM` (and `waitpid` to prevent zombies!) to all snapshots whose `SEEN` watermark violates the edit.
  3. Resume the **latest surviving snapshot** before the edit; if none survive (e.g. preamble edited), spawn a fresh root worker.
- Guarantee **zero orphan/zombie processes** via `Drop` cleanup (and `PR_SET_PDEATHSIG` on Linux).

### 2.3 Streaming XDV-to-`PageScene` Translator (`xdv_to_scene`)
Instead of running `xdvipdfmx` to emit a monolithic PDF, intercept the worker's `.xdv` output stream page-by-page (`BOP` … `EOP` opcodes):
- Parse standard DVI opcodes (`set_char`, `set1..4`, `put1..4`, `set_rule`, `right1..4`, `w/x/y/z`, `down1..4`, `push`, `pop`, `fnt_def`, `fnt_num`, `xxx1..4` specials) AND XeTeX XDV extensions (`define_native_font`, `set_glyph_array`, `set_glyph_string`, `pic_file`, `pdf_box`).
- Convert each shipped-out XDV page immediately into an `hlx-scene::PageScene` (`GlyphRun`s, `Path`s for rules & `pdf:literal` / TikZ specials, `Image`s for `pic_file`, `LinkAnnotation`s for `pdf:ann` specials) and register native OpenType fonts in `ResourceRegistry`.
- Emit pages incrementally as soon as `EOP` arrives—enabling immediate viewport rendering even before the rest of the document finishes!

### 2.4 Streaming SyncTeX-to-`SpanId` Correlation
- Ingest the worker's in-memory `.synctex` stream (`Input:`, `{page`, `[h,v:W,H,D`, `(h,v:W,H,D`, `x`, `k`, `g`, `$` records) per page as each sheet closes (`}`), **without waiting for `<Postamble>`**.
- Correlate each XDV `GlyphRun`/box coordinate with the nearest SyncTeX node on that sheet, resolve `(input_tag, line, col)` to `hlx-span::SpanId`, and attach it directly to the emitted `PageScene` items.

---

## 3. Edge Cases & Constraints
- **Worker crash / syntax error:** If the TeX worker hits an error (`! Undefined control sequence`), capture structured diagnostics from the intercepted `.log` stream (file, line, message), keep the last valid snapshot alive before the error, and never crash the host process.
- **Non-Unix portability:** Gate all `fork()`/`SCM_RIGHTS`/`SIGTERM` code under `#[cfg(unix)]` with minimal, well-documented `unsafe` blocks (`// SAFETY:` comments required); non-Unix builds compile cleanly with stub returning `BackendError::UnsupportedPlatform`.
- **Mock worker for deterministic CI:** Because CI runners may not have a full TeX Live + `texpresso-xetex` binary installed, implement an in-repo **Mock Snapshot Worker binary** (`tests/mock_tex_worker.rs`) that speaks the exact Unix socket protocol, performs real `fork()` checkpoints, emits real XDV + SyncTeX streams, and tests rollback/eviction/zombie-cleanup in CI!

---

## 4. Non-Goals / Out of Scope
- Do **not** bundle a 4 GB TeX Live distribution inside the repo (worker binary path and bundle provider are configurable).
- Do **not** support Windows native `fork()` (Windows users use Track 1 `hlx-backend` or WSL).

---

## 5. Acceptance Criteria & Verification
1. **Protocol & Snapshot Rollback Test (Mock Worker in CI):**
   - Spawn mock worker, compile a 20-page document, verify Preamble + logarithmic snapshots are created (`<= max_snapshots`).
   - Edit page 15; verify snapshots > page 15 are killed and reaped (zero zombies), snapshot before page 15 is resumed, and pages 1–14 are **not** re-executed.
   - Edit preamble (line 2); verify all snapshots are invalidated and root worker restarts cleanly.
2. **XDV-to-`PageScene` Unit Tests:** Parse real/fixture XDV byte streams containing native fonts, glyph arrays, rules, and color/PDF specials; assert exact `PageScene` geometry and `GlyphRun`s.
3. **Streaming SyncTeX Test:** Feed a partial SyncTeX stream (missing `<Postamble>`) for pages 1–3; assert pages 1–3 receive accurate `SpanId`s without failing on missing postamble.
4. **Optional Real-TeX Integration Test (`#[ignore]` unless `HLX_XETEX_BIN` is set):** Compile a real multi-page LaTeX paper with `amsmath` and verify incremental rollback and `PageScene` output.
5. `cargo test -p hlx-backend-tex` passes with zero warnings.
