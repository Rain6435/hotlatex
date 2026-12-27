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

All on 4 shared cores, with the TeX files on the local disk.

**One pass over the whole document**, in seconds. The native engines are those of TeX Live 2023.

| Document | Pages | pdfLaTeX | XeLaTeX | LuaLaTeX | `xetex.wasm`, Node.js 22 | `xetex.wasm`, Wasmtime 52 |
| --- | --- | --- | --- | --- | --- | --- |
| Article | 1 | 0.3 | 0.6 | 0.7 | 0.2 | 0.2 |
| Book with contents and BibTeX | 83 | 0.5 | 0.8 | 1.4 | 0.4 | 0.4 |
| 20 TikZ pictures | 7 | 3.3 | 3.7 | 4.3 | 3.8 | 4.3 |
| Beamer, 20 frames with overlays | 40 | 1.8 | 2.0 | 2.6 | 2.1 to 2.5 | 2.2 |

XeLaTeX writes a PDF here, while `xetex.wasm` stops at XDV. The first pass of the book has 82 pages.
Memory: pdfLaTeX about 65 MB, LuaLaTeX 135 to 160 MB, XeLaTeX about 205 MB, `xetex.wasm` 254 MB
without checkpoints. The Node.js process took 430 to 610 MB with them.

Native only, last of three passes: CJK with `xeCJK` 0.9 s with XeLaTeX; `biblatex` with 3 pages 0.8 to 1.8 s, plus
1.0 to 1.2 s for Biber.

**Edits of one word**, median in milliseconds:

| Document | Fork worker, whole engine | `xetex.wasm` in Node.js, first page | Settled |
| --- | --- | --- | --- |
| Article | 16 | 6 | 7 |
| Book | 44 | 7 | 105 |
| 20 TikZ pictures | 687 | 10 | 11 |
| Beamer | 80 | 43 | 726 |

The two columns are not the same measurement. The fork worker's times come from `hlx bench` and
include the PDF patch, and the edited word differs. Those for `xetex.wasm` are TeX alone.
An edit of the preamble repeats everything.

**From opening to the first page and to the complete document**, `xetex.wasm` in Node.js with all passes:
article 0.3 and 0.4 s, book 0.3 and 1.3 s, TikZ 1.2 and 7.9 s, Beamer 0.9 and 5.4 s. The fork worker
needs 0.7, 4.6, 8.0 and 5.1 s for complete documents.

**Native runtime.** A trial host in Rust ran `xetex.wasm` in Wasmtime on the four documents. It left
the engine after each page and continued, as the browser does for checkpoints; the output had the same
size. The module compiles in 1.1 s once and then loads in under 1 ms. The trial did not restore
an older memory, and it ran on Linux only.

Not measured: Tectonic. Its default bundle is on a host that the test environment does not allow.

## Why XeTeX alone is not enough

`pdflatex.ini` makes XeTeX look like pdfTeX. The documents in `tools/coverage` show where this ends:

- pdfTeX primitives fail: `\pdfliteral` prints its argument, `\pdftexversion` is undefined.
- `microtype` cannot stretch fonts, so lines break elsewhere, and its tracking is an error.
- `\directlua` and everything built on it cannot work.
- PostScript specials disappear. They need `latex` with `dvips` and a PostScript interpreter.

Others have compiled pdfTeX, LuaHBTeX and Biber to WebAssembly
([texlyre-busytex](https://texlyre.github.io/texlyre-busytex),
[busytex](https://github.com/busytex/busytex)), so the builds are feasible. Nobody has shown checkpoints for these
engines, as far as we know, and Lua's heap needs a check of its own.

## Risks

- **Exceptions.** Wasmtime refuses the module as built, because it uses the older encoding of
  WebAssembly exceptions. `wasm-opt --translate-to-exnref` converts it.
- **Size of the runtime.** Wasmtime becomes a dependency of the native builds, which makes them larger.
  By how much is not measured.
- **Licence.** hotlatex is `MIT OR Apache-2.0`. `xetex.wasm` falls under the GPL because of image
  code from dvipdfmx, and pdfTeX and LuaTeX are GPL as a whole. The engines therefore must
  stay separate files that hotlatex loads at run time, never part of `libhlx_ffi`. Whoever ships
  them with an app has to offer their source. Whether that is enough for a closed-source app is a
  question for a lawyer, not for this document. The built-in backend is not affected.
- **Size.** Today's selection is about 730 MB. A complete TeX Live is several times larger, so
  offline use needs either a chosen set of packages or the whole bundle.
