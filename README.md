# hotlatex (`hlx`)

An embeddable **Rust** (with a stable **C ABI**) hot-reloading LaTeX-to-PDF engine that dynamically updates **only affected PDF objects and spatial locations** when LaTeX source changes—eliminating full-PDF regeneration.

## Core Capabilities

- **Incremental PDF Updates (ISO 32000-2 §7.5.6):** Appends minimal delta revisions (only changed page content streams + $O(\log N)$ balanced Page Tree nodes + `/Type /XRef` stream) instead of regenerating the whole PDF.
- **Live Spatial Location Tracking (`hlx-spatial`):** Per-page R\*-tree index providing instant bidirectional source ↔ PDF coordinate mapping (`forward_lookup` & `backward_lookup`) and sub-page `DirtyRect` tile invalidation—even mid-edit or on partial compiles.
- **Dual-Track Pluggable Compiler Backends (`hlx-backend`):**
  1. **Pure-Rust Incremental Frontend (`hlx-backend-rust`):** `tree-sitter-latex` + `comemo` constrained memoization for sub-20 ms cross-platform & WASM-ready hot-reloading.
  2. **Checkpointed TeX Bridge (`hlx-backend-tex`):** TeXpresso-style `fork()`/CoW snapshot orchestration + XDV-to-Scene translation, for documents that need real LaTeX packages, TikZ or journal templates. Runs on Linux and macOS, and needs a TeX installation with TeXpresso's `texpresso-xetex`.
- **Standards-Compliant Export (`hlx-pdf-inc`):** Compacted single-xref export supporting **ISO 32000-2 (PDF 2.0)**, **PDF/A-4 (ISO 19005-4)**, and **PDF/UA-2 (ISO 14289-2)** Tagged PDFs with proper font subsetting.
- **Embeddable C SDK (`hlx-ffi`):** Opaque-handle C ABI with auto-generated `include/hotlatex.h` for embedding in C/C++, Swift, Electron/Node, Python, or custom native viewers.

## Documentation & Agent Roadmap

- **[CHANGELOG.md](CHANGELOG.md):** What each release adds, and the known limits of each backend.
- **[ARCHITECTURE.md](ARCHITECTURE.md):** Full technical architecture, backend trade-off analysis, PDF standards & regulatory contracts, and system data flow.
- **[docs/tasks/README.md](docs/tasks/README.md):** Master sequential backlog of **12 detailed engineering specifications** (`T01`–`T12`) designed for autonomous coding agents to implement one after the other (mirrored 1:1 in GitHub Issues and Milestones).

## Crate Map

```text
crates/
├── hlx-vfs/             # Virtual filesystem, dirty tracking, content-addressed bundle loader
├── hlx-span/            # Stable syntax node SpanIds + incremental line/col mapping
├── hlx-scene/           # Per-page Scene IR (glyphs, paths, images, tags, spans) + page hashing
├── hlx-spatial/         # Per-page R*-tree spatial index + DirtyRect tile invalidation
├── hlx-pdf-inc/         # ISO 32000-2 §7.5.6 incremental PDF patcher + Balanced Page Tree + Compactor
├── hlx-backend/         # CompilerBackend trait + Pure-Rust incremental LaTeX backend
├── hlx-backend-tex/     # Unix checkpointed XeTeX/Tectonic bridge (TeXpresso-style protocol)
├── hlx-render/          # Incremental tile/page rasterizer (hayro)
├── hlx-engine/          # Two-speed orchestrator (fast viewport + async background convergence)
├── hlx-ffi/             # C ABI (extern "C") + cbindgen header generation (hotlatex.h)
└── hlx-wasm/            # WebAssembly (wasm-bindgen) SDK bindings for browser execution
web/                     # Interactive hot-reload LaTeX editor & dirty-rect Canvas2D viewer
```

## Interactive Browser Editor (WASM)

Run the zero-backend hot-reload LaTeX editor locally in your browser (requires `wasm-pack` and Node.js 20+):

```bash
wasm-pack build crates/hlx-wasm --target web --out-dir ../../web/src/wasm-pkg
cd web && npm ci && npm run dev
```

The editor can also typeset with full LaTeX in the page, with all common packages and the output of pdfLaTeX. [`tools/xetex-wasm`](tools/xetex-wasm/README.md) explains how to build the files that this needs.

To run type-checking, tests, and build the production bundle:

```bash
cd web && npm run test && npm run build
```

