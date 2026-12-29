# T27: PostScript figures

- **Milestone:** M7: Full LaTeX everywhere
- **Where:** `hlx-ps` (new), `hlx-backend-tex`, `hlx-backend-wasmtex`
- **Depends on:** T25, T26

## Objective

EPS and PostScript figures appear in the document, without Ghostscript. Of 141 arXiv papers from 1995 to
2025, about 38 fail for them alone, more than for all other reasons together.

## Decision

`hlx-ps` is a PostScript interpreter in Rust that writes a one-page PDF file, which the backends then treat
like any included PDF.

- Ghostscript is under the AGPL, so it cannot be part of hotlatex, and as a separate engine it would add
  a file of over 10 MB to the download.
- No permissively licensed interpreter in Rust draws figures.
- PostScript is a programming language: figures define their own operators, so a parser is not enough.

## Requirements

1. `convert(source, fonts)` returns the PDF and warnings. What cannot be drawn is named in a warning.
2. Paths, clips, colours, dashes, text, images, patterns and shadings stay vector graphics. Text can be
   found and copied.
3. Fonts: Type 1, Type 3 and Type 42 in the figure, and the 35 standard fonts from TeX's URW files,
   through a trait, since `hlx-ps` reads no files.
4. Figures come from strangers: limits for steps, memory, nesting and output; no access to files; no
   panic.
5. The same source gives the same bytes.
6. pdfTeX and XeTeX in WebAssembly find figures the way that packages ask for them.

## Result

Measured on 2026-12-29:

- The 200 arXiv papers of `corpus.json` have 670 PostScript figures. All of them convert, the slowest in
  1.2 s. As pictures, 615 differ from Ghostscript's in less than 0.2% of the pixels and 649 in less than 1%.
  Most others only have another page size.
- 118 of the 141 papers with a reference pass, up from 88, and none that passed before fails.
- Figures made to use up memory or time end with a warning after at most about 1 GB and 15 seconds.

Not drawn, with a warning: triangle shadings with their points in an array, clips along the outline of a
line, and filters that read from a procedure. Converting a figure cannot be cancelled.

## Out of scope

PSTricks and other PostScript in the document itself, documents that only `latex` with dvips can typeset,
printing features, Type 0 fonts with predefined CJK character maps.

## Acceptance

- Unit tests for the language, and for damaged and endless programs.
- Figures of the arXiv papers match Ghostscript's result as pictures.
- No paper of `tools/coverage/corpus.json` that passed before fails.
