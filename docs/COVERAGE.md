# LaTeX coverage

What works, measured, and what is known to fail. Update this file with every change of the coverage.

**There is no full scoreboard yet.** This is a first sample from 2026-12-27, compared with TeX Live 2023.
A document passes if the page count is equal and 95% of its longer words are within a point of
their place. Graphics, fonts and links are not compared. See [`tools/coverage`](../tools/coverage).
"Web page" in the first table is XeTeX in the browser, in a build from before PR 61. "Command line" is the same engine with
`hlx compile --backend wasmtex`, measured on 2026-12-28 with the changes since. It writes no PDF for a
document with an error, which counts as a failure.

## Results

| Documents | With a reference | Command line passes | Web page passes | Built-in passes |
| --- | --- | --- | --- | --- |
| arXiv papers, 1999 to 2025 | 22 of 27 | 19 | 13 | 0 |
| Everyday LaTeX | 30 of 30 | 28 | 29 | 1 |
| Classes | 15 of 16 | 10 | 11 | 0 |
| Packages | 29 of 31 | 21 | 22 | 0 |
| Engine features | 6 of 11 | 1 | 2 | 0 |
| Languages | 9 of 10 | 2 | 2 | 0 |

Five arXiv papers do not compile with this TeX Live either. One of them, 1306.0216, is not UTF-8 and names
no encoding, so LaTeX and `hlx` report the same two errors. The small documents probe suspected gaps,
so only the arXiv row says something about real documents, and it is far too small for a rate.
The references use another date than both engines, which explains some of the failures
of the small documents, such as `beamer` and `german`.

The built-in backend never passes on papers because it sets even plain paragraphs differently:
other margins, no paragraph indent, ragged lines and no hyphenation. In 23 of the 30 everyday
documents it said nothing about the difference.

### With pdfTeX

With real pdfTeX in WebAssembly ([T26](tasks/T26-pdftex.md)) next to XeTeX, `hlx compile --backend wasmtex`
passes on this many of the same documents, measured on 2026-12-29. The XeTeX column is from the
same day and build, without the arXiv papers.

| Documents | With a reference | pdfTeX passes | XeTeX passes |
| --- | --- | --- | --- |
| arXiv papers | 22 | 21 | 19 (2026-12-28) |
| Everyday LaTeX | 30 | 28 | 28 |
| Classes | 15 | 12 | 10 |
| Packages | 29 | 24 | 21 |
| Engine features | 6 | 2 | 1 |
| Languages | 9 | 2 | 2 |

The paper that failed is math/9906005 (AMS-TeX), which passes with [T28](tasks/T28-more-tex-files.md). The
languages have not been counted again since then. 2506.01282 prints the current date, so the papers ran with
the date of the references. 

Among 200 other arXiv papers, picked by chance, 141 compile with this TeX Live. Here pictures count too:
88 passed with pdfTeX and 76 with XeTeX. With PostScript figures ([T27](tasks/T27-postscript-figures.md)),
118 pass. With more of TeX Live, plain TeX and AMS-TeX ([T28](tasks/T28-more-tex-files.md)), 130 pass, no paper
ends with an error any more, and all that passed before still do. The web page, measured in Chromium with
pdfTeX ([T29](tasks/T29-pdftex-in-the-web-page.md)), passes on the same 130. The other 11:

| Papers | Reason |
| --- | --- |
| 9 | A page looks different, though all words are there. In seven of them less than 0.4% of the pixels differ |
| 2 | Words are in other places |

### LuaLaTeX

With LuaHBTeX ([T33](tasks/T33-luahbtex.md)), the 25 documents in `documents/lualatex` look the same as with TeX Live's
`lualatex`, on the command line and in Chromium, measured on 2026-12-29: on every page, less than 0.03% of the pixels
differ clearly at 72 dpi. They cover Lua code, node callbacks, `fontspec`, `unicode-math`, `babel`, `polyglossia`,
Arabic, Hebrew, Devanagari, `ctex`, `luatexja`, emoji, `luamplib`, `pgfplots`, `beamer`, `microtype` and
`selnolig`. Copied text is the same as well, except for a few large symbols in three documents, for which TeX Live's
text has a stray character. They were written for this test, so they say little about how many real documents work.
None of the 200 arXiv papers runs Lua code, so they do not test it.

### latex and dvips

With the format for dvips ([T34](tasks/T34-latex-dvips.md)), the 18 documents in `documents/dvips` look the same as with TeX
Live's `latex`, `dvips` and `ps2pdf`, on the command line and in Chromium, measured on 2026-12-29. At most 0.8% of the pixels of
a page differ clearly at 72 dpi, all of them at the edges of shapes and letters, because dvips rounds places to 600 dpi and
`hlx` does not. They cover PSTricks with nodes, plots, trees and text along paths, `psfrag`, `eepic`,
raw specials, figures, colours, fonts, `beamer`, `powerdot` and `hyperref`. They were written for this test, so they say
little about how many real documents work.

`ps2pdf` ignores transparency unless it is told otherwise, and `hlx` does the same. Shadows of `beamer` blocks are black in both.

Among the 200 arXiv papers, 130 still pass. 0903.2161 passes now. cond-mat/0205202 no longer does: 0.21% of
the pixels of a page differ where 0.20% are allowed, and 0.20% did before. The page looks the same.

Pages that `pdflscape` turns look the same as with TeX Live with all four engines, measured on 2026-12-29 with one document.

With Pygments and the new formats ([T35](tasks/T35-code-listings-and-externalized-pictures.md)), these look the same as with
TeX Live, measured on 2026-12-29 on the command line at 80 dpi:

- Code of `minted` with pdfLaTeX, XeLaTeX and LuaLaTeX: no pixel of three documents differs. With `latex` and dvips, only
  edges of letters differ, as in the documents above. `minted` 2.9 of TeX Live 2023 was used. Version 3, which calls
  another program, is not supported.
- TikZ externalization: one of two documents has no different pixel, and the other two pixels of 595,000.

In Chromium, six documents with `minted` or externalized pictures have no different pixel at 72 dpi. All of them were written for
this test.

## Why arXiv papers fail with full LaTeX

| Paper | Reason |
| --- | --- |
| 1806.00674, 1906.00274, 2506.02360 | The paper comes with a `.bbl` file and without `.bib`, as arXiv asks. That build ran BibTeX anyway and replaced the list with an empty one. Fixed since; they pass on the command line. |
| 1806.00265 | One interlaced PNG image stopped the whole document after the first page. Fixed since; it passes on the command line. |
| 1606.00189, hep-th/9906015 | The source is not UTF-8, which `hlx` refused. The banner of LaTeX 2.09 documents also counted as an error. Fixed since; they pass on the command line. |
| 2506.01282 | `microtype` cannot stretch fonts in XeTeX, so lines break elsewhere. Fixed with pdfTeX. |
| math/9906005 | AMS-TeX, not LaTeX. Fixed since; it passes on the command line. |
| 1906.01441 | `hyperref` with the option `dvipdfm` is an error in XeTeX. Whether this explains the missing page is not checked. |
| 1906.00487, 2506.01359 | Not known. They pass on the command line. |

## Known failures

### Built-in backend, without a warning

| Input | Result |
| --- | --- |
| `\begin{tabular}{SS}1&2\\...` | the second column is missing |
| `%\caption{Old}` before `\caption{New}` | shows "Old" |
| `\providecommand{\emph}[1]{..}` | replaces the existing command |
| `\chapter` and `\section` in `report` | numbered 1, 2, 3, 4, without new pages |
| `\tag{*}`, `subequations` | (1), and 1, 2, 3 instead of 1a, 1b |
| `multline` | two equation numbers |
| `dcases` | the brace is missing |
| `\footnote{see \ref{s}, $\alpha$}` | the reference is missing, the formula shows its source |
| `\vskip 1cm` | prints "cm" |
| `\textcolor[rgb]{1,0,0}{x}` | prints "[rgb]1,0,0x" |
| `\pagestyle{empty}`, `\pagenumbering{roman}` | arabic page numbers |
| `\setcounter{section}{4}`, `\renewcommand{\thesection}` | ignored |
| `\newcommand\nl{\\}` in a table | no new row |
| `\input` inside an environment | the file is missing |

### Full LaTeX, with a warning

| Input | Result |
| --- | --- |
| `fontspec` with `FakeSlant`, `FakeBold`, `FakeStretch` | drawn without them, with a stray letter in front of two of the words |
| `\TextField` and other form fields | missing |
| `pdfproducer`, PDF dates and custom entries of `pdfinfo` | missing |
| Bookmarks that open other files or run actions | shown, but do nothing |
| `\attachfile` | missing |
| Fonts that Lua code makes up glyph by glyph (LuaLaTeX) | missing |
| `\special{ps:...}` in documents that XeTeX typesets | missing |
| `\special{landscape}` | the page is not turned |
| `glossaries` with the option `xindy`, or with `bib2gls` | the lists are missing, unless the project contains the finished files |
| `splitidx` without its option `split`, `imakeidx` with `splitindex` | the same |
| `imakeidx` with the option `xindy` | the index is sorted by MakeIndex instead |
| `\addbibresource[location=remote]`, `\addbibresource[glob]{*.bib}` | the bibliography is missing |

The documents above were not run again since these warnings were added.

### Full LaTeX, with an error

- **Without the format for dvips:** pictures of PSTricks, which are PostScript code.
- **Without LuaHBTeX's files:** `luacode`, Arabic with `babel`, and all else that needs LuaLaTeX.
- **Not XeTeX:** pdfTeX primitives and letterspacing with `microtype`, which work with pdfTeX.
- **Missing tools:** xindy, bib2gls, and the programs that packages such as `svg` and `gnuplottex` call.
- **Not LaTeX:** plain TeX and AMS-TeX documents need pdfTeX and its plain format.

`svjour3` is not part of TeX Live, and the Devanagari font of the test comes from the system.

## Limits found in the code, not run

- The live preview draws knockout groups as ordinary ones, and blend modes in a group that is not isolated do not mix with the page. `hayro` lacks both. The PDF file has them.
- An opacity set for a form without a transparency group, in which another form has one, also goes to the items of the inner form (XeTeX only).
- An index is sorted with the default style if its own is only named on the user's command line for
  MakeIndex. `imakeidx`, `glossaries`, `nomencl` and `doc` name theirs in the document. A sorted `.ind` file that comes with a project is
  replaced if the document writes index entries.
- Vertical text of `luatexja` is set at the right places, but its glyphs are not turned.
- An `/ActualText` that covers several pieces of text, such as a formula with `accsupp`, is ignored. The glyphs keep their own texts.
- A named link without a target is written although it leads nowhere.
- PDF/UA-2 asks for structure destinations; links and bookmarks lead to pages instead. Exports have not been checked with veraPDF.
- Bookmarks and links keep the horizontal position of the view, while `xelatex` also sets it.
- `pdflang` is not used; the language comes from the export settings.
- PostScript that a package writes, other than those `hlx` knows, is left out without a warning if pdfTeX typesets the document, as in
  TeX Live. A comment like `% !TeX program = latex` helps.
- dvips reads the headers of all pages first. `hlx` uses those up to the current page, so a `bop-hook` that a later page
  names does not change the pages before.
- Each page of a document for dvips may use up the time limit for PostScript, about ten seconds.
- Variable fonts always use their default instance.
- The TeX backend can wait forever for a worker that sends nothing.
- CI runs on Linux only, without a real TeX, and there are no fuzz targets.
