# T34: Documents for latex and dvips

- **Milestone:** M7: Full LaTeX everywhere
- **Where:** `hlx-ps`, `hlx-backend-tex`, `hlx-backend-wasmtex`, `hlx-wasm`, `web/`, `tools/pdftex-wasm`, `tools/xetex-wasm`
- **Depends on:** T26, T27, T29

## Objective

A document written for `latex`, `dvips` and `ps2pdf` looks as it does with them, on the command line and in the web
page, and edits show as fast as with the other engines. Pictures of PSTricks, `psfrag`, `axodraw` and other PostScript
in the document were missing until now.

## Decisions

- pdfTeX gets one more format, `pdftex-latex`, which is TeX Live's `latex`. Its pages are DVI. The packages then
  choose their drivers for dvips on their own, with nothing imitated.
- `hlx` reads the DVI pages with the same code as those of XeTeX. The version in the preamble tells them apart.
- A page whose specials contain PostScript becomes one program, put together as dvips does: its headers, those of the
  packages, and the code of the page. `hlx-ps` runs it.
- Text, rules and figures are not part of that program. A mark stands for each run of them, and `hlx` draws the
  run with the position, clip and colour that the program has at the mark. So text stays text, and a page
  without PostScript needs no program. Only if the code redefines `show`, as for text along a path, does it get the
  outlines of the glyphs.
- Links, bookmarks and document information come from the program's `pdfmark` calls.
- What the user sees with TeX Live is the measure, so `ps2pdf` is used with its default options. It ignores
  transparency, and so does `hlx` here.
- A comment like `% !TeX program = latex`, `\pdfoutput=0`, a package that draws with PostScript, a driver option for dvips,
  a `\special` for dvips in the source, or a figure that only dvips takes choose the format. If the project also has figures that only pdfLaTeX takes, such as
  PNG files, XeTeX typesets the document as before and draws both.

## Requirements

1. Pages are the same as those of `latex`, `dvips` and `ps2pdf`.
2. Text in pictures can be copied and searched.
3. An edited document is the same as a new one, also if a figure or header changes that TeX itself never reads.
4. An error in the PostScript of a page is a warning, and the rest of the page is drawn.
5. Without the new format, these documents are typeset as before.
6. Figures that TeX writes itself, as with `filecontents`, are drawn.

## Out of scope

The `landscape` special, links of `hypertex`, emTeX's bitmaps, and Metafont fonts at sizes that are not packed.

## Acceptance

- 18 documents that cover PSTricks and its packages, `psfrag`, `eepic`, raw specials, graphics, colours, fonts, `beamer`,
  `powerdot` and `hyperref` look like those of TeX Live, in both places.
- Tests with the real engine on the command line and in the web page.
- No paper of the scoreboard gets worse.
