# Using hotlatex in your app or project

| You have | Use | Full LaTeX |
|---|---|---|
| A web app | [The web engine](#web-apps), running in the browser | Yes, if you host the TeX files |
| A LaTeX project, a script or a server | [The `hlx` command](#projects-scripts-and-servers) | Yes |
| A native app (C, C++, Swift, …) | [The C library](#native-apps) | Built-in engine, or your own TeXpresso |

"Full LaTeX" is real pdfTeX, XeTeX or LuaHBTeX. The built-in engine starts faster and needs no
other files, but covers only a part of LaTeX and looks different.

## Web apps

Everything runs in the browser, so you need no compile server. There is no npm package yet: your
app takes the source from this repository. These steps assume Vite and TypeScript.

### 1. Add the source and build the engine

You need Rust 1.98 or newer and [wasm-pack](https://rustwasm.github.io/wasm-pack/installer/).

```sh
git submodule add https://github.com/Rain6435/hotlatex vendor/hotlatex
wasm-pack build vendor/hotlatex/crates/hlx-wasm --target web --out-dir ../../web/src/wasm-pkg
npm install fflate
```

Run the `wasm-pack` command again after you update the submodule, also in your CI.

In `vite.config.ts`:

```ts
import { defineConfig } from 'vite';

export default defineConfig({
  worker: { format: 'es' },
  build: { target: 'es2022' },
});
```

In `tsconfig.json`, set `"allowImportingTsExtensions": true` (with `"noEmit": true`), and include
`"WebWorker"` and `"DOM.AsyncIterable"` in `lib`.

### 2. Host the TeX files (for full LaTeX)

Skip this to use the built-in engine only.

Build the files with [`tools/xetex-wasm`](../tools/xetex-wasm/README.md) and
[`tools/pdftex-wasm`](../tools/pdftex-wasm/README.md), and put the result at `public/tex`. Some
documents also need [LuaTeX](../tools/luatex-wasm/README.md),
[Biber](../tools/biber-wasm/README.md) or [Pygments](../tools/pygments-wasm/README.md). The full set
is about 19,000 files and 1.8 GB. A browser downloads only what a document uses, often about 15 MB.

To host them elsewhere, set `VITE_TEX_URL` to that folder, with a `/` at the end. Another origin has
to send CORS headers. The public demo does not, so a web app cannot borrow its files.

Whoever hosts the files distributes GPL programs and has to offer their source next to them. See
[the licences](../tools/xetex-wasm/README.md#licences), and [`web/demo`](../web/demo/README.md) for
a site that does this.

### 3. Show a live preview

Save this as `src/preview.ts`. It opens a document, and then typesets whatever you pass to
`update`. Updates that arrive while TeX is busy are combined, so you can call it on every
keystroke or token.

```ts
import type {
  PatchUpdateResponseData,
  TypesettingEngine,
  VirtualAsset,
  WasmDiagnostic,
} from '../vendor/hotlatex/web/src/types/protocol.ts';
import { PdfCanvasViewer } from '../vendor/hotlatex/web/src/ui/viewer.ts';
import { computeMinimalUtf8Edit } from '../vendor/hotlatex/web/src/utils/utf8.ts';
import { HlxWorkerClient } from '../vendor/hotlatex/web/src/worker/workerClient.ts';

export interface PreviewOptions {
  /** A scrolling element with a fixed height. */
  container: HTMLElement;
  source: string;
  /** Images, `.bib` files, classes and so on, by the paths that the source uses. */
  assets?: VirtualAsset[];
  /** `xetex` is full LaTeX, `builtin` needs no TeX files. */
  engine?: TypesettingEngine;
  onDiagnostics?: (diagnostics: WasmDiagnostic[]) => void;
}

export async function createPreview(options: PreviewOptions) {
  const { container, assets = [], engine = 'xetex', onDiagnostics = () => {} } = options;
  const worker = new HlxWorkerClient();
  const viewer: PdfCanvasViewer = new PdfCanvasViewer({
    container,
    onViewportChange: (first, last) => void worker.setViewport(first, last),
    onRequestPage: (page, dpi) =>
      void worker.renderPage(page, dpi).then(
        (bitmap) => viewer.paintFullPage(bitmap),
        () => viewer.renderFailed(page, dpi),
      ),
    onCanvasClick: () => {},
  });

  let latest = options.source;
  let applied = '';
  let fileId = 0;
  let busy = false;
  let inBackground = false;

  async function open(): Promise<void> {
    const source = latest;
    const result = await worker.openRoot('main.tex', source, assets, engine);
    fileId = result.fileId;
    applied = source;
    viewer.setDocument(result.pageSizes);
    onDiagnostics(result.diagnostics);
  }

  function show(result: PatchUpdateResponseData): void {
    viewer.syncPages(result.pageCount, result.pageSizes);
    if (result.compacted) viewer.invalidateAllPages();
    else if (result.dirtyRects.length > 0) {
      viewer.applyDirtyRegions(result.dirtyRegions, result.dirtyRects);
    }
    onDiagnostics(result.diagnostics);
  }

  /** Typesets the newest source, then finishes the later pages and the references. */
  async function run(): Promise<void> {
    if (busy) return;
    busy = true;
    try {
      let passes = 0;
      for (;;) {
        const source = latest;
        const edit = computeMinimalUtf8Edit(applied, source);
        if (edit) {
          passes = 0;
          try {
            show(await worker.applyEdit(fileId, [edit], viewer.currentDpi));
            applied = source;
          } catch {
            await open();
          }
          continue;
        }
        inBackground = true;
        const result = await worker.driveBackground(viewer.currentDpi);
        inBackground = false;
        if (result.interrupted) continue;
        if (result.changed || result.compacted) show(result);
        // The built-in engine stops after a few passes; TeX ends by itself.
        passes += 1;
        if (latest === applied && (result.converged || (engine === 'builtin' && passes >= 6))) {
          break;
        }
      }
    } finally {
      inBackground = false;
      busy = false;
    }
  }

  await worker.init();
  busy = true;
  await open();
  busy = false;
  void run();

  return {
    update(source: string): void {
      latest = source;
      // Makes room for the edit if TeX is working on later pages.
      if (inBackground) worker.interrupt();
      void run();
    },
    /** `standard`, `pdf-a4`, `pdf-ua2` or `pdf-a4-ua2`. */
    exportPdf: (profile: 'standard' | 'pdf-a4' | 'pdf-ua2' | 'pdf-a4-ua2' = 'standard') =>
      worker.exportPdf(profile).then((result) => result.pdfBytes),
    dispose(): void {
      viewer.dispose();
      worker.dispose();
    },
  };
}
```

Use it with any editor or form:

```ts
const preview = await createPreview({
  container: document.getElementById('preview')!,
  source: renderCv(data), // your own function that returns LaTeX
});
form.addEventListener('input', () => preview.update(renderCv(data)));
```

The viewer needs these styles:

```css
#preview { height: 100vh; overflow: auto; }
.pdf-page-stack { display: flex; flex-direction: column; align-items: center; gap: 20px; width: max-content; min-width: 100%; }
.page-frame { position: relative; overflow: hidden; background: #fff; box-shadow: 0 4px 18px rgb(0 0 0 / 25%); }
.page-canvas { display: block; width: 100%; height: 100%; }
.page-overlay { position: absolute; inset: 0; pointer-events: none; }
.dirty-flash-box, .sync-highlight-box { position: absolute; }
```

If user data goes into the LaTeX, escape `\ { } $ & # ^ _ % ~` first. Otherwise a `%` or `&` in a
job title breaks the document.

The engine choice is yours: `createPreview` does not fall back by itself. To check whether the TeX
files are there, call `probeTexFiles` from `web/src/utils/texProbe.ts`.

### 4. Stream AI edits into the document

Your app calls the model and keeps the API key, preferably on your server. hotlatex only takes the
text. Half-written LaTeX is completed for the preview, and the finished reply is typeset as it is.

**With any editor.** `before` and `after` are the text around the place that the reply fills:

```ts
import { previewLatex, signaturesOf } from '../vendor/hotlatex/web/src/latex/streamPreview.ts';

const signatures = signaturesOf(before); // knows your \newcommand macros
let text = '';
let shown = '';
for await (const token of reply) {
  text += token;
  const repaired = previewLatex(text, signatures);
  if (repaired?.trim()) shown = repaired; // else the last one stays
  preview.update(before + shown + after);
}
preview.update(before + text + after);
```

Accepting and undoing the reply is then up to your editor.

**With CodeMirror 6.** An extension shows the reply with Accept and Reject buttons, leaves the
source alone until the user accepts, and makes accepting one step of undo. Install
`@codemirror/commands`, `@codemirror/state` and `@codemirror/view`, then:

```ts
import { history } from '@codemirror/commands';
import { EditorView } from '@codemirror/view';
import {
  compiledText,
  startSuggestion,
  suggestionField,
  suggestions,
} from '../vendor/hotlatex/web/src/ui/suggestion.ts';

const view = new EditorView({
  parent: document.getElementById('editor')!,
  doc: source,
  extensions: [
    history(),
    suggestions,
    EditorView.updateListener.of((update) => {
      if (
        update.docChanged ||
        update.startState.field(suggestionField) !== update.state.field(suggestionField)
      ) {
        preview.update(compiledText(update.state));
      }
    }),
  ],
});

// Replaces `from` to `to`. Leave out `to` to insert at `from`.
const stream = startSuggestion(view, from, to);
const response = await fetch('/api/rewrite', { method: 'POST', signal: stream.signal });
for await (const piece of response.body!.pipeThrough(new TextDecoderStream())) stream.write(piece);
stream.finish();
```

This reads a plain text response. If your model's API sends events, pass only the text of each one
to `write`. Rejecting aborts `stream.signal`, so the `fetch` then throws an `AbortError`. Your code
can also call `stream.accept()` or `stream.reject()`.

The buttons have no styles of their own; copy the `.cm-suggestion` rules from
[`web/src/styles.css`](../web/src/styles.css). The complete editor of the demo, with highlighting
and autocomplete, is `LatexEditor` in `web/src/ui/editor.ts`.

### Before you go live

- A Content Security Policy needs `'wasm-unsafe-eval'` in `script-src`, `worker-src 'self'`, and the
  origin of the TeX files in `connect-src`. [`web/demo/_headers`](../web/demo/_headers) is an
  example.
- Browsers need WebAssembly SIMD: Chrome 91, Firefox 89, Safari 16.4 or newer.
- Include the licences: hotlatex (MIT or Apache-2.0), the
  [DejaVu fonts](../crates/hlx-backend/assets/LICENSE-DEJAVU.txt), and those of the Rust crates
  (`about.hbs` with `cargo about`, as in `web/demo/build.sh`).

## Projects, scripts and servers

```sh
git clone https://github.com/Rain6435/hotlatex && cd hotlatex
cargo install --path crates/hlx-cli

hlx compile cv.tex -o cv.pdf   # once
hlx watch cv.tex               # updates the PDF on every save
hlx export cv.tex -o cv.pdf --profile pdf-ua2 --title "CV" --lang en-US
```

You need no TeX installation. `hlx` downloads what a document needs when it first needs it, and
keeps it for later.

| Setting | Meaning |
|---|---|
| `--tex-dir`, `HLX_TEX_DIR` | Use TeX files that you built |
| `HLX_TEX_URL` | Download from your own server; empty turns downloads off |
| `HLX_TEX_CACHE` | Where downloaded files are kept |
| `--backend rust` | Use the built-in engine |

In a script or on a server:

- `hlx compile` ends with status 1 if the document has errors, even if it wrote a PDF. Check the
  status, not only the file.
- If nothing can be downloaded, `hlx` uses the built-in engine and only warns. Pass
  `--backend wasmtex` to fail instead.
- On servers without network access, fill `HLX_TEX_CACHE` by compiling your templates once, or use
  `--tex-dir`.

Full LaTeX in `hlx` is tested on Linux only.

## Native apps

```sh
cargo build --release -p hlx-ffi   # target/release/libhlx_ffi.{a,so,dylib}
cc examples/c_embed/main.c -Iinclude -Ltarget/release -lhlx_ffi -Wl,-rpath,"$PWD/target/release" -o c_embed
./c_embed
```

[`examples/c_embed/main.c`](../examples/c_embed/main.c) shows the whole cycle: create an engine,
mount and open a file, apply edits, save the PDF patches, render the changed areas and export.
[`include/hotlatex.h`](../include/hotlatex.h) documents each call. Offsets are UTF-8 bytes, and a
call to `hlx_apply_edit` returns after it has compiled, so call it from a worker thread.

The library does not contain the full LaTeX engine of `hlx`. It offers the built-in engine, and a
TeX backend for Linux and macOS that needs TeXpresso's `texpresso-xetex`. For full LaTeX without
that, run `hlx` as a separate program.
