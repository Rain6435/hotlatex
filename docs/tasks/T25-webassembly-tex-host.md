# T25: Full LaTeX on every platform

- **Milestone:** M7: Full LaTeX everywhere
- **Where:** a new crate `hlx-backend-wasmtex`, `tools/xetex-wasm`
- **Depends on:** T20, T21, [ADR 1](../adr/0001-full-tex-engine.md)

## Objective

`hlx`, the C library and the Rust API typeset full LaTeX on Linux, macOS and Windows without
an installed TeX.

## Specification

1. **Trial.** Loading the engine and leaving it after a page work in Wasmtime, see the ADR. Show next that
   it can return to a checkpoint, on Windows and macOS too. Stop and revisit the ADR if an edit in the
   83-page book takes more than twice as long as in Node.js.
2. **Host.** Port `engineHost.ts`, `texSession.ts` and `texTree.ts`. The crate implements
   `CompilerBackend` and hands pages to the existing translator, including its warnings.
3. **Files.** The packed TeX Live is a `BundleProvider`. A bundle is pinned by the hash of its index.
   Files are fetched on demand, checked against their hash and cached; with a complete cache no
   network is used. The client gets its download function from the host application.
4. **Limits.** Memory, time and output are bounded, and the engine sees only project and bundle files.
5. **Licence.** The engines are separate files with their own licences and source, found at run time.

## Still open

The crate runs in `hlx` with `--backend wasmtex`, on Linux. Missing are:

- the trial on Windows and macOS, and with it the comparison of PDF bytes between the systems,
- downloads on demand; `BundleSource` is the place for them, but only a local directory exists,
- a bundle pinned by the hash of its index; only blobs are checked against their names,
- the C API,
- a CI job that runs the ignored tests with the real engine and compares `tools/coverage` with the
  browser. By hand, all 103 documents had the same number of pages as in the browser's code; the
  words on them are compared with TeX Live in `docs/COVERAGE.md`.

An edit in the 83-page book settles in about 1.4 times the time of Node.js for the engine alone, and
in 2.4 times with the translation of the pages, which the figure for Node.js leaves out.

## Out of scope

pdfTeX, LuaHBTeX, Biber, index tools and shell escape, which each get their own task.

## Acceptance

- The documents of `tools/coverage` give the same pages as in the browser, on all three systems, in CI.
- The same document and bundle give the same PDF bytes on all three.
- An endless loop, a huge allocation and a missing file each end with a diagnostic.
