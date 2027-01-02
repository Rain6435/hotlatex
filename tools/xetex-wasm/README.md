# XeTeX in WebAssembly

These scripts compile XeTeX, BibTeX and MakeIndex to WebAssembly and pack TeX Live, so that the web app can
typeset with full LaTeX in the page. Everything runs in the visitor's browser, and the result is a
folder of static files, which any web server can host. The command line tool can use the same folder.

## Build

This needs Ubuntu 24.04, about 12 GB of disk space, [Emscripten](https://emscripten.org) and
Node.js 22.18 or later. TeX Live 2023 and the matching sources come from Ubuntu's archive, with
`deb-src` enabled for the latter.

```bash
apt-get install dpkg-dev g++ bison flex automake libtool pkg-config fontconfig icu-devtools \
    libicu-dev libharfbuzz-dev libgraphite2-dev libteckit-dev libfreetype-dev libfontconfig-dev \
    libpng-dev zlib1g-dev libzzip-dev libpaper-dev libcairo2-dev libpixman-1-dev libgmp-dev \
    libmpfr-dev libpotrace-dev
apt-get install lmodern cm-super tex-gyre fonts-texgyre texlive-xetex texlive-latex-extra \
    texlive-pictures texlive-science texlive-publishers texlive-humanities texlive-bibtex-extra \
    texlive-plain-generic texlive-fonts-recommended texlive-fonts-extra texlive-fonts-extra-links \
    texlive-lang-all texlive-pstricks texlive-metapost

site=/tmp/xetex-wasm/site
OUT=$site ./build-engine.sh           # xetex*.wasm, bibtex*.wasm, makeindex*.wasm
python3 make-fonts.py fonts           # about an hour, once; pack.py also works without it
python3 pack.py $site fonts           # index.json, blobs/ and licenses/
(cd ../../web && npm ci)              # build-format.ts uses modules of the web app
node build-format.ts $site            # pdflatex.fmt.gz and xelatex.fmt.gz
```

Without [Biber](../biber-wasm/README.md), which is optional, most documents with `biblatex` lack their
bibliography. Build it before you run `pack.py`, which takes its files as a third argument.

Then build [pdfTeX](../pdftex-wasm/README.md) into the same folder. Without it, XeTeX also typesets the
documents for pdfLaTeX, which then look a little different. [LuaHBTeX](../luatex-wasm/README.md) is
optional too, for LuaLaTeX documents. Run `pack-source.sh` after that.

Run all of these after a change of the engine or of the packages. Formats only fit the engine that made them.

### Updating TeX Live

The default paths in `pack.py` point at Ubuntu 24.04's TeX Live 2023 installation. To pack a newer
TeX Live release (for example TeX Live 2025 or 2026 installed under `/usr/local/texlive/2025`),
pass one or more `--root` flags (which override the default Ubuntu paths):

```bash
python3 pack.py --root /usr/local/texlive/2025/texmf-dist \
    --root /usr/local/texlive/2025/texmf-config \
    --root /usr/local/texlive/2025/texmf-var \
    $site fonts
```

After re-packing, rebuild the formats (`node build-format.ts $site`), refresh
`crates/hlx-cli/tex-files.txt` as shown below, and upload the new site folder (for example to
Cloudflare).

### Adding custom packages and fonts

Use `--extra-dir` (repeatable) to overlay packages, document classes (such as `svjour3`), or fonts
that TeX Live does not include or where you need a newer version. Each directory should follow the
standard TDS layout (either directly, or inside a `texmf/` subdirectory):

```text
extra/
  tex/latex/svjour3/svjour3.cls
  fonts/opentype/custom/MyFont.otf
```

Files in `--extra-dir` override TeX Live files at the same path and are picked up by `fonts.list`
automatically when placed under `fonts/`. Custom files keep their own licences (a note is added to
`licenses/PACKAGES.txt`).

```bash
python3 pack.py --extra-dir ./extra $site fonts
```

### Staying below Cloudflare's 20,000-file limit

Cloudflare's free plan allows at most 20,000 static files. By default, `pack.py` caps the number of
emitted blobs with `--max-blobs 15000` (leaving headroom for the WebAssembly engines, formats,
licences, and source archives). When the natural grouping exceeds `--max-blobs`, small blobs that
share a directory prefix are deterministically merged together up to `--merge-limit` bytes
uncompressed (default 4,000,000, well below per-file limits), falling back to merging the smallest
pairs if needed. Pass `--max-blobs 0` to disable merging.

## Use

The web app offers "Full LaTeX" if it finds the files at `tex/`, next to its
`index.html`. During development, link them into the app:

```bash
ln -s /tmp/xetex-wasm/site web/public/tex
```

To host them elsewhere, set `VITE_TEX_URL` when the web app is built. That server has to allow
requests from other origins. Files in `blobs/` never change under the same name, so they can be
cached forever. The folder `generated/` is not needed.

The command line tool typesets with the same files, and uses the engines that end in
`-exnref.wasm`. It downloads them from the public demo, or from the server in the environment
variable `HLX_TEX_URL`, which only needs to serve this folder. It accepts only the files whose
checksums are in [`tex-files.txt`](../../crates/hlx-cli/tex-files.txt), so write that file again and
update the demo whenever the engines, the formats or the packages are built again:

```bash
(cd /tmp/xetex-wasm/site && sha256sum index.json *-exnref.wasm python.wasm python.zip *.fmt.gz) > crates/hlx-cli/tex-files.txt
```

It takes files from a folder as they are, if `--tex-dir` or `HLX_TEX_DIR` names one:

```bash
HLX_TEX_DIR=/tmp/xetex-wasm/site hlx compile main.tex
```

| Part | Size | Downloaded |
| --- | --- | --- |
| pdfTeX, BibTeX and MakeIndex | 0.6 MB with gzip | on the first visit |
| XeTeX | 4.5 MB with gzip | for documents that need it, or without pdfTeX |
| LuaHBTeX | see [its sizes](../luatex-wasm/README.md) | for documents that need it |
| `index.json` | 0.5 MB with gzip | on the first visit |
| One of the formats | 1 to 11 MB, 7 MB for pdfLaTeX | on the first visit |
| Packages and fonts | 1.7 GB in 18,822 files (capped via `--max-blobs`) | as documents need them, often 1 to 3 MB |

## How it works

- `hooks.py` changes the C code of XeTeX in a few places, and `src/host.c` connects it to
  `web/src/tex/engineHost.ts`. The engine can stop between any two commands. Copies of its memory
  serve as checkpoints, so an edit only repeats what comes after it.
  A checkpoint holds only the parts that are in use, since TeX's tables are mostly empty. For this,
  XeTeX reports each write to its largest table, and `hooks.py` stops the build if one is missed.
- TeX Live makes some fonts with Metafont when a document first needs them. `make-fonts.py` makes them
  all before: metrics of cm-super, mostly for Cyrillic, and fonts that exist only as pictures, such as
  `bbm`. hotlatex turns these pictures into outlines.
- `src/fontlist.cpp` replaces Fontconfig with a list of fonts from `pack.py`.
- `pdflatex.ini` makes a format that sets text like pdfLaTeX, with the 8-bit fonts and encodings
  that most documents expect. It serves documents for dvips that also have PNG, JPEG or PDF figures,
  and all for pdfLaTeX if there is no pdfTeX. `hlx-engine.tex` lists the packages that choose their fonts by the engine; add a
  package there if it looks different from pdfLaTeX.

## Limits

- xindy is missing. Of the commands that a document gives with `\write18`, only a few are answered, which
  `minted` needs; see [`hlx-shell`](../../crates/hlx-shell/src/lib.rs).
- `hlx-latex.tex` lets TikZ draw externalized pictures in place, since they cannot get a run of their own.
- `microtype` stretches no fonts with XeTeX. With pdfTeX, it does.
- Free hosts such as Cloudflare limit total static files (20,000 on the free plan). `pack.py` uses
  `--max-blobs` (default `15000`) to merge small blobs and stay below that limit as TeX Live grows.

## Licences

The scripts are licensed like the rest of hotlatex. Nothing that they download or build is part of
this repository. Whoever hosts the result
distributes it, under the licences of its parts:

- XeTeX is under the X11 licence, but contains image code from dvipdfmx under the GNU GPL, version
  2 or later, and Kpathsea under the GNU LGPL. `xetex.wasm` as a whole therefore falls under the
  GPL, and its source has to be offered next to it: Ubuntu's source packages and this folder.
  `./pack-source.sh $site` collects them in `source/`, with those of the other engines if they are there, and [`web/demo`](../../web/demo/README.md) shows how
  a site can offer them.
- MakeIndex has a licence of its own, which asks for its notice and its source next to the program.
  `pack-source.sh` puts both in `source/`.
- The packages and fonts of TeX Live are free software under many licences, mostly the LPPL. Their
  licence texts are in the documentation of the Ubuntu packages, under `/usr/share/doc`.
