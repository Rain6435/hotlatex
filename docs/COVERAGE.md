# LaTeX coverage

What works, measured, and what is known to fail. Update this file with every change of the coverage.

**There is no scoreboard yet.** No real-world corpus and no reference TeX Live has been compared.
Everything below comes from 103 small documents in [`tools/coverage`](../tools/coverage), run on
2026-12-27 with a web build from before PR 61. They probe suspected gaps, so the counts are not pass rates.

## Results

| Group | Documents | Full LaTeX (XeTeX) finished without errors |
| --- | --- | --- |
| Everyday LaTeX | 30 | 30 |
| Classes | 16 | 15 |
| Packages | 31 | 28 |
| Engine features | 11 | 6 |
| Languages | 10 | 3 |
| Broken input, where errors are expected | 5 | 0 |

"Without errors" is not "correct"; see the silent losses below.

The built-in backend reported nothing for 24 of the 30 everyday documents. In 15 of these 24, its text
or page count differed from XeTeX's.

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

The web page also never shows the warnings of the translator from TeX's output, because only the
native backend reads them.

### Full LaTeX, with an error

- **Not packed:** `CJKutf8`, `xeCJK`, `bidi`, `luacode`, `pstricks`, `amstex`, Arabic, Russian (T2A) and Vietnamese (T5).
- **Not XeTeX:** pdfTeX primitives, `\directlua`, letterspacing with `microtype`.
- **Missing tools:** Biber, `minted`, TikZ externalization.
- **Not LaTeX:** plain TeX and AMS-TeX documents.

`svjour3` and the Devanagari font also failed. Neither may be part of TeX Live, which is not checked.

## Limits found in the code, not run

- Group opacity replaces the opacity inside the group (`crates/hlx-pdf-inc/src/content.rs`).
- PNG images with 16, 4, 2 or 1 bits, or interlaced, are rejected (`crates/hlx-pdf-inc/src/image_codec.rs`).
- A named link without a target is written although the file has no table of names.
- Variable fonts always use their default instance.
- The TeX backend can wait forever for a worker that sends nothing.
- CI runs on Linux only, without a real TeX, and there are no fuzz targets.
