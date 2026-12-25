# T05: Balanced PDF Page Tree & Two-Mode Font Registry (`hlx-pdf-inc` Part 1)

- **Milestone:** M2 — ISO 32000-2 Incremental PDF Engine & Standards Compliance
- **Crate(s):** `hlx-pdf-inc`
- **Depends On:** T03
- **Labels:** `milestone:2`, `crate:hlx-pdf-inc`, `pdf-spec`

---

## 1. Objective & Architectural Role

Implement the two critical structural foundations required for **ISO 32000-2 compliant incremental PDF updates** inside `hlx-pdf-inc`:
1. **Balanced PDF `/Pages` Tree Manager (ISO 32000-2 §7.7.3):** Prevents $O(N)$ rewrites of a giant flat `/Kids` array when inserting, deleting, or replacing pages in large documents by maintaining a balanced B-tree of `/Pages` intermediate nodes (branching factor 8–16), guaranteeing $O(\log N)$ dirty PDF objects per structural change.
2. **Two-Mode Font Registry (ISO 32000-2 §9.6–9.10):** Solves the **Incremental Font Subsetting Trap**—ensuring that typing a new glyph/ligature on page 40 during a live session never forces re-subsetting or re-embedding a font, while simultaneously tracking exact glyph usage for clean subsetting on final export (`T07`).

---

## 2. Detailed Functional Specification

### 2.1 Indirect Object ID Allocator (`ObjIdAllocator`)
- Monotonically allocates PDF indirect object numbers (`pdf_writer::Ref` starting at `1`, reserving `0` as the free-list head per ISO 32000-2 §7.5.4).
- Tracks highest allocated ID so every incremental revision trailer emits an accurate `/Size = max_obj_id + 1`.
- Never reuses freed object numbers during a live session (keeping generation `0` throughout to avoid reader bugs with non-zero generations).

### 2.2 Balanced `/Pages` Tree (`BalancedPageTree`)
- **Structure:** B-tree with configurable branching factor `B` (default `min_children = 4`, `max_children = 16`).
- **Node types:**
  - `PagesBranch { obj_ref: Ref, parent: Option<Ref>, children: Vec<PageTreeNode>, total_page_count: u32, dirty: bool }`
  - `PageLeaf { obj_ref: Ref, content_ref: Ref, parent: Ref, page_index: u32, dirty: bool }`
- **Supported Operations (all returning the minimal set of dirty `Ref`s to emit in the next incremental revision):**
  1. `build_initial(page_count: usize, alloc: &mut ObjIdAllocator)` — builds a balanced tree bottom-up.
  2. `replace_page_content(page_index: usize, new_content_ref: Ref)` — **Important optimization:** replacing a page's content stream only marks the `PageLeaf` (and its new content stream) dirty—**0 `/Pages` ancestor nodes need to be rewritten** because `/Count` and `/Kids` did not change!
  3. `insert_page(page_index: usize, alloc: &mut ObjIdAllocator)` — inserts a new `PageLeaf`, splits overflowing `/Pages` nodes (propagating up to root if needed), updates `/Count` along the root-to-leaf path, and marks only the $O(\log_B N)$ affected nodes dirty.
  4. `remove_page(page_index: usize)` — removes the `PageLeaf`, rebalances/merges underflowing nodes if needed, updates `/Count` along the path, and marks only $O(\log_B N)$ nodes dirty.
- **Invariants:**
  - Every `PagesBranch.total_page_count` equals the exact sum of its children's page counts.
  - Every child's `/Parent` reference strictly matches its parent `PagesBranch.obj_ref`.
  - Tree depth is strictly bounded ($d \le \lceil \log_4 N \rceil + 1$).
  - Root `PagesBranch.obj_ref` remains stable across the entire session (or if a root split occurs, the Document `/Catalog` object is marked dirty and updated to point to the new root `/Pages` ref).

### 2.3 Two-Mode Font Registry (`LiveFontRegistry`)
- **The Problem:** Standard PDF subsetting (`ABCDEF+FontName`) breaks incremental updates because a later edit can introduce a glyph (e.g., `λ`, `fi`, `é`) missing from the Revision-0 subset stream.
- **Live Session Mode Specification:**
  1. When a `FontId` (from `hlx-scene::ResourceRegistry`) is first referenced by any page, register it once and allocate stable PDF object refs:
     - Type 0 composite font dictionary (`font_ref`, `/Encoding /Identity-H`)
     - Descendant CIDFont Type 2 (TrueType/OpenType) or CIDFont Type 0 (CFF/OTF) (`cid_font_ref`)
     - FontDescriptor (`descriptor_ref`) + embedded **full (unsubsetted)** font program stream (`font_file_ref`, Flate-compressed)
     - Full Unicode `/ToUnicode` CMap stream (`tounicode_ref`) derived from the font's OpenType `cmap` table (mapping every GID used or in the BMP/SMP table cleanly to Unicode).
  2. Mark the font as `emitted = true` once written into Revision $k$. All future revisions simply reference `/F<font_id> <font_ref> 0 R` in the page's `/Resources << /Font ... >>` dictionary—**zero font bytes are ever re-emitted** during live editing!
  3. **Usage Tracking for Compactor (`T07`):** Maintain `used_glyphs: HashMap<FontId, BTreeSet<u32>>` (or per-page glyph sets so removing a page accurately updates document-wide glyph usage) so `T07`'s Compactor knows the exact minimal glyph subset to embed on final export.
- **Image / XObject Registry (`LiveImageRegistry`):**
  - Similarly deduplicates `ImageId`s by `ContentHash`, assigning a stable `Ref` once and reusing it across all subsequent incremental revisions.

---

## 3. Edge Cases & Constraints
- **Empty document (0 pages) or 1-page document:** Handle cleanly (ISO 32000-2 requires at least 1 page in a valid PDF; if 0 pages exist in `DocumentScene`, emit a single blank placeholder page or return a structured error).
- **Font parsing safety:** Use a safe Rust OpenType parser (`ttf-parser` / `read-fonts`) to extract font metrics (`/FontBBox`, `/Ascent`, `/Descent`, `/CapHeight`, `/ItalicAngle`, glyph widths `/W` array) without `unsafe`. Handle malformed font files with `PdfError::InvalidFont`.
- **Inheritable attributes (ISO 32000-2 §7.7.3.4):** Never place `/Resources` on `/Pages` branch nodes; always keep `/Resources` and `/MediaBox` on each leaf `/Page` so single-page updates are self-contained.

---

## 4. Non-Goals / Out of Scope
- Do **not** implement the append-only byte stream writer or `/XRef` stream serialization yet (that is `T06`).
- Do **not** implement font subsetting or PDF/A / PDF/UA export yet (that is `T07`).

---

## 5. Acceptance Criteria & Verification
1. **Balanced tree complexity test:** Build a 1,000-page `BalancedPageTree`.
   - Assert `replace_page_content(500, ...)` marks **exactly 1** node dirty (the leaf).
   - Assert `insert_page(500, ...)` marks **$\le 5$** nodes dirty (root-to-leaf path + split sibling).
   - Assert `remove_page(500)` preserves exact `/Count` invariants across all ancestors.
2. **Randomized tree fuzz test:** Perform 500 random insertions, replacements, and deletions; after every operation, verify tree balance, `/Parent` pointers, `/Count` sums, and exact page order match a reference `Vec`.
3. **Font deduplication test:** Reference the same font across 20 pages and 10 simulated revisions; verify the font object refs are allocated once and emitted only on first use.
4. `cargo test -p hlx-pdf-inc` passes with zero warnings.
