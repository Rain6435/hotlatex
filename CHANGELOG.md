# Changelog

## Unreleased

### Built-in backend (also used by the web editor)

- **Lists and theorems:** nested, numbered and description lists, `\newtheorem` headings and counters, and proofs.
- **Text and macros:** accent commands, dashes, quotes, small caps, and your own commands and environments in text and math.
- **Undrawn content:** TikZ pictures, algorithms and images outside a figure show a labelled box instead of their source text.
- **Warnings:** content that is left out or simplified is reported, including unknown math commands and characters with no glyph.

### Web editor

- Moving the cursor in the source highlights that word or symbol in the PDF and scrolls to it.

## v0.2.0

The C header `include/hotlatex.h` is unchanged since v0.1.0.

### Built-in backend (also used by the web editor)

- **Math:** matrices, `cases`, stretchy delimiters, limits on big operators, accents, and aligned equations with numbering.
- **Citations:** `.bib` files, `\cite`, `\citep`, `\citet` and a reference list in the `plain`, `unsrt`, `abbrv` and `alpha` styles.
- **Layout:** two-column documents, floating figures and tables, and `booktabs` tables with multi-column cells.
- `\newline` now breaks the line.

### TeX backend (Linux and macOS)

- Runs a real TeXpresso XeTeX worker. On the three test papers used for comparison, every page is at least 99% similar to `xelatex` output.
- Embeds the document's own fonts. A font that can't be found is replaced by the built-in serif, with a warning.
- Draws colours, TikZ graphics and embedded PDF figures, and keeps `hyperref` links clickable.
- Runs BibTeX or Biber when the citations, `.bib` files or style change.

### Web editor

- Autocomplete for commands and environments, labels in `\ref`, and sources in `\cite`.
- Clicking the PDF selects the exact word, symbol or command in the source.

### Known limits

Built-in backend:

- A list nested inside another list is flattened into the outer one.
- `description` lists print their labels as plain text.
- Theorem-like environments print their text without a heading or number, and `proof` has no heading.
- Text accents written as commands, such as `\'e` or `\c{c}`, lose the accent, and `\ss` and `\o` print nothing. Accented characters typed directly, such as `é`, work.
- TikZ pictures are not drawn; their source text appears in the page instead.
- Packages it doesn't know are ignored with a warning, so many journal templates need the TeX backend.

TeX backend:

- It needs TeXpresso's `texpresso-xetex` and a TeX installation. A plain `xetex` binary doesn't work, and neither is included in the release.
- It doesn't run on Windows or in the browser.
- Tests against a real TeX worker run by hand, not in CI.
- The frames that `hyperref` draws around links are missing.
- Artificial slant, stretch and bold on OpenType fonts are not drawn; they give a warning.
- PDFs in a live session embed whole fonts, so a document with a large Chinese font can reach about 32 MB.
- Biber is slow to start: a small `biblatex` document took about 2.4 s to compile the first time.

Web editor:

- Label suggestions come from the open file only.
- Clicking a bibliography entry goes to the `\bibliography` line.
