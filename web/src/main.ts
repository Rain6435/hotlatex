import './styles.css';

import { getSampleTemplates, type SampleTemplate } from './templates/samples.ts';
import { isTexAvailable } from './tex/loadTex.ts';
import { TEX_BASE_URL } from './tex/location.ts';
import type { ExportPdfMode, TypesettingEngine, Utf8EditDelta } from './types/protocol.ts';
import { DiagnosticsPanel } from './ui/diagnosticsPanel.ts';
import { LatexEditor } from './ui/editor.ts';
import { attachSplitPane } from './ui/splitPane.ts';
import { AppToolbar, formatBytes, type PaneView } from './ui/toolbar.ts';
import { PdfCanvasViewer } from './ui/viewer.ts';
import { extractDocumentMetadata } from './utils/metadata.ts';
import { readProject } from './utils/projectFiles.ts';
import { editBetween } from './utils/utf8.ts';
import { HlxWorkerClient, HlxWorkerError } from './worker/workerClient.ts';

const BG_DEBOUNCE_MS = 150;
const MAX_BG_PASSES = 6;
/** Time without edits before a document that could not be opened is tried again. */
const REOPEN_DEBOUNCE_MS = 600;

const templates = getSampleTemplates();
let activeTemplate: SampleTemplate = templates[0]!;
let activeFileId: number | null = null;
let currentTheme: 'dark' | 'light' = 'dark';
let revision = 0;
let eofCount = 0;
let pageCount = 0;
let lastLatencyMs: number | null = null;
let lastPatchSizeBytes: number | null = null;
let bgTimer: number | null = null;
let editQueue: Promise<void> = Promise.resolve();
let openGeneration = 0;
const hasXetex = await isTexAvailable(TEX_BASE_URL);
let activeEngine: TypesettingEngine = hasXetex ? 'xetex' : 'builtin';
/** Whether there is only room for one pane; the same condition as in styles.css. */
const smallScreen = window.matchMedia(
  '(max-width: 760px), (max-height: 500px) and (pointer: coarse)',
);
const initialZoom = smallScreen.matches ? 'fit' : 1;
/** Edits that wait in `editQueue`. */
let waitingEdits = 0;
/** Set while the document has never compiled, so that there is nothing to edit yet. */
let openFailed = false;
let reopenTimer: number | null = null;

const appRoot = document.getElementById('app');
if (!appRoot) {
  throw new Error('Missing #app root element');
}

const shell = document.createElement('div');
shell.className = 'app-shell';

const toolbarHost = document.createElement('header');
const workspace = document.createElement('main');
workspace.className = 'workspace';

const editorPane = document.createElement('section');
editorPane.className = 'editor-pane';
const editorSubheader = document.createElement('div');
editorSubheader.className = 'pane-subheader';
const editorFileLabel = document.createElement('span');
editorFileLabel.textContent = activeTemplate.rootPath;
const editorHint = document.createElement('span');
editorHint.className = 'pane-hint';
editorHint.textContent = 'UTF-8 delta sync · Move the cursor to highlight a word in the PDF';
editorSubheader.append(editorFileLabel, editorHint);

const editorHost = document.createElement('div');
editorHost.className = 'editor-host';
const diagnosticsHost = document.createElement('div');
editorPane.append(editorSubheader, editorHost, diagnosticsHost);

const initialView: PaneView = 'pdf';
workspace.dataset.view = initialView;

const divider = document.createElement('div');
divider.className = 'split-divider';
divider.role = 'separator';
divider.ariaOrientation = 'vertical';
divider.title = 'Drag to resize (double-click to reset)';

const viewerPane = document.createElement('section');
viewerPane.className = 'viewer-pane';
const viewerSubheader = document.createElement('div');
viewerSubheader.className = 'pane-subheader';
const viewerTitle = document.createElement('span');
viewerTitle.textContent = 'Incremental Canvas2D Viewer';
const viewerHint = document.createElement('span');
viewerHint.className = 'pane-hint';
viewerHint.textContent = 'Click a word or symbol to select its source';
viewerSubheader.append(viewerTitle, viewerHint);

const viewerScroll = document.createElement('div');
viewerScroll.className = 'viewer-scroll';
const loadingStatus = document.createElement('div');
loadingStatus.className = 'loading-status';
loadingStatus.role = 'status';
loadingStatus.hidden = true;
viewerPane.append(viewerSubheader, viewerScroll, loadingStatus);

workspace.append(editorPane, divider, viewerPane);

const toastContainer = document.createElement('div');
toastContainer.className = 'toast-container';

shell.append(toolbarHost, workspace, toastContainer);
appRoot.appendChild(shell);

let isOpening = false;
const worker = new HlxWorkerClient((bytes) => {
  if (isOpening) {
    showLoading(`Loading LaTeX… ${(bytes / 1e6).toFixed(1)} MB`);
  }
});

function showLoading(text: string | null): void {
  loadingStatus.hidden = text === null;
  loadingStatus.textContent = text;
}

function showToast(
  message: string,
  kind: 'success' | 'error' = 'success',
  durationMs = 4500,
): void {
  const el = document.createElement('div');
  el.className = `toast toast-${kind}`;
  el.textContent = message;
  toastContainer.appendChild(el);
  window.setTimeout(() => {
    el.remove();
  }, durationMs);
}

/** Chooses the pane that small screens show. */
function showView(view: PaneView): void {
  workspace.dataset.view = view;
  toolbar.setView(view);
}

function updateHud(): void {
  toolbar.updateTelemetry({
    latencyMs: lastLatencyMs,
    patchSizeBytes: lastPatchSizeBytes,
    revision,
    eofCount,
    pageCount,
  });
}

function formatError(err: unknown): string {
  if (err instanceof HlxWorkerError) {
    const issueSummary = err.details?.issues
      ?.map((i) => i.message)
      .filter(Boolean)
      .join('; ');
    return issueSummary
      ? `${err.code}: ${err.message} (${issueSummary})`
      : `${err.code}: ${err.message}`;
  }
  return err instanceof Error ? err.message : String(err);
}

function scheduleBackgroundPass(): void {
  if (bgTimer !== null) {
    window.clearTimeout(bgTimer);
  }
  const gen = openGeneration;
  bgTimer = window.setTimeout(() => {
    bgTimer = null;
    editQueue = editQueue.then(async () => {
      if (gen !== openGeneration || activeFileId === null) {
        return;
      }
      // XeTeX reports its pages bit by bit and ends by itself.
      const maxPasses = activeEngine === 'xetex' ? Infinity : MAX_BG_PASSES;
      for (let pass = 0; pass < maxPasses; pass += 1) {
        // An edit goes first and then schedules the background pass again.
        if (gen !== openGeneration || waitingEdits > 0) {
          return;
        }
        const bg = await worker.driveBackground(viewer.currentDpi);
        if (gen !== openGeneration) {
          return;
        }
        diagnosticsPanel.update(bg.diagnostics);
        editor.setDiagnostics(bg.diagnostics);

        if (bg.changed || bg.compacted) {
          revision = bg.revision;
          eofCount = bg.eofCount;
          pageCount = bg.pageCount;
          if (!bg.compacted && bg.changed && bg.patchSizeBytes > 0) {
            lastPatchSizeBytes = bg.patchSizeBytes;
          }
          viewer.syncPageCount(bg.pageCount);
          if (bg.compacted) {
            viewer.invalidateAllPages();
            showToast(
              `Auto-compacted session PDF (${formatBytes(bg.totalPdfBytes)}, 1 %%EOF)`,
              'success',
            );
          } else if (bg.dirtyRegions.length > 0) {
            viewer.applyDirtyRegions(bg.dirtyRegions);
          }
          updateHud();
        }
        if (bg.converged) {
          break;
        }
      }
    }).catch((err: unknown) => {
      showToast(`Background sync failed: ${formatError(err)}`, 'error', 6000);
    });
  }, BG_DEBOUNCE_MS);
}

function handleEdits(edits: Utf8EditDelta[]): void {
  const gen = openGeneration;
  if (activeFileId === null) {
    // `openDocument` compares the text when it is ready.
    if (openFailed) {
      if (reopenTimer !== null) {
        window.clearTimeout(reopenTimer);
      }
      reopenTimer = window.setTimeout(() => void openDocument(false), REOPEN_DEBOUNCE_MS);
    }
    return;
  }
  const fileId = activeFileId;

  waitingEdits += 1;
  editQueue = editQueue
    .then(async () => {
      waitingEdits -= 1;
      if (gen !== openGeneration || activeFileId !== fileId) {
        return;
      }
      const res = await worker.applyEdit(fileId, edits, viewer.currentDpi);
      if (gen !== openGeneration) {
        return;
      }
      lastLatencyMs = res.latencyMs;
      revision = res.revision;
      eofCount = res.eofCount;
      pageCount = res.pageCount;
      if (res.changed) {
        lastPatchSizeBytes = res.patchSizeBytes;
      }

      viewer.syncPageCount(res.pageCount);
      if (res.compacted) {
        viewer.invalidateAllPages();
      } else if (res.dirtyRegions.length > 0) {
        viewer.applyDirtyRegions(res.dirtyRegions);
      }

      diagnosticsPanel.update(res.diagnostics);
      editor.setDiagnostics(res.diagnostics);
      updateHud();
      scheduleBackgroundPass();
    })
    .catch((err: unknown) => {
      showToast(`Edit failed: ${formatError(err)}`, 'error', 6000);
    });
}

async function openTemplate(template: SampleTemplate): Promise<void> {
  activeTemplate = template;
  editorFileLabel.textContent = template.rootPath;
  editor.setDocument(template.source);
  editor.setBibliography(
    template.assets
      .filter((asset) => asset.path.endsWith('.bib'))
      .map((asset) => new TextDecoder().decode(asset.bytes)),
  );
  await openDocument(true);
}

/** Compiles the text in the editor from the start. */
async function openDocument(reportsFailure: boolean): Promise<void> {
  openGeneration += 1;
  const gen = openGeneration;
  for (const timer of [bgTimer, reopenTimer]) {
    if (timer !== null) {
      window.clearTimeout(timer);
    }
  }
  bgTimer = null;
  reopenTimer = null;
  activeFileId = null;
  openFailed = false;
  isOpening = true;
  if (activeEngine === 'xetex') {
    showLoading('Loading LaTeX…');
  }

  const source = editor.getValue();
  try {
    const res = await worker.openRoot(
      activeTemplate.rootPath,
      source,
      activeTemplate.assets,
      activeEngine,
    );
    if (gen !== openGeneration) {
      return;
    }
    activeFileId = res.fileId;
    revision = res.revision;
    eofCount = res.eofCount;
    pageCount = res.pageCount;
    lastLatencyMs = res.latencyMs;
    lastPatchSizeBytes = res.totalPdfBytes;

    diagnosticsPanel.update(res.diagnostics);
    editor.setDiagnostics(res.diagnostics);
    viewer.setDocument(res.pageSizes);
    updateHud();
    const missed = editBetween(source, editor.getValue());
    if (missed) {
      handleEdits([missed]);
    } else if (!res.converged) {
      scheduleBackgroundPass();
    }
  } catch (err) {
    if (gen === openGeneration) {
      openFailed = true;
      if (reportsFailure) {
        showToast(`Failed to open the document: ${formatError(err)}`, 'error', 8000);
      }
    }
  } finally {
    if (gen === openGeneration) {
      isOpening = false;
      showLoading(null);
    }
  }
}

async function openFiles(files: File[]): Promise<void> {
  try {
    const project = readProject(
      await Promise.all(
        files.map(async (file) => ({
          path: file.name,
          bytes: new Uint8Array(await file.arrayBuffer()),
        })),
      ),
    );
    const name = files.length === 1 ? files[0]!.name : project.rootPath;
    toolbar.showProject(name);
    await openTemplate({ id: 'project', name, description: '', ...project });
  } catch (err) {
    showToast(`Cannot open these files: ${formatError(err)}`, 'error', 8000);
  }
}

async function handleExport(mode: ExportPdfMode): Promise<void> {
  if (activeFileId === null) {
    return;
  }
  try {
    const metadata = extractDocumentMetadata(
      editor.getValue(),
      activeTemplate.name,
      'HotLaTeX Web User',
    );
    const res = await worker.exportPdf(mode, metadata);
    const bufferCopy = res.pdfBytes.slice();
    const blob = new Blob([bufferCopy], { type: 'application/pdf' });
    const url = URL.createObjectURL(blob);
    const anchor = document.createElement('a');
    anchor.href = url;
    anchor.download = `hotlatex-${activeTemplate.id}-${mode}.pdf`;
    document.body.appendChild(anchor);
    anchor.click();
    anchor.remove();
    window.setTimeout(() => URL.revokeObjectURL(url), 5000);

    showToast(
      `Exported ${anchor.download} (${formatBytes(res.pdfBytes.byteLength)}, ${res.eofCount} %%EOF)`,
      'success',
    );
  } catch (err) {
    showToast(`Export failed: ${formatError(err)}`, 'error', 8000);
  }
}

const toolbar = new AppToolbar({
  container: toolbarHost,
  templates,
  initialTemplateId: activeTemplate.id,
  initialTheme: currentTheme,
  initialFlashDirty: true,
  onTemplateChange: (id) => {
    const found = templates.find((t) => t.id === id);
    if (found) {
      void openTemplate(found);
    }
  },
  initialEngine: activeEngine,
  hasXetex,
  licensesUrl: import.meta.env.VITE_LICENSES_URL,
  onEngineChange: (engine) => {
    activeEngine = engine;
    void openDocument(true);
  },
  onOpenFiles: (files) => {
    if (files.length > 0) {
      void openFiles(files);
    }
  },
  initialZoom,
  initialView,
  onViewChange: showView,
  getZoom: () => viewer.currentZoom,
  onZoomChange: (zoom) => {
    viewer.setZoom(zoom);
  },
  onToggleFlashDirty: (enabled) => {
    viewer.setFlashDirtyRects(enabled);
  },
  onToggleTheme: (theme) => {
    currentTheme = theme;
    document.documentElement.dataset.theme = theme;
    editor.setTheme(theme);
  },
  onExport: (mode) => {
    void handleExport(mode);
  },
});

const diagnosticsPanel = new DiagnosticsPanel({
  container: diagnosticsHost,
  onJump: (line0, colUtf16) => {
    editor.jumpTo(line0, colUtf16);
  },
});

const editor = new LatexEditor({
  parent: editorHost,
  initialDoc: activeTemplate.source,
  theme: currentTheme,
  onEdit: (edits) => {
    handleEdits(edits);
  },
  onCursorMove: (line0, colUtf8) => {
    if (activeFileId === null) {
      return;
    }
    const gen = openGeneration;
    void worker
      .forwardSync(activeFileId, line0, colUtf8)
      .then((hits) => {
        if (gen !== openGeneration) {
          return;
        }
        viewer.highlightForwardSync(hits, true);
      })
      .catch(() => {
        // Ignore transient forward-sync lookup errors during rapid edits.
      });
  },
});

const viewer = new PdfCanvasViewer({
  container: viewerScroll,
  onViewportChange: (startPage, endPage) => {
    if (activeFileId === null) {
      return;
    }
    void worker.setViewport(startPage, endPage).catch(() => {
      // Viewport hint is best-effort.
    });
  },
  onRequestPage: (pageIndex, dpi) => {
    const gen = openGeneration;
    void worker
      .renderPage(pageIndex, dpi)
      .then((bitmap) => {
        if (gen !== openGeneration) {
          return;
        }
        viewer.paintFullPage(bitmap);
      })
      .catch((err: unknown) => {
        if (gen === openGeneration) {
          showToast(
            `Render page ${pageIndex + 1} failed: ${formatError(err)}`,
            'error',
          );
        }
      });
  },
  onCanvasClick: (pageIndex, xPt, yPt) => {
    if (activeFileId === null) {
      return;
    }
    const gen = openGeneration;
    void worker
      .backwardSync(pageIndex, xPt, yPt, 24)
      .then((hit) => {
        if (gen !== openGeneration || !hit) {
          return;
        }
        viewer.highlightBackwardSync(pageIndex, hit.pdfRect);
        showView('code');
        editor.selectRange(hit.line, hit.colUtf16, hit.endLine, hit.endColUtf16);
      })
      .catch((err: unknown) => {
        showToast(`Backward sync failed: ${formatError(err)}`, 'error');
      });
  },
});

viewer.setZoom(initialZoom);
attachSplitPane(workspace, editorPane, divider);

// Boot WASM worker and load initial template.
void worker
  .init()
  .then(() => openTemplate(activeTemplate))
  .catch((err: unknown) => {
    showToast(
      `Failed to initialize WebAssembly engine: ${formatError(err)}`,
      'error',
      10000,
    );
  });

window.addEventListener('beforeunload', () => {
  if (bgTimer !== null) {
    window.clearTimeout(bgTimer);
  }
  editor.dispose();
  viewer.dispose();
  worker.dispose();
});
