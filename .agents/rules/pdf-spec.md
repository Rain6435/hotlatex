---
trigger: glob
globs:
  - "crates/hlx-pdf-inc/**"
description: ISO 32000-2 incremental PDF invariants, balanced Page Tree rules, font registry rules, and PDF/A-4 / PDF/UA-2 compliance constraints.
---
# PDF Engine Invariants (`hlx-pdf-inc`)

1. **Absolute Byte Offsets (§7.5.6):** Every object offset recorded in an incremental revision's `/Type /XRef` stream MUST be the absolute byte offset from byte `0` of the entire PDF file (never relative to the appended patch).
2. **Single XRef Style (§7.5.8):** Use **pure Cross-Reference Streams (`/Type /XRef`)** for Revision 0 and all subsequent `/Prev`-chained revisions. Never mix classic ASCII `xref` tables with `/XRef` streams in the same document.
3. **Append-Only Revisions:** Never mutate bytes before the previous `%%EOF\n` during `apply_diff`. Every revision trailer must carry `/Size`, `/Root`, `/Prev` (for revision > 0), `/ID`, `/W`, `/Index` (only objects emitted in that revision + the xref stream itself), and end with `startxref\n<xref_offset>\n%%EOF\n`.
4. **Balanced Page Tree (§7.7.3):** Maintain branching factor `4..=16` on `/Pages` nodes. Replacing a page's content stream marks only the leaf `/Page` + new content stream dirty (0 ancestor `/Pages` nodes rewritten). Always keep `/Resources` and `/MediaBox` on leaf `/Page` dicts (never inherited on `/Pages`).
5. **Two-Mode Font Strategy (§9.6–9.10):**
   - *Live Session Mode:* Embed full/Identity-H CID fonts once on first use and reuse their `Ref` across all subsequent revisions (zero font re-embedding on edits).
   - *Compactor / Export Mode:* Subset each font face exactly once (avoid duplicate subsets that violate `veraPDF` Rule 6.2.11.3-2) and emit lossless `/ToUnicode` CMaps.
6. **Compliance (`PdfA4` / `PdfUA2`):**
   - `PdfA4`: `%PDF-2.0`, no encryption, all fonts embedded, uncompressed clear-text XMP metadata (`pdfaid:part=4`), embedded sRGB ICC `/OutputIntents`.
   - `PdfUA2`: `/MarkInfo << /Marked true >>`, `/Lang`, `/ViewerPreferences << /DisplayDocTitle true >>`, `/StructTreeRoot` + `/ParentTree`, every visible item tagged (`BDC`/`EMC`) or marked `/Artifact`. Reject missing required `/Alt` text or document title with `PdfError::ComplianceViolation`.
7. **Cycle & Bounds Safety:** Enforce hard recursion/revision ceilings when walking `/Prev` or `/Parent` chains.
