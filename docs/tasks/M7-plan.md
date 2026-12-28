# Milestone 7: plan and owners

The order follows from the first measurements in [COVERAGE.md](../COVERAGE.md): full LaTeX passes on 13 of
22 arXiv papers, the built-in backend on none. The real engines therefore come first.

## Phase 1: foundations

| Agent | Owns | Result |
| --- | --- | --- |
| Measurement | `tools/coverage`, CI for it (T23) | 200 arXiv papers, then 3,000; compared by page, word, graphics and link; a check that stops regressions |
| Full LaTeX host | new crate `hlx-backend-wasmtex` (T25) | full LaTeX in the CLI and the C library on Linux, macOS and Windows |
| pdfTeX | `tools/xetex-wasm` | real pdfTeX in WebAssembly with checkpoints, for papers that XeTeX only imitates |
| TeX output | `hlx-backend-tex` (XDV, graphics, fonts) | what is lost without a warning in COVERAGE.md is drawn or reported |
| PDF and images | `hlx-pdf-inc`, `hlx-scene` | interlaced and 16-bit PNG, bookmarks, named targets, transparency groups; one bad image no longer stops a document |
| Honest preview | `hlx-backend`, `hlx-engine` (T24) | the built-in backend marks its pages as provisional and full LaTeX replaces them |

First of all come two small fixes that affect many papers: keeping a supplied `.bbl` file, and
interlaced PNG images.

At most three agents build Rust at the same time, since the cloud machines have four cores. Each works on its
own branch and pull request. One further agent reviews against `AGENTS.md` and the task spec.

## Phase 2: breadth

In the order of how often the corpus needs it: LuaHBTeX, Biber, index and glossary tools, `latex` with
dvips, languages and fonts, form fields and attachments, sandboxed tools for `minted`. Fuzzing and random
edit tests start here and keep running.

## Phase 3: convergence

Sort the remaining failures by cause, fix them, repeat.

## Targets that need other words

| Target | Problem | Proposal |
| --- | --- | --- |
| Incremental PDF has the same bytes as a fresh one | A live PDF keeps its old revisions; that is what makes patches small | Same page hashes, same pixels, and the same bytes for the exported PDF |
| 100%, no exceptions | Documents that read the clock, the network or other programs have no single right result | 99.9% of a fixed corpus, with every failure listed |
| Edits settle in under 100 ms with full LaTeX | Holds for the edited page in most documents, not for edits of the preamble or for slow pictures | 100 ms for the edited page after an edit of text; report the rest separately |
| Offline with a pinned bundle | All of TeX Live is several gigabytes | Everything on demand with a cache, and a smaller set for offline use |
| Built-in backend never silently wrong | It sets every page a little differently from TeX | Its pages always count as a preview |
