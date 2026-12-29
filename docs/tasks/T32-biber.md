# T32: Bibliographies with Biber

- **Milestone:** M7: Full LaTeX everywhere
- **Where:** `hlx-backend-wasmtex`, `web/`, `tools/biber-wasm` (new), `tools/xetex-wasm`
- **Depends on:** T26, T28, T29, T31

## Objective

A document with `biblatex` shows its citations and bibliography with full LaTeX, as after `pdflatex`,
`biber` and `pdflatex` again. Until now the bibliography was missing, unless the project had the
finished `.bbl` file.

## Decisions

- The real Biber runs, in a Perl that is compiled to WebAssembly. Sorting, name formats, dates and the many
  options of the data model are then those of TeX Live. A version in Rust would only come close, and could
  hardly be written without Biber's source, which has a licence of its own.
- `biber.wasm` and the Perl modules are TeX files like the engines, and not part of the repository.
- Perl compiles 300 modules before Biber does anything. The memory behind that point is kept, for all
  documents of a process or page.
- The web page downloads Biber only for documents that use it.

## Requirements

1. Biber runs after a pass that wrote a `.bcf` file, if that file, a database or another file that it read has
   changed. The next pass reads the result, which the existing check for changed files starts.
2. The `.bbl` file is the same as that of TeX Live's Biber.
3. Without a new bibliography, a `.bbl` file of the project counts, as in papers from arXiv.
4. Errors and warnings of Biber are warnings, each once, and at most 20. So is a missing `biber.wasm`, unless
   the project has a `.bbl` file.
5. A cancelled run is repeated. An edited document is the same as a new one.
6. Biber only sees the project and the TeX tree, and the limits for time, memory and output hold.

## Out of scope

Databases on a server, Biber's tool mode, and options that are only on the user's own command line.

## Acceptance

- The `.bbl` files of documents for every style, sorting order and option that TeX Live has are the same as
  those of its Biber.
- The PDF files of these documents look like those of pdfLaTeX.
- Tests with the real engines on the command line and in the web page.
- No paper of the scoreboard gets worse.
