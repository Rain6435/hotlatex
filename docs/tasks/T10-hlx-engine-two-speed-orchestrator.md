# T10: Two-Speed Hot-Reload Orchestrator (`hlx-engine`)

- **Milestone:** M4 — Orchestrator, Incremental Renderer & Embeddable C FFI SDK
- **Crate(s):** `hlx-engine`
- **Depends On:** T04, T06, T08
- **Labels:** `milestone:4`, `crate:hlx-engine`, `architecture`, `priority:critical`

---

## 1. Objective & Architectural Role

Build **`hlx-engine`**, the top-level stateful orchestrator that wires together `hlx-vfs`, `hlx-span`, `hlx-scene`, `hlx-spatial`, `hlx-pdf-inc`, and any `CompilerBackend` into a cohesive **Two-Speed Reactive Hot-Reload Pipeline**:
- **Fast Path (Viewport-First):** Immediately compiles up to the user's visible `viewport_page`, updates `DocumentSpatialIndex`, appends an ISO 32000-2 §7.5.6 `RevisionPatch`, and emits an `EngineEvent::ViewportUpdated` within milliseconds—canceling any stale in-flight compile on new keystrokes.
- **Background Convergence Path:** Debounced async pass that completes all remaining pages, converges cross-references/TOC/floats, emits incremental patches only for pages that actually changed, and triggers automatic PDF compaction when dead bytes exceed policy limits.

---

## 2. Detailed Functional Specification

### 2.1 Engine Configuration (`EngineConfig`)
- `backend_kind`: `RustIncremental` (default) or `CheckpointedTex(TexWorkerConfig)` (Unix).
- `pdf_version`: `Pdf17` | `Pdf20`.
- `compaction_policy`: `max_revisions: u64` (default `50`), `max_dead_byte_ratio: f32` (default `2.0`).
- `debounce_ms`: Background convergence debounce delay (default `150 ms`).
- `dirty_rect_padding_pt`: Default `2.0 pt`.

### 2.2 Public Engine Session API (`HotLatexEngine`)
1. **Document Lifecycle:**
   - `new(config: EngineConfig) -> Result<Self, EngineError>`
   - `mount_file(path, bytes) -> Result<FileId, EngineError>`
   - `open_root(path) -> Result<InitialBuild, EngineError>`
     - Runs initial compile, builds `DocumentSpatialIndex`, initializes `IncrementalPdfSession` (Revision 0), and returns initial PDF bytes + page count + diagnostics.
2. **Live Editing & Viewport Control:**
   - `set_viewport(visible_pages: RangeInclusive<u32>)` — tells the scheduler which page(s) have highest priority.
   - `apply_edit(file_id, byte_range: Range<usize>, replacement: &str) -> Result<EditTicket, EngineError>`:
     - Applies edit to `hlx-vfs` and `hlx-span`.
     - Immediately signals the active `CancelToken` to abort any stale in-flight compile.
     - Schedules the Fast Path (synchronously via `compile_viewport_now()` for deterministic/single-threaded/WASM hosts, or on a dedicated worker thread for non-blocking native hosts).
3. **Event / Patch Polling (`poll_events` / callback subscription):**
   Emit structured `EngineEvent`s:
   - `ViewportUpdated { revision: u64, patch: RevisionPatch, dirty_rects: Vec<(u32, Vec<Rect>)>, diagnostics: Vec<Diagnostic>, latency_ms: f32 }`
   - `BackgroundConverged { revision: u64, patch: Option<RevisionPatch>, dirty_rects: Vec<(u32, Vec<Rect>)>, page_count: u32, converged: bool }`
   - `SessionCompacted { new_full_pdf_len: usize, reclaimed_bytes: usize }`
   - `DiagnosticsUpdated { diagnostics: Vec<Diagnostic> }`
4. **Live Location Queries (Always Available, Lock-Free / Low-Contention):**
   - `forward_sync(file_id, line: u32, col: u32) -> Vec<PdfLocation>`
   - `backward_sync(page_index: u32, x_pt: f64, y_pt: f64) -> Option<SourceHit>`
   - **Invariant:** Location queries must work immediately on the latest completed `DocumentSpatialIndex` without blocking on a background convergence pass!
5. **PDF Access & Final Export:**
   - `current_pdf_bytes() -> &[u8]` (live session PDF with all appended revisions).
   - `export_pdf(config: ExportConfig) -> Result<Vec<u8>, EngineError>` (runs `hlx-pdf-inc::Compactor` for clean `StandardPdf20` / `PdfA4` / `PdfUA2` output).

### 2.3 Cancellation, Coalescing & Compaction Policy
- **Edit Coalescing:** If 10 keystrokes arrive within 5 ms while a compile is starting, coalesce them into a single VFS revision before invoking the backend—never build a backlog queue of 10 stale compiles.
- **Compaction Trigger:** After applying a `RevisionPatch`, check `session.revision_count() >= max_revisions` or `dead_byte_ratio >= max_dead_byte_ratio`. If triggered, run `compact_in_place` during idle time (never on the critical keystroke hot path) and emit `EngineEvent::SessionCompacted`.

---

## 3. Edge Cases & Constraints
- **Deterministic single-threaded mode:** Provide a synchronous `step_sync()` / `drive_to_convergence()` mode alongside the threaded worker mode so unit tests, benchmarks, and WASM hosts can run deterministically without OS threads.
- **Error recovery:** If an edit introduces a fatal LaTeX error that prevents producing a new `PageScene`, preserve the previous valid PDF revision and `DocumentSpatialIndex` (never corrupt or blank out the viewer!) and emit `DiagnosticsUpdated`.
- **Zero `unsafe`.**

---

## 4. Non-Goals / Out of Scope
- Do **not** couple `hlx-engine` to any UI toolkit (SDL, GTK, Electron, etc.) or network protocol (WebSockets/HTTP); `hlx-engine` is a pure embeddable library.

---

## 5. Acceptance Criteria & Verification
1. **End-to-end hot-reload integration test:**
   - Open a 30-page LaTeX document (`RustIncrementalBackend`), verify Revision 0 PDF passes `qpdf --check`.
   - Set viewport to page 20, apply 5 rapid edits on page 20; verify edit coalescing, sub-25 ms fast-path `ViewportUpdated` event, incremental `RevisionPatch` (< 15 KB), and accurate `DirtyRect`s on page 20.
   - Verify `forward_sync` and `backward_sync` reflect the new edited text coordinates immediately.
2. **Error preservation test:** Insert broken syntax on page 20; assert `current_pdf_bytes()` remains a valid PDF, `DiagnosticsUpdated` reports the exact error span, and fixing the syntax immediately resumes incremental updates.
3. **Auto-compaction test:** Set `max_revisions = 5`, apply 6 sequential edits; assert `SessionCompacted` fires and `current_pdf_bytes()` resets to 1 `%%EOF` marker while remaining valid under `qpdf --check`.
4. `cargo test -p hlx-engine` passes with zero warnings.
