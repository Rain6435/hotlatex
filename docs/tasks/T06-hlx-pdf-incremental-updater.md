# T06: ISO 32000-2 §7.5.6 Incremental PDF Updater (`hlx-pdf-inc` Part 2)

- **Milestone:** M2 — ISO 32000-2 Incremental PDF Engine & Standards Compliance
- **Crate(s):** `hlx-pdf-inc`
- **Depends On:** T05
- **Labels:** `milestone:2`, `crate:hlx-pdf-inc`, `pdf-spec`, `priority:critical`

---

## 1. Objective & Architectural Role

Implement the core **ISO 32000-2 §7.5.6 Append-Only Incremental PDF Engine (`IncrementalPdfSession`)**. Given a `DocumentDiff` (from `hlx-scene`), this module serializes **only the changed/added PDF objects**, appends a delta **Cross-Reference Stream (`/Type /XRef`)** chained via `/Prev`, and returns the exact appended byte slice (`RevisionPatch`)—eliminating full-PDF regeneration on every keystroke.

---

## 2. Detailed Functional Specification

### 2.1 Content Stream Lowering (`PageScene → PDF Content Stream`)
Implement a deterministic lowering pass from `hlx-scene::PageScene` to a Flate-compressed PDF content stream:
- Apply coordinate conversion from top-left Y-down (`PageScene`) to bottom-left Y-up (`PDF User Space`, `y_pdf = page_height - y_scene`).
- Emit clean PDF graphics operators via `pdf_writer::Content`:
  - `GlyphRun`: `BT` … `Tf` (font + size), `rg`/`RG`/`k` (color), `Tm` (text matrix), `TJ` (kerning/glyph positioning array with 2-byte big-endian Identity-H GID hex strings) … `ET`.
  - `Path`: `q` … `m`, `l`, `c`, `h`, stroke width (`w`), cap (`J`), join (`j`), dash (`d`), fill/stroke (`f`, `f*`, `S`, `B`, `B*`) … `Q`.
  - `Image`: `q` … `cm` (affine placement matrix), `/Im<id> Do` … `Q`.
  - `Group`: `q` … `cm`, optional clip (`W n`), optional ExtGState opacity (`/GS<alpha> gs`), recursively emit children … `Q`.
  - `LinkAnnotation`: Emit indirect `/Annot` (`/Subtype /Link`) dictionaries referenced from the page's `/Annots` array (internal `/Dest` pointing to target leaf `/Page` ref, or `/A << /S /URI /URI (...) >>`).

### 2.2 Pure Cross-Reference Stream Protocol (ISO 32000-2 §7.5.8)
**Strict Interoperability Rule:** Never mix classic ASCII `xref` tables with `/Type /XRef` streams across `/Prev` chains. `IncrementalPdfSession` must use **pure Cross-Reference Streams** for Revision 0 and all subsequent revisions:
- **Header (Revision 0 only):** `%PDF-1.7\n%âãÏÓ\n` (or `%PDF-2.0\n%âãÏÓ\n` configurable via `PdfVersion`, with the 4 high-bit binary comment bytes per §7.5.2).
- **Revision $k$ layout (appended strictly after previous `%%EOF\n`):**
  1. Only newly allocated or modified indirect objects (`N 0 obj ... endobj`), tracking the exact absolute byte offset of each emitted object from byte 0 of the document.
  2. One new `/Type /XRef` stream object (allocated its own fresh `xref_ref`) containing:
     - `/Size`: current `ObjIdAllocator::next_id()`
     - `/Root`: stable Catalog `Ref`
     - `/Prev`: exact byte offset of revision $k-1$'s `/XRef` object (omitted on Revision 0)
     - `/ID`: `[<creation_id_16_bytes> <revision_k_hash_16_bytes>]` (deterministic, derived from document creation seed & revision hash)
     - `/W [1 <offset_width> 1]` (or `[1 4 2]` / `[1 8 2]` supporting files > 4 GB cleanly)
     - `/Index [first_1 count_1 first_2 count_2 ...]` listing **only the non-contiguous subsections of objects written in Revision $k$** (plus `0 1` on Revision 0 and the `xref_ref` itself!).
     - Flate-compressed binary xref entries (`type = 1`, big-endian byte offset, generation `0`).
  3. `startxref\n<byte_offset_of_xref_ref>\n%%EOF\n`.

### 2.3 `IncrementalPdfSession` Public API
- `new(version: PdfVersion, doc_seed: [u8; 16]) -> Self`
- `initialize(&mut self, doc: &DocumentScene, resources: &ResourceRegistry) -> Result<RevisionPatch, PdfError>`
  - Emits Revision 0 (Catalog, Balanced Page Tree, initial Fonts/Images, initial Pages, initial `/XRef` stream).
- `apply_diff(&mut self, diff: &DocumentDiff, doc: &DocumentScene, resources: &ResourceRegistry) -> Result<Option<RevisionPatch>, PdfError>`
  - If `diff` has zero PDF-affecting changes, returns `Ok(None)` without growing the file.
  - Emits any newly introduced Fonts/Images once via `LiveFontRegistry` / `LiveImageRegistry`.
  - Updates `BalancedPageTree` for modified/inserted/removed pages.
  - Appends only dirty objects + delta `/XRef` stream and returns `RevisionPatch { revision: u64, base_byte_offset: u64, appended_bytes: Vec<u8>, dirty_pages: Vec<u32> }`.
- `full_bytes(&self) -> &[u8]` — current full valid PDF bytes (base + all appended revisions).
- `revision_count(&self) -> u64` & `dead_byte_estimate(&self) -> usize` — allows `hlx-engine` to trigger compaction (`T07`) when dead bytes exceed a configured threshold (e.g., > 50 revisions or > 2× live size).

### 2.4 Security & Determinism Guarantees
- Dictionary keys emitted in deterministic order; never call system clocks or RNG inside `IncrementalPdfSession` (caller supplies timestamps/seeds).
- Provide an internal verification helper `verify_xref_chain(bytes: &[u8])` that parses `/Prev` chains with a hard cycle guard (`MAX_REVISIONS = 10_000`) and verifies all byte offsets resolve to valid `N 0 obj` headers.

---

## 3. Edge Cases & Constraints
- **Byte offset precision:** Every appended revision's offsets are **absolute from byte 0 of the entire PDF**, not relative to the start of the patch. Off-by-one byte offset bugs will corrupt the PDF—test rigorously!
- **Page deletions:** Deleting a page removes it from its parent `/Pages /Kids` array and updates `/Count`; the old leaf object remains inert in prior bytes until compaction.
- **Multiple edits to the same page:** Editing page 5 ten times in a row must produce 10 valid `/Prev`-chained revisions where every PDF reader renders revision 10's content for page 5.
- **Zero `unsafe` & WASM-compatible.**

---

## 4. Non-Goals / Out of Scope
- Do **not** implement font subsetting, XMP metadata, or PDF/A-4 / PDF/UA-2 tagging here (that is `T07`).
- Do **not** implement rasterization here (that is `T11`).

---

## 5. Acceptance Criteria & Verification
1. **Patch size & latency budget:** On a 100-page `DocumentScene`, modify 1 paragraph on page 50 and call `apply_diff`:
   - Assert `RevisionPatch.appended_bytes.len() < 15_000` (15 KB).
   - Assert `apply_diff` executes in **< 5 ms** in release mode.
2. **External validator conformance (`qpdf --check`):** Write tests (run in CI where `qpdf` is installed) that execute:
   - Revision 0 (initial 20-page doc)
   - Revision 1 (edit page 10)
   - Revision 2 (insert page at index 5)
   - Revision 3 (delete page at index 15)
   - Revision 4 (introduce a new Unicode glyph not used in Revision 0)
   - Revision 5 (add a new font & image)
   Assert `qpdf --check` exits `0` with zero warnings/errors after **every single revision**, and `hayro-syntax` parses the exact expected page count and content streams.
3. **Determinism test:** Replaying identical `DocumentScene` + `DocumentDiff` sequences twice produces byte-for-byte identical PDFs.
4. `cargo test -p hlx-pdf-inc` passes with zero warnings.
