---
name: hlx-pdf-verify
description: Mechanical PDF verification runbook for validating ISO 32000-2 incremental updates, xref streams, compaction, and PDF/A-4 / PDF/UA-2 structure using qpdf and hayro-syntax.
---
# Verify `hotlatex` PDF Output

Use this runbook whenever implementing or reviewing `T06`, `T07`, `T10`, or `T12`.

## 1. Structural & XRef Validation (`qpdf`)
Run against every test-generated PDF (both multi-revision incremental PDFs and compacted exports):
```bash
qpdf --check <file.pdf>
```
- Must exit `0` with **zero warnings and zero errors** (no "xref table damaged", no "attempting recovery").

## 2. Verify Incremental Revision Chain
For incremental session PDFs (`T06`, `T10`, `T12`):
1. Count revisions (`%%EOF` markers):
   ```bash
   grep -ac '%%EOF' <file.pdf>
   ```
   Must equal `1 + number_of_applied_revisions`.
2. Inspect xref structure:
   ```bash
   qpdf --show-xref <file.pdf> | head -n 60
   ```
   Confirm pure `/Type /XRef` streams (no mixed classic `xref` tables) and valid object offsets.
3. Confirm compacted exports (`T07`, `T12`) have **exactly `1` `%%EOF` marker**.

## 3. Verify Compliance Metadata (`T07`, `T12`)
For `PdfA4` / `PdfUA2` exports, expand with `qpdf --qdf --object-streams=disable <file.pdf> /tmp/readable.pdf` and verify:
- Header starts with `%PDF-2.0`.
- `PdfA4`: Uncompressed XMP stream containing `pdfaid:part` (`4`) and `/OutputIntents` with sRGB ICC profile.
- `PdfUA2`: `/MarkInfo << /Marked true >>`, `/Lang`, `/DisplayDocTitle true`, `/StructTreeRoot`, `/ParentTree`, and `BDC`/`EMC` marked content sequences.
