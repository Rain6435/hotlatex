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

- The engine runs in Node.js, makes its own `pdflatex` format and writes complete PDF files.
- 21 of the 22 arXiv papers with a reference have the page count of TeX Live 2023 and at least 98% of
  the longer words in place, measured on the PDF file that pdfTeX writes. The remaining one is AMS-TeX.
  With `xetex.wasm`, 17 pass on the command line.
- In Node.js, an older copy of the memory was put back once in each of the six documents, and the
  engine then wrote a PDF with the same bytes.

## Still open

- Points 2 to 5.
- The web app and `hlx` still use XeTeX for everything.
- Peak memory and time next to checkpoints are not measured.
- Only the 22 papers and one small article were run, not the other documents of `tools/coverage`.

## Out of scope

LuaHBTeX, `latex` with dvips, Biber, index tools, shell escape.

## Acceptance

- The 21 papers pass through `hlx compile --backend wasmtex`, not only as pdfTeX's own PDF.
- An edit gives the same pages as a new compilation.
- `tools/coverage` shows no document that passes with XeTeX and fails with pdfTeX.
