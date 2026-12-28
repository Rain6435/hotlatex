# LaTeX coverage

What works, measured, and what is known to fail. Update this file with every change of the coverage.

**There is no full scoreboard yet.** This is a first sample from 2026-12-27, compared with TeX Live 2023.
A document passes if the page count is equal and 95% of its longer words are within a point of
their place. Graphics, fonts and links are not compared. See [`tools/coverage`](../tools/coverage).
"Full LaTeX" is XeTeX in the web page, in a build from before PR 61. `hlx --backend wasmtex` runs the same
engine and gives the same number of pages for all 103 small documents; nothing else was compared.

## Results

| Documents | With a reference | Full LaTeX passes | Built-in passes |
| --- | --- | --- | --- |
| arXiv papers, 1999 to 2025 | 22 of 27 | 13 | 0 |
| Everyday LaTeX | 30 of 30 | 29 | 1 |
| Classes | 15 of 16 | 11 | 0 |
| Packages | 29 of 31 | 22 | 0 |
| Engine features | 6 of 11 | 2 | 0 |
| Languages | 9 of 10 | 2 | 0 |

Five arXiv papers do not compile with this TeX Live either. The small documents probe suspected gaps,
so only the arXiv row says something about real documents, and it is far too small for a rate.
The references use a fixed date and the web page uses today's, which explains some of the failures
of the small documents, such as `beamer` and `german`.

The built-in backend never passes on papers because it sets even plain paragraphs differently:
other margins, no paragraph indent, ragged lines and no hyphenation. In 23 of the 30 everyday
documents it said nothing about the difference.

## Why arXiv papers fail with full LaTeX

| Paper | Reason |
| --- | --- |
| 1806.00674, 1906.00274, 2506.02360 | The paper comes with a `.bbl` file and without `.bib`, as arXiv asks. That build ran BibTeX anyway and replaced the list with an empty one. Fixed since, not measured again. |
| 1806.00265 | One interlaced PNG image stops the whole document after the first page. |
| 2506.01282 | `microtype` cannot stretch fonts in XeTeX, so lines break elsewhere. |
| math/9906005 | AMS-TeX, not LaTeX. |
| 1906.01441 | `hyperref` with the option `dvipdfm` is an error in XeTeX. Whether this explains the missing page is not checked. |
| 1906.00487, 2506.01359 | Not known yet. The first reports floats that cannot be placed, the second undefined citations. |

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

### Full LaTeX, without a warning

| Input | Result |
| --- | --- |
| `pgfplots` surface with `shader=interp` | the surface is missing; Poppler reports an invalid shading of type 5 |
| Overlapping shapes in a TikZ transparency group | the overlap is darker |
| `blend mode=multiply` | drawn without blending |
| `fontspec` with `FakeSlant`, `FakeBold`, `FakeStretch` | drawn without them, with a stray letter in front of two of the words |
| `\TextField` and other form fields | missing |
| `hyperref` frames around links, bookmarks, title and author | missing |
| `\attachfile` | missing |
| `\special{ps:...}` | missing |
| `makeidx`, `glossaries` | the index and the list are missing |

The warnings of the translator from TeX's output, for instance about items it leaves out, now show up
with all full LaTeX backends. The documents above were not run again since.

### Full LaTeX, with an error

- **Not packed:** `CJKutf8`, `xeCJK`, `bidi`, `luacode`, `pstricks`, `amstex`, Arabic, Russian (T2A) and Vietnamese (T5).
- **Not XeTeX:** pdfTeX primitives, `\directlua`, letterspacing with `microtype`.
- **Missing tools:** Biber, `minted`, TikZ externalization.
- **Not LaTeX:** plain TeX and AMS-TeX documents.

`svjour3` is not part of TeX Live, and the Devanagari font of the test comes from the system.

## Limits found in the code, not run

- Group opacity replaces the opacity inside the group (`crates/hlx-pdf-inc/src/content.rs`).
- PNG images with 16, 4, 2 or 1 bits, or interlaced, are rejected (`crates/hlx-pdf-inc/src/image_codec.rs`).
- A named link without a target is written although the file has no table of names.
- Variable fonts always use their default instance.
- The TeX backend can wait forever for a worker that sends nothing.
- CI runs on Linux only, without a real TeX, and there are no fuzz targets.
