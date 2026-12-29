# T26: Real pdfTeX

- **Milestone:** M7: Full LaTeX everywhere
- **Where:** `tools/pdftex-wasm`, `hlx-backend-wasmtex`, `hlx-backend-tex`
- **Depends on:** T21, T25, [ADR 1](../adr/0001-full-tex-engine.md)

## Objective

Papers written for pdfLaTeX are typeset by pdfTeX itself, with the same checkpoints, hot reload and
limits as XeTeX has now. XeTeX stays for documents that need it.

## How pages reach hotlatex

pdfTeX's DVI mode is out: commands such as `\pdfliteral` are errors there, and packages load
other drivers, so the document would no longer be the one that its author sees. That leaves two ways with
`\pdfoutput=1`:

| | a. Hook in the ship-out routines | b. Read the page from pdfTeX's PDF output |
| --- | --- | --- |
| Text and rules | exact positions in sp, character codes | positions as printed in the PDF, character codes |
| `\pdfliteral`, `\pdfrefobj`, `\pdfpageresources` | need an own format, with resources by name | as they are |
| Images and included PDF files | pdfTeX's reader is bypassed, the files are read again | finished objects |
| Changes to pdfTeX | about ten routines of generated C | none but the page event |
| Checked by | nothing outside hotlatex | every PDF reader |
| New code in hotlatex | a reader for that format | a reader for PDF pages; its graphics operators are those that `hlx-backend-tex` knows from literals |

**Decision: b.** pdfTeX writes the page object, its content, resources, forms, images and links at
the end of `\shipout`. A trial followed all references from each page at that moment, in five papers with
108 pages and a small article. Only two kinds of objects were not there yet:

- **Fonts.** pdfTeX writes them at the end of the document, when it knows the used characters. The engine
  can tell the TeX name, size and expansion of each font number instead, and hotlatex already finds
  outlines by TeX name.
- **The shared resource dictionaries of `pgf`** (`ColorSpace`, `Pattern`, `ExtGState`), which `pgf` writes
  at `\end{document}`. They matter for opacity and shadings.

Two costs come with b. Named link targets are only listed at the end of the file. And positions are
rounded as pdfTeX prints them, which is what other PDF readers get as well.

## Specification

1. **Engine.** `pdftex.wasm` has the exports and imports of `xetex.wasm`. It is a separate file under
   the GPL that is never committed or embedded.
2. **Checkpoints** at page ends and input lines, restored in Wasmtime as for XeTeX.
3. **Pages.** `hlx-backend-tex` turns the PDF bytes of a page into a `PageScene`: text as glyph runs,
   paths, images, links. What it cannot draw natively becomes a picture that contains the original
   objects, or a warning. Nothing disappears silently.
4. **Choice of engine.** Documents that need XeTeX keep it. All others get pdfTeX if its file is there.
5. **Source.** `pack-source.sh` also collects the sources of `pdftex.wasm`.

## Done

- `hlx compile --backend wasmtex` uses pdfTeX if the TeX directory has `pdftex.wasm` or
  `pdftex-exnref.wasm` and `pdftex-pdflatex.fmt.gz`, and the document does not ask for XeTeX. If
  `fontspec` turns out to be loaded anyway, it starts again with XeLaTeX.
- Pages: text, rules, paths, colours, links, link targets, images, included PDF files and shadings.
  Pages carry source positions from SyncTeX, like those of XeTeX.
- Of the 22 arXiv papers with a reference, 21 have the page count of TeX Live 2023 and at least 95% of
  the longer words in place. With XeTeX, 19 do. The last one is AMS-TeX.
- Of the small documents, `acmart`, `tufte`, `microtype`, `microtype-tracking` and `pdftex-primitives`
  pass with pdfTeX and not with XeTeX, and none the other way round.
- An edit gives the same pages as a new compilation (`real_engine_tests.rs`).

Times in Wasmtime on 2026-12-29, with other work on the same machine, as medians of 20 edits in the
middle of the document (test `measure`):

| Document | Edited page, pdfTeX | All pages, pdfTeX | Edited page, XeTeX | All pages, XeTeX |
| --- | --- | --- | --- | --- |
| Article, 8 pages | 13 ms | 36 ms | 13 ms | 31 ms |
| The same with `microtype` and `hyperref` | 15 ms | 49 ms | 14 ms | 36 ms |
| Book, 82 pages | 14 ms | 182 ms | 13 ms | 201 ms |
| The same with `microtype` and `hyperref` | 16 ms | 265 ms | 16 ms | 280 ms |

## Still open

- **Documents for `latex` with dvips.** `.ps` figures and figures without an extension are errors in
  pdfTeX, as with pdfLaTeX, so there is no PDF. XeTeX gives pages without those figures.
- **EPS figures.** TeX Live converts them with Ghostscript. Here pdfTeX draws a frame with the file name, and
  `hlx` warns. 1306.0085v1 counts as passed although its eight figures are missing, because only words are
  compared. XeTeX does not draw them either.
- Layers, form fields and attached files are not written, with a warning, as with XeTeX. Inline images, blend modes, invisible text and text in a form that also has a shading are left
  out with a warning. Stroked text is drawn filled, and text under a soft mask without the mask, also
  with a warning.
- Some viewers complain about missing fonts in pictures of `pgf` shadings. Those pictures contain no
  text, but their resources name fonts that pdfTeX writes later.
- The web app still uses XeTeX for everything.
- `pack-source.sh` does not collect the sources of `pdftex.wasm` (point 5), so do not host it yet.

## Out of scope

LuaHBTeX, `latex` with dvips, Biber, index tools, shell escape.

## Acceptance

- The 21 papers pass through `hlx compile --backend wasmtex`, not only as pdfTeX's own PDF.
- An edit gives the same pages as a new compilation.
- `tools/coverage` shows no document that passes with XeTeX and fails with pdfTeX.
