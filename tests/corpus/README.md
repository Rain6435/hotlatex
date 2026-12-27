# Academic corpus

Four small LaTeX projects used by `tests/corpus_integration.rs`. The papers, authors, measurements
and organisations are invented; the bibliography entries are real publications.

| Project | Backend | Covers |
|---|---|---|
| `ieee_twocolumn` | Rust | two columns, `align`, matrices, `booktabs`, `figure*`, `plain` bibliography |
| `thesis_multifile` | Rust | 60 pages over five `\input` chapters, table of contents, footnotes, lists |
| `accessible_report` | Rust | three heading levels, figure alternative text, PDF/A-4 + PDF/UA-2 export |
| `tikz_slides` | XeTeX | PGF paths, clipping, colours, transforms |

`tikz_slides/main.xdv` is the output of `xelatex -no-pdf main.tex` (TeX Live 2023), so CI can test
the lowering without a TeX installation. Regenerate it when `main.tex` changes.

Keep the directory under 200 KB; a test enforces this.
