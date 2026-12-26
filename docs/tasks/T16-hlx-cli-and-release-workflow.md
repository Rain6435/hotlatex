# T16: `hlx` CLI Tool & Automated `v0.1.0` Release Workflow

- **Milestone:** M5 — Interactive Web/WASM Hot-Reload Editor & SDK Packaging
- **Crate(s):** `crates/hlx-cli`, `.github/workflows/release.yml`
- **Depends On:** T10, T12, T14
- **Labels:** `milestone:5`, `cli`, `release`, `crate:hlx-cli`

---

## 1. Objective & Architectural Role

Package `hotlatex` (`hlx`) for developers, CI pipelines, and real-world testing by adding:
1. **`hlx-cli` (`hlx` binary):** A fast command-line tool to compile LaTeX documents, run a live incremental file-watching hot-reload session (streaming append-only ISO 32000-2 patches directly onto disk!), export compliant PDF/A-4 + PDF/UA-2 files, and benchmark any real `.tex` file.
2. **Automated Release Workflow (`.github/workflows/release.yml`):** Builds and publishes precompiled `libhlx_ffi` (`cdylib`/`staticlib`), `include/hotlatex.h`, `hlx` CLI binaries (Linux & macOS), and the `hlx-wasm` web package on GitHub Releases when a `v*` tag is pushed.

---

## 2. Detailed Functional Specification

### 2.1 `hlx` CLI Subcommands (`crates/hlx-cli`)
Enforce `#![forbid(unsafe_code)]`, `[lints] workspace = true`, and use `clap` (derive) for clean argument parsing:

1. **`hlx compile <input.tex> [-o <output.pdf>] [--backend rust|tex] [--xetex-bin <path>]`:**
   - Compiles `<input.tex>` via `HotLatexEngine`, writes the resulting PDF to `<output.pdf>` (default `<stem>.pdf`), and prints formatted rustc-style diagnostics (with file:line:col and fuzzy suggestions) plus compile latency and page count.
2. **`hlx watch <input.tex> [-o <output.pdf>] [--backend rust|tex] [--viewport-page <n>]`:**
   - Initializes Revision 0 on disk, watches `<input.tex>` (and any `\input`-referenced project files) for changes, computes minimal diff, and **appends each `RevisionPatch` directly at `base_byte_offset`** to `<output.pdf>` (re-writing only on `SessionCompacted`).
   - Prints a compact single-line telemetry update per edit: `[rev=3] +912 B appended in 6.4 ms (dirty: page 2, 1 rect) | 0 errors`.
3. **`hlx export <input.tex> -o <output.pdf> --profile <standard|pdf-a4|pdf-ua2|pdf-a4-ua2> [--title ...] [--author ...] [--lang en-US]`:**
   - Compiles and runs `hlx-pdf-inc::Compactor` with the selected compliance profile, reporting exact `ComplianceViolation` items with non-zero exit code if required metadata is missing.
4. **`hlx bench <input.tex> [--iterations 20]`:**
   - Measures and prints a table of cold compile time, warm single-word edit latency, incremental PDF patch byte size, and per-page spatial sync latency on the user's own `.tex` file.

### 2.2 Automated Release Workflow (`.github/workflows/release.yml`)
Triggered on `push` tags matching `v*` (plus `workflow_dispatch` for dry-run testing):
1. **Matrix Native Builds (`ubuntu-latest`, `macos-latest`):**
   - Builds `hlx-ffi` (`--release`) and `hlx-cli` (`--release`).
   - Packages `hotlatex-sdk-<target>.tar.gz` containing `libhlx_ffi.*`, `include/hotlatex.h`, `examples/c_embed/main.c`, and `hlx` binary + SHA-256 checksums.
   - Smoke-tests `examples/c_embed/main.c` against the release artifact before uploading!
2. **WASM Package Build (`ubuntu-latest`):**
   - Runs `wasm-pack build crates/hlx-wasm --target web --release` and packages `hotlatex-wasm-<version>.tar.gz` + SHA-256 checksum.
3. **GitHub Release Publishing:**
   - On tag push (`v*`), attaches all tarballs and `SHA256SUMS.txt` to a GitHub Release via `softprops/action-gh-release` (or `gh release create`).

---

## 3. Edge Cases & Constraints
- **Clean exit codes:** Return `0` on success, `1` on compile/compliance/I/O errors, `2` on invalid CLI arguments.
- **Ctrl-C graceful shutdown:** `hlx watch` shuts down cleanly (triggering `Drop` so `hlx-backend-tex` reaps any child snapshot processes cleanly).
- **Zero `unsafe`.**

---

## 4. Non-Goals / Out of Scope
- Do **not** publish to crates.io or npm automatically in v0.1.0 (GitHub Release artifacts only).

---

## 5. Acceptance Criteria & Verification
1. **CLI integration tests (`crates/hlx-cli/tests/`):**
   - `hlx compile` produces a valid PDF passing `qpdf --check`.
   - `hlx export --profile pdf-a4-ua2 --title "Test" --lang en-US` produces a valid single-`%%EOF` compliant PDF passing `qpdf --check`; omitting `--title` exits non-zero with a clear compliance message.
   - `hlx bench` runs cleanly on a test `.tex` file and outputs latency & patch-size summary.
2. **Release workflow validation:** `.github/workflows/release.yml` is valid YAML and all build/package steps match workspace crate paths.
3. **Full workspace checks:** `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, and `cargo test --workspace` all exit `0`.
