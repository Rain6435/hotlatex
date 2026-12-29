# pdfTeX in WebAssembly

These scripts compile pdfTeX to WebAssembly, for documents that XeTeX only imitates: `microtype` with
stretched fonts, pdfTeX's own commands, and packages that choose their driver by the engine. The
engine makes its own PDF file, from which `hlx compile --backend wasmtex` and the web app read the pages.
Documents for `latex` and dvips use it too, with pages in DVI.
See [T26](../../docs/tasks/T26-pdftex.md), [T29](../../docs/tasks/T29-pdftex-in-the-web-page.md) and
[T34](../../docs/tasks/T34-latex-dvips.md).

## Build

This needs Ubuntu 24.04, about 1.5 GB of disk space, [Emscripten](https://emscripten.org) and Node.js
22.18 or later. The sources come from Ubuntu's archive, with `deb-src` enabled, and match its TeX Live 2023.
The packed TeX Live, `bibtex.wasm` and `makeindex.wasm` are those of [XeTeX](../xetex-wasm/README.md), so build
them first.

```bash
apt-get install dpkg-dev g++ bison libpng-dev zlib1g-dev texlive-latex-base

site=/tmp/xetex-wasm/site
OUT=$site ./build-engine.sh                  # pdftex.wasm and pdftex-exnref.wasm
(cd ../../web && npm ci)                     # run.ts uses modules of the web app
node run.ts format $site                     # pdftex-pdflatex, pdftex-latex and pdftex-plain.fmt.gz
node run.ts compile $site main.tex output/   # all passes, with BibTeX
../xetex-wasm/pack-source.sh $site           # source/, needed if you host the engines
```

Emscripten packages with a read-only cache, such as the one from Nix, need `EM_CACHE` set to a
writable copy of it.

Make the format again after each change of the engine or of TeX Live. With `SOURCE_DATE_EPOCH`,
`run.ts` sets a document at that time, which helps to compare its PDF with one from TeX Live.

`hlx --tex-dir $site` uses pdfTeX once `pdftex-exnref.wasm` and `pdftex-pdflatex.fmt.gz` are in the
directory, and XeTeX for documents that need it. The web app does so with `pdftex.wasm`. Plain TeX and AMS-TeX need `pdftex-plain.fmt.gz`. Documents for dvips need `pdftex-latex.fmt.gz`
and the headers of dvips, which `../xetex-wasm/pack.py` packs. Remove them to go back to XeTeX for all.

## How it works

- `hooks.py` adds the calls to `../xetex-wasm/src/host.c`, which both engines share. They have the
  same exports and imports, except that `hlx_pending_dvi` describes bytes of the PDF file.
- With `HLX_PAGES` in its environment, the engine writes for a host that reads each page as soon as it
  is shipped: no object streams, no compression of pages and forms, and fonts of included PDF files
  copied from there. `hlx_page_info` in `src/pages.c` describes what is not in the file yet: fonts, the
  names of link targets, and the resources that `pgf` shares.
- pdfTeX fills in the length of each PDF stream after it has written the stream, so its host has to
  support writes at an earlier position. This never happens across a safe point.
- `texmf.cnf` differs from the one for XeTeX in the search path, and `pdflatex.ini`,
  `latex.ini` and `plain.ini` are those of TeX Live.

## Limits

- The limits of the packed TeX Live apply: xindy and most commands of `\write18` are missing.
- pdfTeX reads no EPS figures itself. `hlx` converts them when LaTeX asks for the result.
- With `HLX_PAGES`, pdfTeX does not embed fonts that exist only as pictures, since `hlx` draws them.
  `run.ts compile` ends with an error for most of them, because `make-fonts.py` makes only one size.

## Licence

pdfTeX is under the GNU General Public License, version 2 or later, and it contains Xpdf, which is
under version 2 or 3. The engine is never part of hotlatex's repository, its releases or its libraries.
It stays a separate file that a program loads at run time. Whoever passes on `pdftex.wasm` has to offer
its source code: the Ubuntu source packages `texlive-bin`, `libpng1.6` and `zlib` that were compiled,
this folder, and `../xetex-wasm/src`. `../xetex-wasm/pack-source.sh` collects them. Its variable
`PDFTEX_WORK` names the folder of the build if that is not `/tmp/pdftex-wasm`.
