# T36: Full LaTeX by default

- **Milestone:** M7: Full LaTeX everywhere
- **Where:** `hlx-cli`, `tools/xetex-wasm`
- **Depends on:** T25, T26

## Objective

`hlx compile paper.tex`, the first command in the README, gives the PDF that pdfLaTeX gives. Until now it used the built-in
engine, which ignores packages it doesn't know, unless the user built 1.7 GB of TeX files and named their folder.

## Decisions

- The new default is `--backend auto`: full LaTeX, or the built-in engine if the files of full LaTeX are out of reach. A warning
  says why, and that pages can look wrong. `--backend wasmtex` never falls back.
- Files are downloaded when a document first needs them, one by one, as in the web page. A CV with a dozen packages needs 25 MB
  in about 75 files.
- They come from the public demo, which has the whole set. `HLX_TEX_URL` names another server.
- The server is not trusted. The binary has the SHA-256 checksums of the engines, the formats and the index, and the index names
  the other files by their checksums. A file that doesn't fit is not used and not kept.
- Files are kept in the cache folder of the user. Engines and formats are named by their checksums there, so that versions of
  `hlx` don't take each other's files.
- Requests say nothing about the user or the document, except which files it needs.

## Requirements

1. With a folder in `--tex-dir` or `HLX_TEX_DIR`, nothing is downloaded, and a missing file is an error, as before.
2. A second run needs no network.
3. A file is whole or not there, also if two commands download it at the same time or one is stopped.
4. A proxy and the certificates of the system are respected.

## Out of scope

Downloading the whole set ahead of time, removing old files from the cache, and the C API.

## Acceptance

- Tests with a local server: a first and a second run, a wrong file, a server that fails once, and no server.
