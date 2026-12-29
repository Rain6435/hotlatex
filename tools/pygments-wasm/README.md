# Pygments in WebAssembly

These scripts pack [Pygments](https://pygments.org) with Python for WebAssembly. The LaTeX package `minted`
calls Pygments to highlight code. The command line tool and the web app run it after TeX, when a document
asks for it.

## Build

This needs Node.js, Python 3 with `pip`, `unzip`, `curl`, and `wasm-opt` from Binaryen:

```bash
site=/tmp/xetex-wasm/site
OUT=$site ./build.sh           # python.wasm, python.zip, licenses/python.txt, licenses/pygments.txt
```

| Part | Size with gzip | Downloaded |
| --- | --- | --- |
| `python.wasm` | 2.2 MB | for documents with `minted` |
| `python.zip` | 2.6 MB | the same |

## How it works

- `python.wasm` is a [build of CPython](https://github.com/brettcannon/cpython-wasi-build) by one of its
  developers, whose checksum `build.sh` knows. Python supports this platform officially.
  The script only removes the names of functions, which are most of the file.
- `pack.py` puts Pygments and the modules of Python that it needs into one archive. It compiles them with
  the same Python, which saves time at each start.
- `highlight.py` gets all calls of `pygmentize` in a document as JSON, and runs Pygments' own command line
  for each. It takes about 0.3 s in all, most of it for the start of Python.
- [`hlx-shell`](../../crates/hlx-shell/src/lib.rs) reads the commands of the document. Until Pygments has run,
  it returns the code without colours.

Python sees the code that it is given, the lexers of the project that the document names, and its own archive. No other file of
the project is in reach. A lexer that does not come to an end is stopped after 20 million steps, about 10 s.

## Limits

- Plugins for Pygments are not found. A lexer in a file of the project works with `-x`, as on the real command line.
- The web app waits while Pygments works.

## Licences

Python is under the PSF licence and Pygments under the BSD licence. Both have to be passed on with the files.
