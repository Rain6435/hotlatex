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

## Parity with a real XeTeX worker

`xetex_parity_*` run the first two projects and `tikz_slides` through a real TeXpresso worker. They
need TeX Live and `texpresso-xetex` from [TeXpresso](https://github.com/let-def/texpresso), which is
also packaged as `texpresso` in nixpkgs. On Debian or Ubuntu the TeX packages are
`texlive-xetex texlive-pictures texlive-latex-extra texlive-fonts-recommended lmodern`.

```sh
HLX_XETEX_BIN=/path/to/texpresso-xetex \
  cargo test --release -p hlx-cli --test corpus_integration xetex_ -- --ignored --nocapture
```

Each test compares the pages after a rollback with a fresh compile of the edited project. The printed
similarity to `xelatex` must stay above 0.99. It is below 1 on pages with links, because `xelatex`
draws a frame around each link and the PDF writer does not.

`xetex_citations_follow_edits` checks that citations stay right while the paper and its `.bib` file
change. It needs `bibtex`, which comes with the packages above.

Keep the directory under 200 KB; a test enforces this.
