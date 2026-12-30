# Sequential Agent Task Backlog (`T01` – `T28`)

This directory contains the authoritative, sequential engineering specifications for building **`hotlatex` (`hlx`)** from scratch to a production-grade hot-reloading LaTeX-to-PDF engine, browser WASM editor, and CLI/SDK release.

Every task file is mirrored 1:1 as a **GitHub Issue** grouped under **6 Milestones** (`T23` and later have no issue yet).

## Execution Order & Dependency Graph

```mermaid
flowchart TD
    T01["T01: Workspace & CI Setup"] --> T02["T02: hlx-vfs & hlx-span"]
    T02 --> T03["T03: hlx-scene IR & PageDiff"]
    T03 --> T04["T04: hlx-spatial R*-Tree & DirtyRects"]
    T03 --> T05["T05: hlx-pdf-inc Page Tree & Fonts"]
    T05 --> T06["T06: hlx-pdf-inc Incremental Updater"]
    T06 --> T07["T07: hlx-pdf-inc Compactor & Compliance"]
    T03 --> T08["T08: hlx-backend Trait & Rust Frontend"]
    T08 --> T09["T09: hlx-backend-tex Checkpointed Bridge"]
    T04 --> T10["T10: hlx-engine Two-Speed Orchestrator"]
    T06 --> T10
    T08 --> T10
    T06 --> T11["T11: hlx-render Incremental Rasterizer"]
    T04 --> T11
    T10 --> T12["T12: hlx-ffi C SDK & E2E Benchmarks"]
    T11 --> T12
    T07 --> T12
    T10 --> T13["T13: WASM Portability (backend + engine)"]
    T11 --> T13
    T13 --> T14["T14: hlx-wasm Bindings"]
    T14 --> T15["T15: Interactive Web Editor & Canvas Viewer"]
    T12 --> T16["T16: hlx CLI & v0.1.0 Release Workflow"]
    T14 --> T16
    T13 --> T17["T17: Advanced Math Layout (6B)"]
    T13 --> T18["T18: Native BibTeX & Citations (6B)"]
    T13 --> T19["T19: Two-Column, Floats & Rich Tables (6B)"]
    T09 --> T20["T20: Real XeTeX/Tectonic Worker & Bundles (6A)"]
    T16 --> T20
    T20 --> T21["T21: Full XDV & TikZ/PDF Specials (6A)"]
    T17 --> T22["T22: Academic Corpus & Parity Suite"]
    T18 --> T22
    T19 --> T22
    T21 --> T22
```

## Task Index

### Milestone 1: Core Infrastructure, Scene IR & Spatial Index *(Complete)*
| ID | File | Crate(s) | Depends On |
| :--- | :--- | :--- | :--- |
| **T01** | [T01-workspace-and-ci-setup.md](T01-workspace-and-ci-setup.md) | Workspace root | None |
| **T02** | [T02-hlx-vfs-and-span-system.md](T02-hlx-vfs-and-span-system.md) | `hlx-vfs`, `hlx-span` | T01 |
| **T03** | [T03-hlx-scene-ir-and-page-diffing.md](T03-hlx-scene-ir-and-page-diffing.md) | `hlx-scene` | T02 |
| **T04** | [T04-hlx-spatial-index-and-dirty-rects.md](T04-hlx-spatial-index-and-dirty-rects.md) | `hlx-spatial` | T03 |

### Milestone 2: ISO 32000-2 Incremental PDF Engine & Standards Compliance *(Complete)*
| ID | File | Crate(s) | Depends On |
| :--- | :--- | :--- | :--- |
| **T05** | [T05-hlx-pdf-balanced-page-tree-and-fonts.md](T05-hlx-pdf-balanced-page-tree-and-fonts.md) | `hlx-pdf-inc` | T03 |
| **T06** | [T06-hlx-pdf-incremental-updater.md](T06-hlx-pdf-incremental-updater.md) | `hlx-pdf-inc` | T05 |
| **T07** | [T07-hlx-pdf-compactor-and-compliance.md](T07-hlx-pdf-compactor-and-compliance.md) | `hlx-pdf-inc` | T06 |

### Milestone 3: Pluggable Compiler Backends (Dual-Track) *(Complete)*
| ID | File | Crate(s) | Depends On |
| :--- | :--- | :--- | :--- |
| **T08** | [T08-hlx-backend-trait-and-rust-latex-frontend.md](T08-hlx-backend-trait-and-rust-latex-frontend.md) | `hlx-backend` | T03 |
| **T09** | [T09-hlx-backend-checkpointed-tex-bridge.md](T09-hlx-backend-checkpointed-tex-bridge.md) | `hlx-backend-tex` | T08 |

### Milestone 4: Orchestrator, Incremental Renderer & Embeddable C FFI SDK *(Complete)*
| ID | File | Crate(s) | Depends On |
| :--- | :--- | :--- | :--- |
| **T10** | [T10-hlx-engine-two-speed-orchestrator.md](T10-hlx-engine-two-speed-orchestrator.md) | `hlx-engine` | T04, T06, T08 |
| **T11** | [T11-hlx-render-incremental-rasterizer.md](T11-hlx-render-incremental-rasterizer.md) | `hlx-render` | T04, T06 |
| **T12** | [T12-hlx-ffi-c-sdk-and-e2e-benchmarks.md](T12-hlx-ffi-c-sdk-and-e2e-benchmarks.md) | `hlx-ffi`, `examples/c_embed` | T07, T10, T11 |

### Milestone 5: Interactive Web/WASM Hot-Reload Editor & SDK Packaging *(Complete)*
| ID | File | Crate(s) / Dir | Depends On |
| :--- | :--- | :--- | :--- |
| **T13** | [T13-wasm-portability-backend-and-engine.md](T13-wasm-portability-backend-and-engine.md) | `hlx-backend`, `hlx-engine` | T08, T10, T11 |
| **T14** | [T14-hlx-wasm-bindings.md](T14-hlx-wasm-bindings.md) | `hlx-wasm` | T13 |
| **T15** | [T15-interactive-web-editor-and-viewer.md](T15-interactive-web-editor-and-viewer.md) | `web/` | T14 |
| **T16** | [T16-hlx-cli-and-release-workflow.md](T16-hlx-cli-and-release-workflow.md) | `hlx-cli`, `.github/workflows/release.yml` | T10, T12, T14 |

### Milestone 6: Production LaTeX Parity — Deep Pure-Rust Engine (6B) & Real XeTeX/Tectonic Worker (6A) *(Complete)*
| ID | File | Track | Crate(s) / Dir | Depends On |
| :--- | :--- | :---: | :--- | :--- |
| **T17** | [T17-advanced-math-layout.md](T17-advanced-math-layout.md) | 6B | `hlx-backend` | T08, T13 |
| **T18** | [T18-native-bibtex-and-citations.md](T18-native-bibtex-and-citations.md) | 6B | `hlx-backend` | T08, T13 |
| **T19** | [T19-twocolumn-floats-and-tables.md](T19-twocolumn-floats-and-tables.md) | 6B | `hlx-backend` | T08, T13 |
| **T20** | [T20-real-xetex-worker-and-bundle-loader.md](T20-real-xetex-worker-and-bundle-loader.md) | 6A | `hlx-backend-tex` | T09, T16 |
| **T21** | [T21-xdv-tikz-and-pdf-specials.md](T21-xdv-tikz-and-pdf-specials.md) | 6A | `hlx-backend-tex` | T20 |
| **T22** | [T22-academic-corpus-and-parity-suite.md](T22-academic-corpus-and-parity-suite.md) | 6A+6B | `tests/corpus/`, `web/` | T17, T18, T19, T21 |

### Milestone 7: Full LaTeX Everywhere *(Planned)*
The order and the owners are in the [plan](M7-plan.md). The choice of engine is in [ADR 1](../adr/0001-full-tex-engine.md), and the known failures are in [COVERAGE.md](../COVERAGE.md).

| ID | File | Crate(s) / Dir | Depends On |
| :--- | :--- | :--- | :--- |
| **T23** | [T23-reference-corpus-and-scoreboard.md](T23-reference-corpus-and-scoreboard.md) | `tools/coverage`, CI | T22 |
| **T24** | [T24-capability-model-and-fallback.md](T24-capability-model-and-fallback.md) | `hlx-backend`, `hlx-engine` | T10 |
| **T25** | [T25-webassembly-tex-host.md](T25-webassembly-tex-host.md) | `hlx-backend-wasmtex` (new) | T20, T21 |
| **T26** | [T26-pdftex.md](T26-pdftex.md) | `tools/pdftex-wasm`, `hlx-backend-wasmtex`, `hlx-backend-tex` | T21, T25 |
| **T27** | [T27-postscript-figures.md](T27-postscript-figures.md) | `hlx-ps` (new), `hlx-backend-tex`, `hlx-backend-wasmtex` | T25, T26 |
| **T28** | [T28-more-tex-files.md](T28-more-tex-files.md) | `tools/xetex-wasm`, `tools/pdftex-wasm`, `hlx-backend-wasmtex`, `hlx-backend-tex` | T26, T27 |
| **T29** | [T29-pdftex-in-the-web-page.md](T29-pdftex-in-the-web-page.md) | `web/`, `hlx-wasm`, `tools/xetex-wasm` | T26, T27, T28 |
| **T30** | [T30-transparency-groups.md](T30-transparency-groups.md) | `hlx-scene`, `hlx-pdf-inc`, `hlx-backend-tex` | T21, T26 |
| **T31** | [T31-indexes-and-glossaries.md](T31-indexes-and-glossaries.md) | `hlx-index` (new), `hlx-backend-wasmtex`, `hlx-wasm`, `web/`, `tools/xetex-wasm` | T26, T28, T29 |
| **T32** | [T32-biber.md](T32-biber.md) | `hlx-backend-wasmtex`, `web/`, `tools/biber-wasm` (new), `tools/xetex-wasm` | T26, T28, T29, T31 |
| **T33** | [T33-luahbtex.md](T33-luahbtex.md) | `hlx-backend-wasmtex`, `hlx-backend-tex`, `hlx-pdf-inc`, `web/`, `tools/luatex-wasm` (new), `tools/xetex-wasm` | T26, T28, T29, T32 |
| **T34** | [T34-latex-dvips.md](T34-latex-dvips.md) | `hlx-ps`, `hlx-backend-tex`, `hlx-backend-wasmtex`, `web/`, `tools/pdftex-wasm` | T26, T27, T29 |
| **T35** | [T35-code-listings-and-externalized-pictures.md](T35-code-listings-and-externalized-pictures.md) | `hlx-shell` (new), `hlx-backend-wasmtex`, `hlx-wasm`, `web/`, `tools/pygments-wasm` (new), `tools/xetex-wasm` | T29, T32, T34 |
| **T36** | [T36-full-latex-by-default.md](T36-full-latex-by-default.md) | `hlx-cli`, `tools/xetex-wasm` | T25, T26 |


## Agent Execution Protocol

Every agent picking up a task **must** follow these rules:
1. **Verify dependencies:** Confirm all prerequisite tasks in `Depends On` are merged to `main` and passing CI.
2. **Branch per task:** Create branch `feat/tXX-<short-slug>` from `main`.
3. **Read the entire spec first:** Implement every functional requirement, invariant, and edge case—do not skip error paths or bounds checks.
4. **Enforce safety & lints:** All pure-Rust crates must compile with `#![forbid(unsafe_code)]` (only `hlx-ffi` and Unix `fork()` shims in `hlx-backend-tex` may use `unsafe`, with `// SAFETY:` comments). Zero `cargo clippy --workspace --all-targets -- -D warnings` warnings.
5. **Prove acceptance criteria:** Run all unit, integration, and conformance tests specified in the task before opening a PR referencing `Closes #<issue-number>`.
