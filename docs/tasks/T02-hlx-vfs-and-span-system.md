# T02: Virtual Filesystem (`hlx-vfs`) & Stable Source Span System (`hlx-span`)

- **Milestone:** M1 — Core Infrastructure, Scene IR & Spatial Index
- **Crate(s):** `hlx-vfs`, `hlx-span`
- **Depends On:** T01
- **Labels:** `milestone:1`, `crate:hlx-vfs`, `crate:hlx-span`

---

## 1. Objective & Architectural Role

Implement the two foundational input crates of `hotlatex`:
1. **`hlx-vfs`**: Provides a deterministic, in-memory-first Virtual Filesystem so the engine never depends on disk saves during live typing, tracks exact file read dependencies, and supports content-addressed TeX package bundles (modeled on Tectonic/Eddocu).
2. **`hlx-span`**: Provides fast bidirectional `(byte_offset) ↔ (line, col)` translation and **stable, locally-reassigned `SpanId`s** (modeled on Typst's span numbering) so inserting text on line 1 does **not** invalidate cached layout results for lines 50–500.

---

## 2. Detailed Functional Specification

### 2.1 `hlx-vfs` Specification
1. **Identifiers & Versioning:**
   - Define `FileId(u32)` (compact, copyable handle mapped bidirectionally to normalized virtual paths like `main.tex`, `chapters/intro.tex`).
   - Define `FileRevision(u64)` monotonically incremented on every mutation of a file.
   - Define `ContentHash([u8; 32])` computed via `blake3` over file bytes.
2. **Overlay & Backing Store Architecture:**
   - Implement `Vfs` with a 3-tier resolution order:
     1. **In-memory dirty overlays** (unsaved editor buffers applied via incremental text edits or full replacement).
     2. **Mounted project files** (explicitly registered or lazily loaded via a pluggable `FileProvider` trait so WASM/embedded hosts don't require `std::fs`).
     3. **Read-only content-addressed package bundles** via a `BundleProvider` trait (resolves virtual package paths like `amsmath.sty` by hash/index without touching disk).
3. **Incremental Text Edits:**
   - Support `apply_edit(file_id, byte_range: Range<usize>, replacement: &str) -> Result<EditSummary, VfsError>`.
   - `EditSummary` must return: old/new `FileRevision`, old/new `ContentHash`, `byte_delta: isize`, and the affected byte range.
   - If the edit is a no-op (resulting bytes identical), do **not** bump `FileRevision` or mark the file dirty.
4. **Dependency Tracking:**
   - Provide a `DependencyRecorder` wrapper around `Vfs` reads that records every `(FileId, ContentHash)` accessed during a compilation pass so the orchestrator knows precisely which files invalidate which cached artifacts.
5. **Path Normalization & Security:**
   - Normalize all paths to POSIX-style canonical relative paths; reject path traversal (`..` escaping workspace root) with `VfsError::PathTraversal`.

### 2.2 `hlx-span` Specification
1. **Why Raw Byte Offsets Fail Incremental Compilation:**
   - If layout nodes store `(FileId, start_byte, end_byte)`, typing 1 character at byte 10 shifts the byte range of every subsequent paragraph in the file, causing 100% cache misses in memoized layout.
2. **Stable `SpanId` Design:**
   - Define `SpanId(u64)` packing `(FileId: 20 bits, NodeNumber: 44 bits)` (with reserved `SpanId::DETACHED = 0` for synthetic/generated nodes).
   - Implement `SpanTable` per `FileId` that maps `SpanId ↔ ByteRange` using a hierarchical numbering scheme:
     - When a file is initially indexed, distribute `NodeNumber`s with wide gaps across the 44-bit space (e.g., evenly spaced within `[1, 2^44 - 1]`) in pre-order traversal order so `SpanId` ordering preserves source document order.
     - When an incremental edit modifies a localized subtree, **reassign `SpanId`s only inside the modified range** by subdividing the numeric gap between the left and right unchanged sibling `SpanId`s.
     - Only if a numeric gap is completely exhausted (extremely deep repeated edits in the exact same spot) fall back to local re-spacing of the smallest enclosing ancestor range.
3. **Fast Line/Column Mapping (`LineIndex`):**
   - Implement `LineIndex` supporting incremental updates on `(byte_range, replacement)` in $O(\log L + \Delta L)$ or fast line-offset patching.
   - Support UTF-8 byte offset ↔ `(line: u32, col_utf8: u32, col_utf16: u32)` conversions (UTF-16 columns are essential for LSP / Monaco / VS Code / C FFI editors).
   - Provide `SourceLocation { file_id, line, col_utf8, col_utf16, byte_offset }`.

---

## 3. Edge Cases & Constraints
- **UTF-8 boundaries:** `apply_edit` must validate that `byte_range.start` and `byte_range.end` fall on valid UTF-8 char boundaries and within file length; return `VfsError::InvalidByteRange` instead of panicking.
- **Line endings:** Handle `\n`, `\r\n`, and mixed line endings accurately in `LineIndex`.
- **Empty files & EOF positions:** Querying line/col at `byte_offset == file_len` (cursor at EOF) must succeed cleanly.
- **Thread safety:** Read snapshots of `Vfs` and `SpanTable` must be cheaply cloneable (`Arc`-backed or copy-on-write) so background convergence threads can read revision $R$ while the foreground thread applies edits for revision $R+1$.
- **Zero `unsafe`:** Both crates must compile with `#![forbid(unsafe_code)]` and target `wasm32-unknown-unknown`.

---

## 4. Non-Goals / Out of Scope
- Do **not** implement LaTeX parsing here (that belongs in `T08`). `hlx-span` only manages the numbering allocator, `SpanTable`, and `LineIndex`.
- Do **not** implement OS filesystem watchers (`notify`); host applications push edits into `Vfs`.

---

## 5. Acceptance Criteria & Verification
1. **Stability test:** Given a 1,000-node document, insert 50 characters inside node #5 and re-allocate only node #5's subtree. Assert that 100% of `SpanId`s for nodes #6–#1000 remain **bit-for-bit identical**, while their resolved `ByteRange`s shift by `+50`.
2. **Gap exhaustion test:** Repeatedly insert 100 consecutive nodes between two adjacent `SpanId`s until the numeric gap exhausts; assert graceful local re-spacing with strictly monotonic ordering preserved.
3. **UTF-8 & CRLF fuzz/property tests:** Verify `byte_offset -> (line, col) -> byte_offset` round-trips across ASCII, multi-byte Unicode (CJK, math symbols, emoji), and `\r\n` sequences.
4. **VFS tests:** Verify overlay precedence over backing store, no-op edit non-invalidation, path traversal rejection, and `DependencyRecorder` accuracy.
5. `cargo test -p hlx-vfs -p hlx-span` and `wasm32-unknown-unknown` check pass with zero warnings.
