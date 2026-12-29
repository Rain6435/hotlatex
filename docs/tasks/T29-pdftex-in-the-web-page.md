# T29: pdfTeX in the web page

- **Milestone:** M7: Full LaTeX everywhere
- **Where:** `web/src/tex`, `hlx-wasm`, `tools/xetex-wasm/pack-source.sh`, `web/demo`
- **Depends on:** T26, T27, T28

## Objective

The web page typesets with the same engines as `hlx compile --backend wasmtex`, and the same document
looks the same in both.

## Decisions

- `texFormat.ts` chooses the format by the rules of `format.rs` and `session.rs`: pdfTeX, unless the
  document asks for XeLaTeX or is written for `latex` with dvips. If only a run shows that, the document
  starts again with XeTeX, and stays there until a line of its setup changes.
- The page downloads one engine, and the other one only when a document needs it. The files of pdfTeX are
  optional. Without them, XeTeX imitates pdfLaTeX as before.
- pdfTeX runs in the same host as XeTeX. `TexSession` differs only in the arguments, the name of the
  output and the description of each page.
- `hlx-wasm` converts EPS figures with `hlx-ps`. `ProjectFiles` lets the result appear beside the figure,
  as `figures.rs` does.

## Requirements

1. Edits continue from a checkpoint with all three engines and formats, plain TeX included.
2. What a converted figure lacks is a warning of the document.
3. `pack-source.sh` collects the source of `pdftex.wasm` if a site has that file, and the demo cannot be
   built without it.

## Out of scope

PSTricks, Biber, MakeIndex, LuaTeX, and updating the public demo, which is a separate step.

## Acceptance

- Unit tests for the choice of the format, the figures and the downloads.
- `texDocument.real.test.ts` with the real engines: edits, figures, both ways to XeTeX, and a site without
  pdfTeX. It runs if `HLX_TEX_DIR` is set.
- The 200 arXiv papers in a browser, compared with TeX Live and with the command line.
