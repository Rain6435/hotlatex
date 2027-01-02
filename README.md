# hotlatex (`hlx`)

An embeddable **Rust** (with a stable **C ABI**) hot-reloading LaTeX-to-PDF engine that dynamically updates **only affected PDF objects and spatial locations** when LaTeX source changes—eliminating full-PDF regeneration.

## Core Capabilities

- **Incremental PDF Updates (ISO 32000-2 §7.5.6):** Appends minimal delta revisions (only changed page content streams + $O(\log N)$ balanced Page Tree nodes + `/Type /XRef` stream) instead of regenerating the whole PDF.
- **Live Spatial Location Tracking (`hlx-spatial`):** Per-page R\*-tree index providing instant bidirectional source ↔ PDF coordinate mapping (`forward_lookup` & `backward_lookup`) and sub-page `DirtyRect` tile invalidation—even mid-edit or on partial compiles.
- **Dual-Track Pluggable Compiler Backends (`hlx-backend`):**
  1. **Pure-Rust Incremental Frontend (`hlx-backend-rust`):** `tree-sitter-latex` + `comemo` constrained memoization for sub-20 ms cross-platform & WASM-ready hot-reloading.
  2. **Checkpointed TeX Bridge (`hlx-backend-tex`):** TeXpresso-style `fork()`/CoW snapshot orchestration + XDV-to-Scene translation, for documents that need real LaTeX packages, TikZ or journal templates. Runs on Linux and macOS, and needs a TeX installation with TeXpresso's `texpresso-xetex`.
  3. **TeX in WebAssembly (`hlx-backend-wasmtex`):** the pdfTeX, LuaHBTeX and XeTeX of the web editor in a [Wasmtime](https://wasmtime.dev) sandbox, for full LaTeX without an installed TeX. The default of `hlx`, which downloads the engines, packages and fonts that a document needs. Compiling it needs Rust 1.98.
- **Standards-Compliant Export (`hlx-pdf-inc`):** Compacted single-xref export supporting **ISO 32000-2 (PDF 2.0)**, **PDF/A-4 (ISO 19005-4)**, and **PDF/UA-2 (ISO 14289-2)** Tagged PDFs with proper font subsetting.
- **Embeddable C SDK (`hlx-ffi`):** Opaque-handle C ABI with auto-generated `include/hotlatex.h` for embedding in C/C++, Swift, Electron/Node, Python, or custom native viewers.

## Quick Start

You need [Rust](https://rustup.rs) 1.98 or newer and a C compiler, but no TeX installation.

```bash
git clone https://github.com/Rain6435/hotlatex && cd hotlatex
cargo build --release -p hlx-cli

./target/release/hlx compile paper.tex   # writes paper.pdf
./target/release/hlx watch paper.tex     # updates the PDF on every save
```

`hlx --help` lists the other commands. To use hotlatex in a web app, a native app, a script or a server, see [docs/INTEGRATING.md](docs/INTEGRATING.md).

`hlx` typesets with real pdfLaTeX, XeLaTeX or LuaLaTeX, whichever the document needs. It downloads the engine, packages and fonts when a document first uses them, often about 25 MB, and keeps them, so later runs work offline. To use your own copy, build it with [`tools/xetex-wasm`](tools/xetex-wasm/README.md) and name its folder with `--tex-dir`, or its server with `HLX_TEX_URL`.

`--backend rust` chooses the built-in backend instead, which needs no files but covers only a part of LaTeX. `hlx` also uses it, with a warning, while it can't download anything. [CHANGELOG.md](CHANGELOG.md) lists the known limits of each backend.

### Platform Requirements (Full LaTeX)

`hlx` with the default `wasmtex` backend runs on Linux, macOS, and Windows (checked in CI on `macos-latest` and `windows-latest` via [`.github/workflows/cross-platform.yml`](.github/workflows/cross-platform.yml)). Each system needs:

| Requirement | Linux | macOS | Windows |
| --- | --- | --- | --- |
| **Build tools** | Rust 1.98+, C compiler (`gcc`/`cc`) | Rust 1.98+, Xcode Command Line Tools (`cc`) | Rust 1.98+, MSVC C compiler (`aws-lc-rs` uses `prebuilt-nasm`, so NASM is not required) |
| **TLS certificates** | System CA bundle (e.g. `ca-certificates`) via `rustls` platform verifier | System keychain / Security framework via `rustls` platform verifier | Windows certificate store via `rustls` platform verifier |
| **TeX file cache** (`HLX_TEX_CACHE` overrides) | `$XDG_CACHE_HOME/hotlatex` or `$HOME/.cache/hotlatex` | `~/Library/Caches/hotlatex` | `%LOCALAPPDATA%\hotlatex` |
| **Wasmtime module cache** | `$XDG_CACHE_HOME/wasmtime` or `$HOME/.cache/wasmtime` | `~/Library/Caches/BytecodeAlliance.wasmtime` | `%LOCALAPPDATA%\BytecodeAlliance\wasmtime\cache` |
| **Proxy settings** | `HTTP_PROXY` / `HTTPS_PROXY` / `NO_PROXY` | `HTTP_PROXY` / `HTTPS_PROXY` / `NO_PROXY` | `HTTP_PROXY` / `HTTPS_PROXY` / `NO_PROXY`, plus Windows system proxy (`win-system-proxy`) |
| **`hlx watch`** | Polling (50 ms) + `Ctrl-C`; atomic temp-file rename | Polling (50 ms) + `Ctrl-C`; atomic temp-file rename | Polling (50 ms) + `Ctrl-C`; avoid PDF viewers that hold an exclusive lock on the output PDF |

Set `HLX_TEX_URL` to use a mirror or empty (`HLX_TEX_URL=""`) to disable downloads, or pass `--tex-dir` / `HLX_TEX_DIR` to point to a local bundle. The optional native `--backend tex` (`hlx-backend-tex`) is Unix-only (Linux and macOS).

## Documentation

- **[docs/INTEGRATING.md](docs/INTEGRATING.md):** How to use hotlatex in your app or project.
- **[CHANGELOG.md](CHANGELOG.md):** What each release adds, and the known limits of each backend.
- **[ARCHITECTURE.md](ARCHITECTURE.md):** Full technical architecture, backend trade-off analysis, PDF standards & regulatory contracts, and system data flow.
- **[docs/tasks/README.md](docs/tasks/README.md):** The 22 engineering specifications (`T01`–`T22`) that hotlatex was built from, mostly by coding agents.
- **[CONTRIBUTING.md](CONTRIBUTING.md):** How to report bugs, build and send changes.

## Crate Map

```text
crates/
├── hlx-vfs/             # Virtual filesystem, dirty tracking, content-addressed bundle loader
├── hlx-span/            # Stable syntax node SpanIds + incremental line/col mapping
├── hlx-ps/              # PostScript interpreter for EPS figures and the pages of dvips, in pure Rust
├── hlx-index/           # Which indexes and glossaries MakeIndex has to sort, and how
├── hlx-shell/           # Answers the commands of LaTeX documents, such as those of minted
├── hlx-scene/           # Per-page Scene IR (glyphs, paths, images, tags, spans) + page hashing
├── hlx-spatial/         # Per-page R*-tree spatial index + DirtyRect tile invalidation
├── hlx-pdf-inc/         # ISO 32000-2 §7.5.6 incremental PDF patcher + Balanced Page Tree + Compactor
├── hlx-backend/         # CompilerBackend trait + Pure-Rust incremental LaTeX backend
├── hlx-backend-tex/     # Unix checkpointed XeTeX/Tectonic bridge (TeXpresso-style protocol)
├── hlx-backend-wasmtex/ # pdfTeX, LuaHBTeX and XeTeX in WebAssembly, run by Wasmtime with checkpoints
├── hlx-render/          # Incremental tile/page rasterizer (hayro)
├── hlx-engine/          # Two-speed orchestrator (fast viewport + async background convergence)
├── hlx-ffi/             # C ABI (extern "C") + cbindgen header generation (hotlatex.h)
├── hlx-wasm/            # WebAssembly (wasm-bindgen) SDK bindings for browser execution
└── hlx-cli/             # `hlx` command: compile, watch, export and bench
web/                     # Interactive hot-reload LaTeX editor & dirty-rect Canvas2D viewer
```

## Interactive Browser Editor (WASM)

Run the zero-backend hot-reload LaTeX editor locally in your browser (requires `wasm-pack` and Node.js 20+):

```bash
wasm-pack build crates/hlx-wasm --target web --out-dir ../../web/src/wasm-pkg
cd web && npm ci && npm run dev
```

The editor can also typeset with full LaTeX in the page, with all common packages and the output of pdfLaTeX. [`tools/xetex-wasm`](tools/xetex-wasm/README.md) explains how to build the files that this needs, and [`web/demo`](web/demo/README.md) how to put the editor online with them.

To run type-checking, tests, and build the production bundle:

```bash
cd web && npm run test && npm run build
```

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT license](LICENSE-MIT), at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in hotlatex by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without any additional terms or conditions.

Some bundled files have their own terms:

- The DejaVu fonts in `crates/hlx-backend/assets` are under the [Bitstream Vera license](crates/hlx-backend/assets/LICENSE-DEJAVU.txt). Apps that include hotlatex have to include this notice.
- The sRGB colour profile in `crates/hlx-pdf-inc/assets` is in the public domain ([CC0](crates/hlx-pdf-inc/assets/ICC-LICENSE)).

The full LaTeX engine for the web editor is not part of this repository or its releases. If you build and host it, its [own licenses](tools/xetex-wasm/README.md#licences) apply, among them the GPL.

Release archives list the licenses of all Rust crates they contain in `THIRD-PARTY-LICENSES.txt`. All are permissive, except that `hlx` contains [`option-ext`](https://crates.io/crates/option-ext) under the MPL 2.0.
