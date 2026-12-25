# T07: PDF Compactor, Font Subsetting & PDF/A-4 / PDF/UA-2 Compliance (`hlx-pdf-inc` Part 3)

- **Milestone:** M2 — ISO 32000-2 Incremental PDF Engine & Standards Compliance
- **Crate(s):** `hlx-pdf-inc`
- **Depends On:** T06
- **Labels:** `milestone:2`, `crate:hlx-pdf-inc`, `pdf-spec`, `compliance`

---

## 1. Objective & Architectural Role

Implement the **Clean Compactor & Standards-Compliant Export Engine** in `hlx-pdf-inc`.

While `IncrementalPdfSession` (`T06`) optimizes for sub-5ms append-only live editing (accumulating dead superseded objects and keeping full live fonts), the **Compactor** rewrites the current `DocumentScene` into a **single-xref, garbage-collected, font-subsetted PDF** suitable for:
1. **Session compaction** (reclaiming dead bytes after $N$ incremental revisions and resetting the session baseline).
2. **Publication / Archival / Accessible Export** conforming to **ISO 32000-2 (PDF 2.0)**, **PDF/A-4 (ISO 19005-4)**, and **PDF/UA-2 (ISO 14289-2)**.

---

## 2. Detailed Functional Specification

### 2.1 Export Profiles (`ExportProfile`)
Define `ExportConfig`:
- `profile: ExportProfile`:
  - `StandardPdf20`: Clean ISO 32000-2 PDF with compressed object streams, subsetted fonts, and single `/XRef` stream.
  - `PdfA4`: Conforms to **ISO 19005-4 (PDF/A-4)** (based on PDF 2.0).
  - `PdfUA2`: Conforms to **ISO 14289-2 (PDF/UA-2)** Tagged PDF for universal accessibility.
  - `PdfA4AndUA2`: Dual-conformance archival + accessible PDF (following PDF Association's Best Practice Guide).
- `metadata: DocumentMetadata`:
  - `title: Option<String>`, `author: Option<String>`, `subject: Option<String>`, `keywords: Vec<String>`, `language: String` (BCP 47 tag, e.g. `"en-US"` — required for PDF/UA-2), `creator: String` (default `"hotlatex"`), `creation_date: Option<PdfDate>`, `mod_date: Option<PdfDate>`.

### 2.2 Clean Rewrite & OpenType Font Subsetting
- Leverage `krilla` (built on `pdf-writer`, zero `unsafe`) or `subsetter` + `pdf-writer` to lower `DocumentScene` into a clean PDF:
  - **Proper Font Subsetting:** Subset every used OpenType/TrueType font to only the exact glyph IDs present in the current `DocumentScene` (solving the `veraPDF` Rule 6.2.11.3-2 duplicate-subset pitfall by emitting exactly one subset per font face).
  - **Lossless `/ToUnicode` CMap:** Generate accurate `/ToUnicode` CMaps for every subsetted font, including multi-character ligatures (`fi`, `fl`, `ffi`) and Unicode math symbols, so copy/paste and screen readers extract exact text.
  - **Deduplicated Resources:** Deduplicate identical images (`ImageId` by `ContentHash`) and ExtGStates across pages.

### 2.3 PDF/A-4 (ISO 19005-4) Compliance Rules
When `PdfA4` or `PdfA4AndUA2` is selected:
1. **Header:** `%PDF-2.0` with 4 high-bit binary comment bytes.
2. **No encryption** (`/Encrypt` prohibited).
3. **All fonts embedded** (reject or error with `PdfError::UnembeddedFont` if any referenced font lacks binary bytes).
4. **Clear-text XMP Metadata Stream (`ISO 16684`):**
   - Attached to Catalog `/Metadata`, **uncompressed** (no `/Filter`), containing valid RDF/XML with `dc:title`, `dc:creator`, `xmp:CreatorTool`, `pdfaid:part` = `4`, `pdfaid:rev` = `2020`.
5. **Device-Independent Color (`/OutputIntents`):**
   - Embed a compact, royalty-free **sRGB ICC profile** (`sRGB IEC61966-2.1`) as `/OutputIntent` (`/S /GTS_PDFA1`, `/OutputConditionIdentifier (sRGB)`).
   - Reject uncalibrated device-dependent color operators where required or map `Color::Rgba8` cleanly to sRGB.

### 2.4 PDF/UA-2 (ISO 14289-2) Tagged PDF Rules
When `PdfUA2` or `PdfA4AndUA2` is selected:
1. **Catalog entries:**
   - `/MarkInfo << /Marked true >>`
   - `/Lang (<BCP-47 language tag>)`
   - `/ViewerPreferences << /DisplayDocTitle true >>`
   - `/StructTreeRoot` pointing to a valid logical structure tree using PDF 2.0 standard structure namespace (`http://iso.org/pdf2/ssn`).
   - XMP `pdfuaid:part` = `2`, `pdfuaid:rev` = `2024`.
2. **Scene-to-Tag Lowering:**
   - Walk `PageScene.items` and wrap tagged items in Marked Content sequences (`/<Tag> << /MCID <n> >> BDC ... EMC`).
   - Map `hlx-scene::StructTag` to PDF 2.0 structure elements:
     - `Heading(1..=6)` → `H1`..`H6`
     - `Paragraph` → `P`
     - `Formula { alt_latex }` → `Formula` with `/Alt` attribute containing readable LaTeX/MathML description
     - `Figure { alt_text }` → `Figure` with required `/Alt` attribute
     - `Table` → `Table`, `List` → `L`, `ListItem` → `LI`
     - `Artifact` (or untagged decorative rules/headers/footers) → `/Artifact BMC ... EMC` (PDF/UA-2 forbids untagged real content!).
   - Build `/ParentTree` number tree mapping each page's `/StructParents` index to its array of structure element references.

### 2.5 Session Reset / Compaction Integration
- Add `IncrementalPdfSession::compact_in_place(&mut self, doc: &DocumentScene, resources: &ResourceRegistry) -> Result<Vec<u8>, PdfError>` that replaces the accumulated multi-revision buffer with a fresh single-revision live PDF (keeping live-mode fonts ready for further instant incremental edits) and resets `revision_count = 0`.

---

## 3. Edge Cases & Constraints
- **Missing accessibility metadata:** If `ExportProfile::PdfUA2` is requested and a `Figure` has an empty `alt_text` or `DocumentMetadata.title` is missing, return a structured `PdfError::ComplianceViolation(Vec<ComplianceIssue>)` rather than silently emitting a non-compliant PDF.
- **Zero `unsafe` & deterministic output:** Identical `DocumentScene` + `ExportConfig` must produce byte-for-byte identical PDFs.

---

## 4. Non-Goals / Out of Scope
- Do **not** implement digital signatures (PKCS#7) or encryption in v1.
- Do **not** implement MathML-in-PDF/UA-2 full AST serialization yet (use `Formula` with `/Alt` LaTeX string in v1; structure the API so Associated File MathML can be added cleanly later).

---

## 5. Acceptance Criteria & Verification
1. **Compaction size reduction test:** Perform 30 incremental edits on a 10-page document via `IncrementalPdfSession`, then run `compact_export(StandardPdf20)`. Assert compacted size is **< 50%** of the uncompacted 30-revision file and contains exactly **1 `%%EOF`** marker.
2. **Font subsetting & text extraction test:** Export a document using a full OpenType font containing 1,000+ glyphs when only 40 unique glyphs are used. Assert the embedded font stream is subsetted (dramatically smaller than original font) AND text extraction via `hayro-syntax` / `pdftotext` recovers exact Unicode text including ligatures.
3. **Structural validation:** Run `qpdf --check` on `StandardPdf20`, `PdfA4`, `PdfUA2`, and `PdfA4AndUA2` outputs; assert exit code `0` with zero warnings.
4. **Compliance invariant tests:** Verify XMP stream is uncompressed and contains `pdfaid:part`/`pdfuaid:part`, `/OutputIntents` contains sRGB ICC profile, `/StructTreeRoot` + `/ParentTree` + `/MarkInfo` + `/DisplayDocTitle` are present, and missing `alt_text` triggers `PdfError::ComplianceViolation`.
5. `cargo test -p hlx-pdf-inc` passes with zero warnings.
