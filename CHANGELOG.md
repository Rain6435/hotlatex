# Changelog

## Unreleased

### Web editor

- Typesets with full LaTeX in the page: XeTeX runs in the browser and downloads the packages and fonts that a document needs. This needs files that are built and hosted separately; see [`tools/xetex-wasm`](tools/xetex-wasm/README.md).
- Can be put online as a public demo on a free host; see [`web/demo`](web/demo/README.md).
- Shows one pane at a time on phones, with a switch between the source and the PDF.
- Fits pages to the width of the viewer with the zoom level "Fit".
- Tries again when a download of the full LaTeX engine fails or stalls.
- Keeps the finished bibliography (`.bbl`) of a project whose `.bib` file is missing, as in most papers from arXiv.
- Opens your own `.tex` files and zipped projects, such as those from Overleaf.

- Shows edits sooner with full LaTeX: in a 130-page document, a change shows after about 60 ms instead of 190, because typing no longer waits for work on later pages.
- Needs about 40% less memory with full LaTeX, and opens documents faster.
- Combines edits while the engine is busy, and compiles the document again if an edit fails.
- Looks for full LaTeX again when the server can't be reached at first.
- Needs a browser with WebAssembly SIMD: Chrome 91, Firefox 89, Safari 16.4 or newer. This also holds for the `hlx-wasm` package.

### Engine

- Repeats less work after an edit: unchanged pages are no longer compared, hashed or matched with the source again.
- Drops cached paragraphs that a long editing session no longer needs.
- Limits deeply nested math, `@string` values and macros that expand endlessly, with a warning, instead of running out of stack, memory or time.
- Applies the transparent colour of grey and RGB PNG images.
- Reads all kinds of PNG images: interlaced ones, and those with 1, 2, 4 or 16 bits per value. 16-bit colours are stored with 8 bits.
- An image that can't be read no longer stops the PDF from updating. A crossed-out box takes its place, and a warning says why, and names the file if it is part of the project. PDF/A and PDF/UA export still fail instead.
- Rejects export dates that don't exist, such as 31 February.
- **Rust API:** `CompileOutput` has no `document` field any more. Use `pages`, or `to_document_scene()`.

### TeX backend

- Draws gradients, patterns, soft masks and transparency.
- Draws smooth `pgfplots` surfaces (`shader=interp`), which were missing.
- Warns once when a document uses something that is not written yet, such as form fields, comments, bookmarks, document information, page background colours, page rotation or PostScript specials. These were left out without a word.
- Reports these and its other warnings in the web page too, where they were never shown.
- Keeps the frames that `hyperref` draws around links, with their width, colour and dashes. They are not printed.
- **Rust API:** `LinkAnnotation` has a new field, `border`.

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
- Bookmarks, the PDF title and author, page labels, form fields, comments, attached files, page background colours, page rotation and PostScript specials are left out, with a warning.
- Artificial slant, stretch and bold on OpenType fonts are not drawn; they give a warning.
- PDFs in a live session embed whole fonts, so a document with a large Chinese font can reach about 32 MB.
- Biber is slow to start: a small `biblatex` document took about 2.4 s to compile the first time.

Web editor:

- Label suggestions come from the open file only.
- Clicking a bibliography entry goes to the `\bibliography` line.
