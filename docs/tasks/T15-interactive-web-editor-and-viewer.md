# T15: Interactive Browser Hot-Reload Editor & Dirty-Rect Canvas Viewer (`web/`)

- **Milestone:** M5 — Interactive Web/WASM Hot-Reload Editor & SDK Packaging
- **Directory:** `web/`
- **Depends On:** T14
- **Labels:** `milestone:5`, `web-ui`, `wasm`, `priority:critical`

---

## 1. Objective & Architectural Role

Build a sleek, zero-backend, browser-native **Interactive Hot-Reload LaTeX Editor & Incremental PDF Canvas Viewer** under `web/` (Vite + TypeScript) powered by **`hlx-wasm`** running inside a dedicated **Web Worker**.

This is the flagship interactive demonstration of `hotlatex`: users type LaTeX in a split-pane editor and watch **only the edited lines/dirty rectangles repaint in real time** (with an optional visual "Flash Dirty Rects" inspector overlay, live latency/patch-size telemetry HUD, bidirectional cursor ↔ PDF sync, and one-click PDF/A-4 + PDF/UA-2 export).

---

## 2. Detailed Functional Specification

### 2.1 Web Worker Architecture (`web/src/worker/hlx.worker.ts`)
- Load the compiled `hlx-wasm` module (`wasm-pack build crates/hlx-wasm --target web --out-dir ../../web/src/wasm-pkg`) inside a dedicated ES Module Web Worker so the browser UI thread stays 100% responsive at 60 FPS.
- Maintain the live session PDF `Uint8Array` buffer (and optionally append incoming `patchBytes` at `baseOffset` to prove true zero-rewrite streaming in browser memory!).
- Expose a typed request/response protocol over `postMessage` (transferring `ArrayBuffer`s for RGBA pixel data and PDF bytes with zero copy):
  - `init` / `openRoot`
  - `applyEdit` (computes minimal text delta from editor change, invokes `engine.apply_edit`, renders ONLY the returned `dirtyRects` via `engine.render_region`, and posts back `{ revision, patchSizeBytes, latencyMs, dirtyRegions: Array<{ pageIndex, offsetX, offsetY, width, height, rgba }>, diagnostics, pageCount }`)
  - `driveBackground` (debounced 150 ms after typing pauses)
  - `renderPage` (on initial load, scroll-into-view, or zoom change)
  - `forwardSync` & `backwardSync`
  - `exportPdf` (`standard` | `pdf-a4` | `pdf-ua2` | `pdf-a4-ua2` | `live-session`)

### 2.2 Split-Pane Editor & Viewer UI (`web/src/`)
1. **Left Pane — LaTeX Editor:**
   - Clean, responsive code editor (CodeMirror 6 with line numbers, bracket matching, and diagnostic gutter/underline decorations — lightweight and fast).
   - **Incremental Edit Forwarding:** Emit exact `(startByte, endByte, replacement)` UTF-8 byte deltas to the Web Worker on every edit rather than re-sending the entire document string.
   - **Template Switcher:** Preloaded sample documents showcasing `hotlatex` capabilities:
     1. *Academic Paper* (multi-page sections, `\label`/`\ref`, math equations, tables, lists)
     2. *50-Page Stress Test* (proves sub-20 ms hot-reloading and < 15 KB incremental patches on large documents!)
     3. *Accessible Report* (headings, figures with alt text, formulas ready for PDF/A-4 + PDF/UA-2 export).
   - **Diagnostics Panel:** Clickable error/warning list jumping directly to `line:col` with fuzzy command suggestions.
2. **Right Pane — Incremental Canvas2D PDF Viewer:**
   - Multi-page scrollable viewport with zoom controls (`75%`–`200%`, HiDPI `window.devicePixelRatio` aware) and automatic `IntersectionObserver` calling `set_viewport(firstVisible, lastVisible)`.
   - **True Dirty-Rect Compositing:** On `applyEdit` updates, composite ONLY the received dirty strips onto the target page's `<canvas>` via `ctx.putImageData(new ImageData(rgba, w, h), offsetX, offsetY)` without clearing or repainting the rest of the page!
   - **"Flash Dirty Rects" Inspector Toggle:** When enabled, briefly outlines each repainted `DirtyRect` in translucent amber/cyan (fading over 400 ms) so users and engineers can *visually see* incremental rendering in action.
   - **Bidirectional Sync Overlays:**
     - Moving the editor cursor triggers `forwardSync` and highlights the exact target PDF rect on the canvas (scrolling into view on demand).
     - Clicking anywhere on a PDF page canvas triggers `backwardSync`, highlights the clicked box, and moves the editor cursor to the exact `line:col`.
3. **Top Telemetry & Export Bar:**
   - Live metrics badges: **Hot-Reload Latency (`ms`)**, **Last Patch Size (`B` / `KB`)**, **Revisions (`%%EOF` count)**, **Page Count**.
   - Export dropdown: Download **Live Session PDF** (with incremental revisions), **Compacted PDF 2.0**, or **PDF/A-4 + PDF/UA-2**.

### 2.3 Build & Dev Scripts (`web/package.json`)
- Provide `npm run build:wasm` (runs `wasm-pack build`), `npm run dev` (Vite dev server), `npm run build` (TypeScript typecheck `tsc --noEmit` + Vite production bundle), and `npm run test` (Vitest unit tests for UTF-8 byte-delta calculation & worker protocol).

---

## 3. Edge Cases & Constraints
- **UTF-16 vs UTF-8 offset conversion:** JavaScript strings are UTF-16 while `hlx-vfs` expects UTF-8 byte offsets! Provide a rock-solid, unit-tested `utf16OffsetToUtf8ByteOffset` helper in TypeScript so multi-byte Unicode (Greek letters, math symbols, emoji) never corrupt `apply_edit` byte ranges.
- **No external CDN / server required:** All assets, fonts, and WASM bundle run 100% locally in the browser.
- **Clean styling:** Modern dark/light developer-grade UI with resizable split pane, crisp typography, and zero layout flicker during live typing.

---

## 4. Non-Goals / Out of Scope
- Do **not** build user accounts, cloud storage, or collaborative CRDT sync (local browser-only showcase).

---

## 5. Acceptance Criteria & Verification
1. `wasm-pack build crates/hlx-wasm --target web --out-dir ../../web/src/wasm-pkg` succeeds cleanly.
2. `cd web && npm ci && npm run test && npm run build` exits `0` with zero TypeScript or Vite bundling errors.
3. Unit tests in `web/` verify `utf16OffsetToUtf8ByteOffset` across ASCII, multi-byte Unicode (Greek/CJK/emoji), and CRLF.
4. Manual/automated smoke test confirms: opening the app renders the initial document, typing in the editor updates the canvas via `putImageData` dirty rects with live latency/patch-size badges updating, clicking the canvas syncs back to the editor, and clicking Export downloads a valid PDF.
5. Update `README.md` with clear 2-command instructions to build and launch the interactive browser demo.
