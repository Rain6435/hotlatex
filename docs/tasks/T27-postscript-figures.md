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

## Out of scope

PSTricks and other PostScript in the document itself, documents that only `latex` with dvips can typeset,
printing features, Type 0 fonts with predefined CJK character maps.

## Acceptance

- Unit tests for the language, and for damaged and endless programs.
- Figures of the arXiv papers match Ghostscript's result as pictures.
- No paper of `tools/coverage/corpus.json` that passed before fails.
