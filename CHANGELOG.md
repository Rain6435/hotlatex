# Changelog

## Unreleased

### Web editor

- Typesets with full LaTeX in the page: pdfTeX or XeTeX runs in the browser and downloads the packages and fonts that a document needs. This needs files that are built and hosted separately; see [`tools/xetex-wasm`](tools/xetex-wasm/README.md).
- Uses the same engines as the command line: real pdfTeX for pdfLaTeX documents, plain TeX and AMS-TeX, and XeTeX for the others. EPS and PostScript figures are drawn. A page without [pdfTeX's files](tools/pdftex-wasm/README.md) uses XeTeX for all LaTeX documents.
- Makes indexes, glossaries and lists of symbols, as on the command line.
- Typesets LuaLaTeX documents with real LuaHBTeX, which is downloaded for the documents that need it.
- Typesets documents for `latex` and dvips, with pictures of PSTricks, as on the command line.
- Makes the bibliographies of `biblatex` with Biber, which is downloaded for the documents that need it.
- Shows code of `minted` in colours, as on the command line. New code appears without colours at first, and gets them a moment later.
- Can be put online as a public demo on a free host; see [`web/demo`](web/demo/README.md).
- Shows one pane at a time on phones, with a switch between the source and the PDF.
- Fits pages to the width of the viewer with the zoom level "Fit".
- Tries again when a download of the full LaTeX engine fails or stalls.
- Keeps the finished bibliography (`.bbl`) of a project whose `.bib` file is missing, as in most papers from arXiv.
- Opens your own `.tex` files and zipped projects, such as those from Overleaf.
- Typesets a reply of a language model while it arrives: it replaces the selection, or goes in at the cursor, and can be accepted or rejected. Half-written LaTeX is completed for the preview only. "Simulate AI edit" shows it with a fixed reply; an app connects its own model to `LatexEditor.suggest`.

- Shows edits sooner with full LaTeX: in a 130-page document, a change shows after about 60 ms instead of 190, because typing no longer waits for work on later pages.
- Needs about 40% less memory with full LaTeX, and opens documents faster.
- Combines edits while the engine is busy, and compiles the document again if an edit fails.
- Looks for full LaTeX again when the server can't be reached at first.
- Needs a browser with WebAssembly SIMD: Chrome 91, Firefox 89, Safari 16.4 or newer. This also holds for the `hlx-wasm` package.

### Command line

- **Typesets with full LaTeX by default**, and downloads the engines, packages and fonts that a document needs. They are checked, and kept for the next time. Until now `hlx compile paper.tex` used the built-in backend, which ignores packages it doesn't know; `--backend rust` still chooses it. It also stands in, with a warning, while nothing can be downloaded. `HLX_TEX_URL` names another server, or none if it is empty, and `HLX_TEX_CACHE` another folder.
- Typesets with full LaTeX without an installed TeX: `--backend wasmtex` runs the same engines as the web editor, inside a sandbox. `hlx watch` repeats only what follows an edit. The TeX files are built separately and named with `--tex-dir` or `HLX_TEX_DIR`; see [`tools/xetex-wasm`](tools/xetex-wasm/README.md).
- Stops a document that runs in an endless loop, or needs too much memory or disk space, with an error (`--backend wasmtex`).
- Typesets pdfLaTeX documents with real pdfTeX with `--backend wasmtex`, if [its files](tools/pdftex-wasm/README.md) are in the TeX directory. `microtype` can then stretch fonts, and packages that ask for pdfTeX work. Documents for XeLaTeX still use XeTeX.
- Typesets plain TeX and AMS-TeX documents with `--backend wasmtex`, if pdfTeX and its plain format are in the TeX directory.
- Finds more of TeX Live with `--backend wasmtex`, once the [TeX files](tools/xetex-wasm/README.md) are built again: Chinese, Japanese, Korean, Arabic, Hebrew, Russian, Vietnamese and other languages, and fonts that exist only as pictures, such as `bbm`.
- Makes indexes, glossaries and lists of symbols with `--backend wasmtex`, with the real MakeIndex: `makeidx`, `imakeidx`, `index`, `glossaries`, `nomencl` and `doc` work without another command. They were missing without a warning. This needs the [TeX files](tools/xetex-wasm/README.md) to be built again.
- Makes the bibliographies of `biblatex` with `--backend wasmtex`, with the real Biber, once [its files](tools/biber-wasm/README.md) are in the TeX directory. Its messages appear as warnings.
- Typesets LuaLaTeX documents with real LuaHBTeX with `--backend wasmtex`, once [its files](tools/luatex-wasm/README.md) are in the TeX directory. Lua code, `luacode`, `luamplib`, `luatexja` and everything else that needs Lua works. A document gets LuaLaTeX if it has a comment like `% !TeX program = lualatex`, runs Lua code, or loads a package that does.
- Shows code of the package `minted` in colours with `--backend wasmtex`, with the real Pygments, once [its files](tools/pygments-wasm/README.md) are in the TeX directory. No flag like `-shell-escape` is needed. Commands that a document gives never start a program; `hlx` answers the few that `minted` needs itself.
- Typesets documents that externalize their TikZ pictures (`\tikzexternalize`) with `--backend wasmtex`, once the [formats](tools/xetex-wasm/README.md) are built again. The pictures are drawn in place, except finished ones that come with the project and fit the source. These documents stopped with an error.
- Gives packages that read the output of a program, as `svg` and `hardwrap` do, an empty output if the program is missing, once the [engines](tools/xetex-wasm/README.md) are built again.
- Finds all fonts of TeX Live with `--backend wasmtex`, once the [TeX files](tools/xetex-wasm/README.md) are packed again. About 70 large families were left out, among them Noto, Alegreya, Spectral and Junicode.
- `hlx compile` writes the pages of a document with errors, as TeX does, and still ends with status 1. Until now it wrote nothing.
- `\today` prints the date of the computer with `--backend wasmtex`, as TeX does. It was always 1 January 2024. Set `SOURCE_DATE_EPOCH` for results that do not depend on the day.
- Accepts the options `dvips`, `ps2pdf` and `dvipdfm` of `hyperref` with `--backend wasmtex`.
- Reads only files in the folder of the main file with `--backend wasmtex`, also when a link leads elsewhere.
- Contains the crate `option-ext` under the MPL 2.0, for the cache of the full LaTeX engine. All other crates have permissive licenses.
- Typesets documents for `latex` and dvips with `--backend wasmtex`, once pdfTeX's [new format](tools/pdftex-wasm/README.md) is in the TeX directory. PostScript in the document is drawn, with text that can be searched: PSTricks, `psfrag`, `axodraw`, `powerdot`, `eepic` and others. A document gets `latex` if it loads such a package, uses figures or options that only dvips takes, or has a comment like `% !TeX program = latex`. If it also has PNG, JPEG or PDF figures, XeTeX typesets it without PostScript drawings.
- Accepts source files that are not UTF-8, such as Latin-1. Files on disk are never changed. With `--backend wasmtex`, TeX reads the bytes as they are and `inputenc` decodes them, as in pdfLaTeX. The other backends get a copy in UTF-8: `hlx` takes the encoding from `inputenc`, or else guesses Windows-1252, and says which one it used.
- Documents for LaTeX 2.09 (`\documentstyle`) no longer fail because of the banner that LaTeX prints for them (TeX backend and `--backend wasmtex`).
- `hlx watch` notices edits that were made while the document compiled for the first time.
- Needs Rust 1.98 to build `hlx`.

### Engine

- Text copied from a PDF is that of the document, also for ligatures, small capitals, glyphs that stand for several characters, and text that the document sets with `/ActualText`, unless that covers more than one piece of text, such as a formula.
- Reports pictures, fonts and colours of the full LaTeX engine that could not be drawn as warnings, also in the web editor.
- Shows pages with a huge number of small rules or dots after seconds instead of minutes (full LaTeX and TeX backend). A page is cut off after 500,000 items, with a warning.
- Repeats less work after an edit: unchanged pages are no longer compared, hashed or matched with the source again.
- Drops cached paragraphs that a long editing session no longer needs.
- Limits deeply nested math, `@string` values and macros that expand endlessly, with a warning, instead of running out of stack, memory or time.
- Applies the transparent colour of grey and RGB PNG images.
- Reads all kinds of PNG images: interlaced ones, and those with 1, 2, 4 or 16 bits per value. 16-bit colours are stored with 8 bits.
- Exports take the title, author, subject, keywords and creator from the document where the export settings leave them open, so PDF/UA-2 export works without a title in the settings. They now also have the information dictionary that many viewers read, except PDF/A-4, which does not allow it.
- An image that can't be read no longer stops the PDF from updating. A crossed-out box takes its place, and a warning says why, and names the file if it is part of the project. PDF/A and PDF/UA export still fail instead.
- Rejects export dates that don't exist, such as 31 February.
- **Rust API:** `CompileOutput` has no `document` field any more. Use `pages`, or `to_document_scene()`.

- Draws EPS and PostScript figures without Ghostscript, as vector graphics with text that can be searched. This covers `\includegraphics`, `epsfig`, `epsf`, `psfig` and `PSfile` specials, in the TeX backend and with `--backend wasmtex`. What a figure uses that cannot be drawn is a warning.

### TeX backend

- Writes ligatures as letters into the text of the PDF, so that a search finds `office`, and programs that read job applications see `workflow` instead of `work` and a special character.
- Draws the background colour of pages, as from `\pagecolor`.
- Turns pages that `pdflscape` shows on their side.
- Draws gradients, patterns, soft masks and transparency.
- Draws transparency groups of TikZ as one picture, so that shapes that overlap in them are no longer darker there, and supports all blend modes, such as `blend mode=multiply`.
- Draws what follows a gradient in a transparency group, and graphics states and patterns in one, which XeTeX documents lost.
- Draws smooth `pgfplots` surfaces (`shader=interp`), which were missing.
- Warns once when a document uses something that is not written yet, such as form fields, comments or PostScript code. These were left out without a word.
- Writes the PDF bookmarks, title, author, subject, keywords, page labels and named destinations that `hyperref` and `bookmark` set, in the live PDF and in exports. An edit adds to the live PDF only what it changes of them.
- Reports these and its other warnings in the web page too, where they were never shown.
- Keeps the frames that `hyperref` draws around links, with their width, colour and dashes. They are not printed.
- **Rust API:** `GroupItem` has a new field, `compositing`, and `is_layer()`.
- **Rust API:** `LinkAnnotation` has a new field, `border`. `DocumentScene` and `CompileOutput` have a new field, `properties`, with bookmarks and document information.

### Known limits

Full LaTeX on the command line:

- The first run of a document needs the internet, and so does a package or font that no document has used before. A version of `hlx` works with one version of the TeX files; if the server has moved on to newer ones, documents need a newer `hlx` or files that are already on the computer.
- It is tested on Linux only.
- An edit that moves all later pages takes longer to settle than in the browser: about 240 ms in an 83-page book, although the edited page is ready after about 11 ms.
- Xindy doesn't work, and neither do packages that call other programs with `\write18`, except `minted` 2. Version 3 of `minted`, which is newer than the packed TeX Live, doesn't work either. `minted` itself works, but not with lexers that come as Python packages.
- Externalized TikZ pictures with `remember picture, overlay` can end up in another place than with TeX Live. A finished picture without its `.md5` file is used even if its source has changed.
- Documents for `latex` and dvips have no transparency, as with the default settings of `ps2pdf`. The `landscape` special doesn't turn the page. PostScript in documents that use another engine is left out: with a warning by XeTeX, and without one by pdfTeX, as in TeX Live. Headers that a later page names do not change the pages before it.
- In LuaLaTeX documents, fonts that Lua code makes up glyph by glyph are missing, with a warning. Glyphs of vertical Japanese text are not turned, with a warning.
- A few things in PostScript figures are not drawn, with a warning: triangle shadings with their points in an array, clips along the outline of a line, and filters that read from a procedure.

## v0.2.0

The C header `include/hotlatex.h` is unchanged since v0.1.0. Release archives now include the license texts of hotlatex, its bundled fonts and the Rust crates it uses.

### Built-in backend (also used by the web editor)

- **Math:** matrices, `cases`, stretchy delimiters, limits on big operators, accents, and aligned equations with numbering.
- **Citations:** `.bib` files, `\cite`, `\citep`, `\citet` and a reference list in the `plain`, `unsrt`, `abbrv` and `alpha` styles.
- **Layout:** two-column documents, floating figures and tables, and `booktabs` tables with multi-column cells.
- **Lists and theorems:** nested, numbered and description lists, `\newtheorem` headings and counters, and proofs.
- **Text and macros:** accent commands, dashes, quotes, small caps, `\newline`, and your own commands and environments in text and math.
- **Undrawn content:** TikZ pictures, algorithms and images outside a figure show a labelled box instead of their source text.
- **Warnings:** content that is left out or simplified is reported, including unknown math commands and characters with no glyph.

### TeX backend (Linux and macOS)

- Runs a real TeXpresso XeTeX worker. On the three test papers used for comparison, every page is at least 99% similar to `xelatex` output.
- Embeds the document's own fonts. A font that can't be found is replaced by the built-in serif, with a warning.
- Draws colours, TikZ graphics and embedded PDF figures, and keeps `hyperref` links clickable.
- Runs BibTeX or Biber when the citations, `.bib` files or style change.

### Web editor

- Autocomplete for commands and environments, labels in `\ref`, and sources in `\cite`.
- Clicking the PDF selects the exact word, symbol or command in the source.
- Moving the cursor in the source highlights that word or symbol in the PDF and scrolls to it.

### Known limits

Built-in backend:

- TikZ pictures, algorithms and images outside a figure are not drawn.
- Minipages are set below each other, not side by side.
- A few symbols, such as `\aleph` and `\ltimes`, and Fraktur letters are missing from the built-in fonts.
- Packages it doesn't know are ignored with a warning, so many journal templates need the TeX backend.

TeX backend:

- It needs TeXpresso's `texpresso-xetex` and a TeX installation. A plain `xetex` binary doesn't work, and neither is included in the release.
- It doesn't run on Windows or in the browser.
- Tests against a real TeX worker run by hand, not in CI.
- The frames around links are in the PDF, where viewers draw them on screen; the web page's preview does not show them. PDF/A-4 exports have none. They can sit a point or two tighter around the text than with `xelatex`.
- Form fields, comments, attached files, page background colours, page rotation and PostScript code, such as that of PSTricks, are left out, with a warning.
- Bookmarks that open other files or run actions do nothing; they give a warning, as do PDF dates and custom entries of the document information.
- While an edit is compiled, bookmarks of pages after the visible one stay as they were until those pages are done.
- Artificial slant, stretch and bold on OpenType fonts are not drawn; they give a warning.
- PDFs in a live session embed whole fonts, so a document with a large Chinese font can reach about 32 MB.
- Biber is slow to start: a small `biblatex` document took about 2.4 s to compile the first time.

Web editor:

- Label suggestions come from the open file only.
- Clicking a bibliography entry goes to the `\bibliography` line.
