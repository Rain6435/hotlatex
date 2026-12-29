# LuaHBTeX in WebAssembly

These scripts compile LuaHBTeX to WebAssembly, for documents that need LuaLaTeX: those that run Lua code, or
load packages that do. The engine makes its own PDF file, from which `hlx compile --backend wasmtex` and
the web app read the pages. See [T33](../../docs/tasks/T33-luahbtex.md).

## Build

This needs the same system as [the other engines](../xetex-wasm/README.md), which have to be built first.
The fonts come from the same installation of TeX Live.

```bash
apt-get install dpkg-dev g++ bison libpng-dev zlib1g-dev libharfbuzz-dev libgraphite2-dev libzzip-dev \
    texlive-luatex texlive-lang-japanese texlive-lang-chinese

site=/tmp/xetex-wasm/site
OUT=$site ./build-engine.sh                       # luahbtex.wasm and luahbtex-exnref.wasm
(cd ../../web && npm ci)                          # run.ts uses modules of the web app
pack() { python3 ../xetex-wasm/pack.py $site fonts /tmp/biber-wasm/perl-files font-cache; }
pack                                              # adds the Lua files of TeX Live
node run.ts format $site                          # luahbtex-lualatex.fmt.gz
python3 make-font-cache.py font-cache             # reads 1,300 fonts, once
node run.ts cache $site font-cache
pack                                              # adds what luaotfload has read
node run.ts japanese $site font-cache
pack                                              # adds what LuaTeX-ja has read
node run.ts compile $site main.tex output/        # all passes, with BibTeX
```

`fonts` and `perl-files` are the folders that the other two READMEs describe. Make the format again after each
change of the engine or of TeX Live, and then run `japanese` and `pack` again.

`hlx --tex-dir $site` uses the engine once `luahbtex-exnref.wasm` and `luahbtex-lualatex.fmt.gz` are in the
directory. The web app does so with `luahbtex.wasm`. Without them, XeLaTeX typesets these documents, if it can.

| Part | Size | Downloaded |
| --- | --- | --- |
| LuaHBTeX | 1.8 MB with gzip | for documents that need it |
| Its format | 6.9 MB | the same |
| Lua files and character tables | 1.7 MB | the same |
| What luaotfload has read | up to 6 MB for a font, often 0.1 MB | with the font |

## How it works

- `hooks.py` adds the calls to `../xetex-wasm/src/host.c`, which all engines share. The engine can stop between any
  two commands. Lua can ship several pages in one command, and the host then takes them without a stop.
- `src/pages.c` describes the fonts and characters of each page. For fonts that HarfBuzz shapes,
  `luaotfload` decides at the end of the document which text a glyph stands for. This looks it up at once.
- With `HLX_PAGES` in its environment, the engine leaves out font files. `run.ts compile` embeds them.
- LuaTeX's heap grows without a limit, unlike the tables of the other engines. If it reaches the copy of the memory
  behind it, the engine moves the copy, and tells the host where it is with `hlx_copy_address`.
- What `luaotfload` and LuaTeX-ja write to `/texmf/luatex-cache` is kept for later runs of the same document. The cache of
  `luamplib` is not, because it compares times of files, which this host does not have.
- `make-font-cache.py` lets `luaotfload` read all fonts natively, and `run.ts cache` compiles the results
  with the engine itself, because the native LuaHBTeX has other sizes of numbers. The files say that
  each font has 1 byte and is from 1970, as the hosts say about every file of the tree.
- The build leaves out `-DNDEBUG`, since MetaPost calls functions inside of `assert`.

## Limits

- There are no sockets, no programs (`os.execute`, `io.popen`), and no C libraries (`ffi`).
- Fonts that Lua code makes up itself, glyph by glyph, are not drawn, and `hlx` says so. Virtual fonts work.
- Vertical Japanese text is set, but its glyphs are not turned.

## Licence

LuaTeX is under the GNU General Public License, version 2 or later. The same rules hold as for
[pdfTeX](../pdftex-wasm/README.md#licence). `../xetex-wasm/pack-source.sh` collects the source code. Its variable
`LUATEX_WORK` names the folder of the build if that is not `/tmp/luatex-wasm`.
