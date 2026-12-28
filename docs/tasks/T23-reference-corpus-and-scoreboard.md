# T23: Reference corpus and scoreboard

- **Milestone:** M7: Full LaTeX everywhere
- **Where:** `tools/coverage`, `docs/COVERAGE.md`, CI
- **Depends on:** T22

## Objective

Measure how many real documents each engine sets like a real TeX Live, so that coverage is a number.

## Specification

1. **Manifest.** `corpus.json` lists each document with its source, SHA-256, licence, category, year,
   engine and main file. Documents are downloaded on demand and never committed. Start with 200
   documents, then 3,000 or more.
2. **Reference.** A pinned TeX Live image compiles each document with a fixed `SOURCE_DATE_EPOCH`,
   without shell access and network. Documents that fail there leave the corpus, with the reason.
3. **Comparison.** Page count, text in order, word positions, link targets, bookmarks, and the
   rendered pages at a fixed resolution. Tolerances are set once, on pairs of reference runs
   from two engines, and are part of the manifest.
4. **Classes of failure.** Crash, timeout, error, page count, text, position, graphics, font, link, colour.
5. **Result.** Per category and engine: built-in alone, full LaTeX alone, and combined, with the
   times for the first page, the whole document and an edit. A pull request fails if a document that
   passed no longer does.
6. **Edits.** Seeded random edits, after which the pages must be equal to those of a fresh start.

## Constraints

- The live PDF keeps its old revisions by design, so its bytes cannot equal those of a fresh compile.
  The edit test compares page hashes, rendered pages and the exported PDF.
- To claim 99.9% with 95% confidence takes about 3,000 documents without any failure, or more with some.

## Out of scope

Fixing what the scoreboard finds.

## Acceptance

- Two runs give the same result file, apart from times.
- A change that breaks one feature on purpose turns the check red and names the class of failure.
