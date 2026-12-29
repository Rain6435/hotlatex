# T31: Indexes and glossaries

- **Milestone:** M7: Full LaTeX everywhere
- **Where:** `hlx-index` (new), `hlx-backend-wasmtex`, `hlx-wasm`, `web/`, `tools/xetex-wasm`
- **Depends on:** T26, T28, T29

## Objective

A document with an index, a glossary or a list of symbols shows it with full LaTeX, as after
`pdflatex`, `makeindex` or `makeglossaries`, and `pdflatex` again. Until now the list was missing without
a warning.

## Decisions

- The real MakeIndex sorts the entries, compiled to WebAssembly like BibTeX. Its order, page ranges and
  styles are then those of TeX Live. `makeindex.wasm` is built with the other engines and is not part of the
  repository.
- `hlx-index` decides which calls a document needs. The command line and the web page share it. It has no
  dependencies and runs nothing itself.
- Files that MakeIndex sorts are read by the next pass, which the existing check for changed files starts.
- Packages run no programs. What `imakeidx` would run is taken from the log.

## Requirements

1. After each pass, these calls are due:

   | Written by | Call |
   | --- | --- |
   | `glossaries` | `makeindex` with the style, order and extensions in the `.aux` file |
   | a command in the log, as by `imakeidx` | that command |
   | `doc` | `.idx` with `gind.ist`, `.glo` with `gglo.ist` |
   | `nomencl`, `nomentbl` | `.nlo` with their own style |
   | `index` | the extensions that `\newindex` names |
   | anything else | every `.idx` file, with `NAME.mst` as the style if it exists |

2. A call is repeated only if its arguments or a file that it read have changed.
3. If a glossary has several formats for one page, one of them stays, as with `makeglossaries`.
4. A list without entries, or one that the document no longer has, disappears. A file that came with the
   project then counts again.
5. Entries that MakeIndex rejects, a missing style and a missing `makeindex.wasm` are warnings. So are lists that
   need xindy, bib2gls or splitindex.
6. A cancelled run is repeated. An edited document is the same as a new one.

## Out of scope

xindy, bib2gls, splitindex and upmendex. Options that are only on the user's own command line, such as
`makeindex -s mine.ist`, cannot be known; `imakeidx` or a file `NAME.mst` can hold them.

## Acceptance

- Unit tests for each kind of call, and tests with the real engines on the command line and in the web page.
- Documents for each package, compared with TeX Live by pixels.
- No paper of the scoreboard gets worse.
