# ADR 1: The engine for full LaTeX

- **Status:** proposed
- **Date:** 2026-12-27
- **Decides:** which engine makes the authoritative pages ("Tier B")

## Decision

Run the real engines, compiled to WebAssembly, on every platform: in the browser as today, and on
Linux, macOS and Windows inside a WebAssembly runtime behind `CompilerBackend`.

1. Port the existing `xetex.wasm` host from TypeScript to Rust first. This gives one code path for
   all platforms, without `fork()` and without an installed TeX.
2. Add pdfTeX and then LuaHBTeX as further modules with the same checkpoint hooks. XeTeX cannot
   stand in for them.
3. Keep the `fork()` worker until the WebAssembly path is at least as fast in the benchmarks of
   T23, then decide whether to remove it.

## Candidates

| | a. XeTeX with `fork()` | b. Engines in WebAssembly | c. New engine in Rust |
| --- | --- | --- | --- |
| In the repository | yes, `hlx-backend-tex` | yes, web app only | no |
| Windows, browser | neither | both | both |
| Needs an installed TeX | yes, and `texpresso-xetex` | no | no |
| pdfLaTeX and LuaLaTeX | no | possible, see below | must be written |
| Checkpoints | processes | copies of memory | free choice |
| Isolation of untrusted documents | must be added | part of the runtime | part of the language |
| Missing today | portability, bundle, other engines | native host, other engines, tools | everything |

c is a project of several years, and every document that it sets differently is a bug that
the real engines do not have. It stays a possible long-term track.

## Measurements

Candidate b, the engine of PR 62 in Node.js 22 on 4 shared cores. Times are for TeX alone, without
the translation to `PageScene`, the PDF patch or the rendering. The TeX files were on the local disk.
Edits were 12 single characters in the middle of the document; the table has the median.

| Document | Pages | First page | Complete | Edit, first page | Edit, settled |
| --- | --- | --- | --- | --- | --- |
| Article | 1 | 0.3 s | 0.4 s | 6 ms | 7 ms |
| Book with contents and BibTeX | 83 | 0.3 s | 1.3 s | 7 ms | 105 ms |
| 20 TikZ pictures | 7 | 1.2 s | 7.9 s | 10 ms | 11 ms |
| Beamer, 20 frames with overlays | 40 | 0.9 s | 5.4 s | 43 ms | 726 ms |
| `fontspec`, TeX Gyre Pagella | 10 | 0.5 s | 0.8 s | 10 ms | 34 ms |

The Node.js process took 430 to 610 MB. An edit of the preamble repeats everything.

Not measured yet: candidate a, native engines for comparison, CJK (its packages are not packed),
Biber (missing), and candidate b in a native runtime. These need downloads.

## Why XeTeX alone is not enough

`pdflatex.ini` makes XeTeX look like pdfTeX. The documents in `tools/coverage` show where this ends:

- pdfTeX primitives fail: `\pdfliteral` prints its argument, `\pdftexversion` is undefined.
- `microtype` cannot stretch fonts, so lines break elsewhere, and its tracking is an error.
- `\directlua` and everything built on it cannot work.
- PostScript specials disappear. They need `latex` with `dvips` and a PostScript interpreter.

Others have compiled pdfTeX, LuaHBTeX and Biber to WebAssembly
([texlyre-busytex](https://texlyre.github.io/texlyre-busytex),
[busytex](https://github.com/busytex/busytex)), so the builds are feasible. Checkpoints for these
engines have not been shown, and Lua's heap needs a check of its own.

## Risks

- **Exceptions.** The engine uses WebAssembly exceptions for `longjmp`. Wasmtime
  [supports the final proposal](https://docs.wasmtime.dev/stability-wasm-proposals.html); its page does
  not mention the older encoding, which Emscripten may still emit. The first task has to
  check this, and may have to build with the new encoding.
- **Speed.** A native runtime may compile the module slower or faster than Node.js. T25 has a limit
  at which the decision is revisited.
- **Licence.** hotlatex is `MIT OR Apache-2.0`. `xetex.wasm` falls under the GPL because of image
  code from dvipdfmx, and pdfTeX and LuaTeX are GPL as a whole. The engines therefore must
  stay separate files that hotlatex loads at run time, never part of `libhlx_ffi`. Whoever ships
  them with an app has to offer their source. Whether that is enough for a closed-source app is a
  question for a lawyer, not for this document. The built-in backend is not affected.
- **Size.** Today's selection is about 730 MB. A complete TeX Live is several times larger, so
  offline use needs either a chosen set of packages or the whole bundle.
