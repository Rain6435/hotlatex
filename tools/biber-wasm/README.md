# Biber in WebAssembly

These scripts compile Perl to WebAssembly, with the C code of all modules that
[Biber](https://github.com/plk/biber) uses, and collect Biber and its Perl modules. Most documents
with `biblatex` need Biber for their bibliography. The command line tool and the web app run it after
TeX, when a document asks for it.

## Build

This needs the same system as [the engines](../xetex-wasm/README.md), and Biber itself:

```bash
apt-get install biber dpkg-dev gcc make autotools-dev

site=/tmp/xetex-wasm/site
OUT=$site ./build-engine.sh           # biber.wasm, biber-exnref.wasm
python3 -I pack-perl.py /tmp/biber-wasm/native/lib /tmp/biber-wasm/perl-files \
    /usr/share/perl5 /usr/lib/x86_64-linux-gnu/perl5/5.38
```

Then run `pack.py` with the result, which adds the Perl files to the TeX tree:

```bash
python3 ../xetex-wasm/pack.py $site fonts /tmp/biber-wasm/perl-files
```

| Part | Size | Downloaded |
| --- | --- | --- |
| `biber.wasm` | 3.3 MB with gzip | for documents with `biblatex` |
| Biber and its modules | 1.5 MB with gzip | the same |
| Unicode data and sorting rules | 1.5 MB in 98 files | the few that a document needs |

## How it works

- `build-engine.sh` first builds Perl natively, without threads and with all modules in one program. A
  wrapper around the C compiler notes the commands. `compile.py` repeats them with Emscripten and a
  changed `config.h`, and adds the modules that do not come with Perl.
- `src/main.c` starts Perl with `src/hlx-biber.pl`, which loads Biber's modules. At that point, the
  host copies the memory, and later runs start from the copy. This saves about 0.7 s for each.
- `src/hlx-biber.pl` replaces `kpsewhich`, since there are no other programs to run.
- `src/perl_files.h` adds folders and copies of file descriptors to
  [`host.c`](../xetex-wasm/src/host.c).

Biber itself is not changed. Its output was compared with that of TeX Live's Biber for 109
documents: 54 styles, 9 sorting orders, 5 languages, 35 sets of options, and entries with rare names and
dates. All files are the same, byte for byte.

## Limits

- Databases on a server (`\addbibresource[location=remote]`) cannot be read, and patterns
  (`\addbibresource[glob]{*.bib}`) find no files.
- The web app waits while Biber works, and gives up after two minutes. The command line does so after
  five. Thousands of entries take about as long as with TeX Live.
- Biber's own options and files other than `.bib` data need the command line of Biber.
  A `biber.conf` in the project works.

## Licences

Perl and most modules are under the GNU GPL or the Artistic License, Biber is under the Artistic
License 2.0, btparse under the GNU LGPL, and libxml2 under the MIT licence.
[`pack-source.sh`](../xetex-wasm/pack-source.sh) collects the source of `biber.wasm`. The other modules
are source code themselves.
