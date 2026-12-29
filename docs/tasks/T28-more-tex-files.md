# T28: More of TeX Live, and plain TeX

- **Milestone:** M7: Full LaTeX everywhere
- **Where:** `tools/xetex-wasm`, `tools/pdftex-wasm`, `hlx-backend-wasmtex`, `hlx-backend-tex`
- **Depends on:** T26, T27

## Objective

Documents no longer end with an error because of a file, a font or a format that TeX Live has. Of 141
arXiv papers, 12 do.

## Decisions

- `pack.py` takes the languages of TeX Live, PSTricks and AMS-TeX too. The files stay below the limits
  of static hosts: 20,000 files of at most 25 MiB.
- TeX Live makes some fonts with Metafont when a document first needs them. `make-fonts.py` does so
  before packing, since no Metafont runs beside the engines:
  - metrics of cm-super's outline fonts, mostly Cyrillic ones,
  - the characters of fonts without outlines, such as `bbm`, as pictures (PK files).
- PK files are made for one size only. `hlx-backend-tex` follows the edges of their dots and makes an
  outline font, which it scales. So pdfTeX does not look for these files at all.
- Plain TeX gets a format of its own for pdfTeX. AMS-TeX, which is `\input`, uses it too.

## Requirements

1. `TexFormat::of` recognizes plain TeX and AMS-TeX by their commands. A file without a sign of either is
   LaTeX. Without the format in the bundle, such documents fail as before.
2. Edits of plain TeX documents continue from a checkpoint, though there is no `\begin{document}`.
3. The words of a page with `\magnification` stay single items that know their source.
4. A document that tells `hyperref` that dvips or dvipdfm follows is typeset without an error.
5. Damaged PK files are rejected, without a panic and with a limit on memory.

## Out of scope

Drawing the PostScript code of PSTricks, plain TeX in the web app, plain XeTeX, Biber, LuaTeX.

## Acceptance

- Unit tests for the choice of the format and for PK files.
- Tests with the real engines for plain TeX, AMS-TeX, Russian, `bbm` and the options of `hyperref`.
- The papers of `tools/coverage/corpus.json`: none that passed before fails.

## Result

Measured on 2026-12-29:

- All 141 papers with a reference compile, and 130 pass, up from 118. None that passed before fails.
- The Chinese, Greek, Hebrew, Russian and Vietnamese documents of `tools/coverage` differ from TeX Live in
  less than 0.01% of the pixels.
- The packed files take 1.07 GB in about 15,500 blobs, the largest of 6 MB.
