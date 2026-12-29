# hotlatex (`hlx`) — Technical Architecture & Design Decisions

## 1. Problem Statement

Traditional LaTeX toolchains (`pdflatex`, `xelatex`, `lualatex` + `latexmk`) treat document compilation as a batch pipeline:
1. Re-parse the entire preamble and TeX Live package hierarchy on every compile.
2. Execute the full document sequentially from byte 0.
3. Re-serialize the entire PDF (re-subsetting all fonts, rebuilding all object streams and cross-reference tables).
4. Force the viewer to re-parse and re-render the entire PDF, plus re-parse an external `.synctex.gz` sidecar file.

`hotlatex` (`hlx`) replaces this monolithic pipeline with an **embeddable, reactive, incremental document engine** in Rust (with a C ABI) where:
- Edits re-typeset only invalidated regions.
- Only changed pages emit new PDF content streams via **ISO 32000-2 §7.5.6 Incremental Updates**.
- Spatial source ↔ PDF coordinates update per-page in $<1\text{ ms}$ via an in-memory R\*-tree.
- Viewers repaint only modified `DirtyRect` tiles.

---

## 2. Backend Strategy Decision (Deep-Dive Analysis)

We evaluated four architectures against real-world 2024–2026 systems (**TeXpresso**, **Tectonic**, **Typst/`comemo`**, **TeXres**, and **Eddocu's Rust TeX-in-WASM**):

| Strategy | Compatibility | Hot-Reload Latency | Portability | Key Limitation |
| :--- | :--- | :--- | :--- | :--- |
| **Pure-Rust LaTeX Subset (`comemo`)** | Core LaTeX subset | **5–20 ms** | Linux, macOS, Windows, WASM | Cannot run arbitrary 30-year-old `.cls`/`.sty` or TikZ packages without reimplementing TeX82 + e-TeX. |
| **Clean-Room TeX82 in Rust (TeXres / Eddocu)** | High (~95%+ arXiv) | **10–50 ms** | All + WASM | Multi-year effort to achieve TeX82/e-TeX/pdfTeX parity; blocks progress on incremental PDF & spatial core. |
| **Checkpointed Real XeTeX/Tectonic (`fork()`)** | **~100%** (IEEE, ACM, TikZ, Beamer) | **20–100 ms** | Linux, macOS (Unix `fork()`) | Requires POSIX `fork()` (not native Windows/WASM) and an external TeX distribution/bundle. |
| **Dual-Track Behind `CompilerBackend` Trait (CHOSEN)** | **100% on Unix + Core everywhere** | **5–20 ms (Rust) / 20–100 ms (TeX)** | **All platforms + WASM** | Clean trait boundary isolates backend complexity from PDF/spatial/rendering core. |

### Why Dual-Track (`hlx-backend` + `hlx-backend-tex`) Is Optimal
1. **Decoupled Core (`hlx-scene` as the universal IR):** Just as Eddocu intercepts `\shipout` to emit structured box trees and Typst lowers everything to `Frame`s, our engine defines `PageScene` as the canonical per-page intermediate representation. All downstream subsystems (`hlx-spatial`, `hlx-pdf-inc`, `hlx-render`, `hlx-ffi`) consume `PageScene` and never know or care which backend produced it.
2. **Immediate End-to-End Velocity (Track 1 — `hlx-backend`):** Implementing a pure-Rust `tree-sitter-latex` + `comemo` incremental backend first requires zero external TeX Live installation, runs deterministically in CI on every OS, compiles to WASM, and validates our entire incremental PDF, spatial R\*-tree, renderer, and C FFI stack immediately.
3. **Full Ecosystem Compatibility (Track 2 — `hlx-backend-tex`):** Once the core pipeline is battle-tested, plugging in the TeXpresso-style checkpointed XeTeX/Tectonic worker (`OPEN`, `READ -> FORK`, `SEEN`, `CHLD`, `SPIC`/`GPIC`, `FLSH` + XDV-to-`PageScene` translator) immediately unlocks full legacy LaTeX/TikZ/journal-template support without altering any downstream crate.

---

## 3. System Architecture & Data Flow

```mermaid
flowchart TD
    Host["Host Application (Rust / C / C++ / Electron / WASM)"] -->|FFI / API| Engine["hlx-engine (Two-Speed Orchestrator)"]
    Engine --> VFS["hlx-vfs (In-Memory Overlays + Hashing)"]
    Engine --> Span["hlx-span (Stable SpanIds + Line Index)"]
    Engine --> Backend{"CompilerBackend Trait"}
    Backend --> RustBack["hlx-backend (Pure-Rust comemo)"]
    Backend --> TexBack["hlx-backend-tex (Checkpointed XeTeX)"]
    Backend --> WasmBack["hlx-backend-wasmtex (pdfTeX, LuaHBTeX and XeTeX in Wasmtime)"]
    WasmBack --> TexBack
    TexBack --> Ps["hlx-ps (PostScript Figures and Pages)"]
    RustBack --> Scene["hlx-scene (PageScene IR + Content Hashes + PageDiff)"]
    TexBack --> Scene
    Scene --> Spatial["hlx-spatial (Per-Page R*-Tree + DirtyRects)"]
    Scene --> PdfInc["hlx-pdf-inc (ISO 32000 §7.5.6 Incremental Patcher)"]
    Scene --> Compactor["hlx-pdf-inc::Compactor (Clean PDF 2.0 / PDF/A-4 / PDF/UA-2)"]
    PdfInc --> Render["hlx-render (hayro Incremental Tile Rasterizer)"]
    Spatial --> Render
```

### Key Architectural Invariants
1. **Stable Span Identity (`hlx-span`):** Never key layout caches on raw byte offsets (which shift on every edit). Assign locally-reassigned `SpanId`s to syntax nodes so unchanged subtrees preserve their cache keys.
2. **Balanced PDF Page Tree (`hlx-pdf-inc`):** Maintain a balanced B-tree of `/Pages` nodes (branching factor 8–16) so modifying, inserting, or deleting page $p$ in an $N$-page document rewrites only $O(\log N)$ `/Pages` dictionaries in an incremental update.
3. **Single XRef Style Per Session:** Always emit **pure Cross-Reference Streams** (`/Type /XRef`, ISO 32000-2 §7.5.8) across Revision 0 and all subsequent `/Prev`-chained revisions. Never mix classic `xref` tables and `/XRef` streams in the same file.
4. **Two-Mode Font Strategy (Solving the Subsetting Trap):**
   - *Live Session Mode:* Embed full/Identity-H CID fonts once in Revision 0 (or lazily append new font faces once). Subsequent edits to a page emit only the tiny compressed content stream (1–15 KB)—never re-embedding fonts when a new character or ligature is typed.
   - *Compaction / Export Mode:* Rewrite a clean single-xref PDF with proper OpenType font subsetting, `/ToUnicode` CMaps, clear-text XMP metadata, sRGB ICC Output Intent, and Tagged PDF structure trees.
5. **Two-Speed Execution (`hlx-engine`):**
   - *Fast Path:* Immediately compile/update the user's currently visible `viewport_page` (canceling stale work on new keystrokes), rebuild its `PageSpatialIndex`, append its PDF revision patch, and notify the renderer.
   - *Background Convergence Pass:* Asynchronously typeset remaining pages and iterate cross-references (`\ref`, `\cite`, TOC, floats) until fixed-point convergence (capped at 5 iterations), emitting background patches only for pages whose `content_hash` actually changed.

---

## 4. PDF Standards & Regulatory Compliance Matrix

| Standard | Scope | Where Enforced |
| :--- | :--- | :--- |
| **ISO 32000-2:2020 (PDF 2.0)** | Core syntax, §7.5.6 Incremental Updates, §7.5.8 XRef Streams, §7.7.3 Page Tree, §9.10.3 ToUnicode | `hlx-pdf-inc` (every revision validated via `hayro-syntax` + `qpdf --check`) |
| **ISO 19005-4 (PDF/A-4)** | Long-term archiving: embedded fonts, no encryption, clear-text XMP (`ISO 16684`), ICC Output Intent, no duplicate font subsets | `hlx-pdf-inc::Compactor` (`ExportProfile::PdfA4`) |
| **ISO 14289-2 (PDF/UA-2)** | Accessibility (EN 301 549 / BFSG / ADA): `/StructTreeRoot`, `/MarkInfo`, `BDC`/`EMC` marked content, `/Lang`, `/Alt` | `hlx-scene` (`StructTag`) → `hlx-pdf-inc::Compactor` (`ExportProfile::PdfUA2`) |
| **SafeDocs / Security** | Bounded recursion & cycle guards on `/Prev`, `/Parent`, XObject `/Do`; zip-bomb limits; deterministic serialization (`/ID`, sorted keys) | `hlx-pdf-inc` & `hlx-render` |
