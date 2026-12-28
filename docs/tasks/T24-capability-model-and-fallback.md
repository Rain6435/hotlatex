# T24: Capability model and fallback

- **Milestone:** M7: Full LaTeX everywhere
- **Where:** `hlx-backend`, `hlx-engine`, and the bindings that expose the result
- **Depends on:** T10. The fallback itself needs an engine for full LaTeX, see T25.

## Objective

The built-in backend never shows a wrong page as if it were right.

## Specification

1. **Registry.** One table with every class, package, option, environment and command that the
   backend accepts, each `full`, `partial` or `unsupported`. Whatever is not listed is unsupported.
   This replaces the ignore lists in `text.rs` and the silent default branches in `eval.rs`,
   `flow.rs` and `math.rs`.
2. **Report.** Evaluation notes each use of a partial or unsupported entry with its source location,
   also when the content comes from a macro or from the paragraph cache.
3. **Diagnostics.** New stable codes for ignored settings and dropped content.
4. **Decision.** The engine marks each page as final, provisional or incomplete, and names the
   backend that made it. A document with unsupported content goes to full LaTeX if there is
   an engine. Without one, the page stays incomplete and says why.
5. **Switch.** Pages of the two backends are never mixed in one PDF revision. The whole document
   changes over when full LaTeX has the visible pages. Source positions and diagnostics change with it.

## Out of scope

New LaTeX features in the built-in backend.

## Acceptance

- Every row of "Built-in backend, without a warning" in `docs/COVERAGE.md` gives a diagnostic.
- A test compares the registry with the commands that the evaluator handles and fails on a gap.
- On the corpus of T23, no page that is marked final differs from the reference.
