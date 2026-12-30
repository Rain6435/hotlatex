import './styles.css';

import { simulateReply } from './latex/simulatedAi.ts';
import { getSampleTemplates, type SampleTemplate } from './templates/samples.ts';
import { TEX_BASE_URL } from './tex/location.ts';
import type { ExportPdfMode, TypesettingEngine } from './types/protocol.ts';
import { DiagnosticsPanel } from './ui/diagnosticsPanel.ts';
import { LatexEditor } from './ui/editor.ts';
import { attachSplitPane } from './ui/splitPane.ts';
import { AppToolbar, formatBytes, type PaneView } from './ui/toolbar.ts';
import { PdfCanvasViewer } from './ui/viewer.ts';
import { extractDocumentMetadata } from './utils/metadata.ts';
import { readProject } from './utils/projectFiles.ts';
import { probeTexFiles } from './utils/texProbe.ts';
import { computeMinimalUtf8Edit } from './utils/utf8.ts';
import { HlxWorkerClient, HlxWorkerError } from './worker/workerClient.ts';

const BG_DEBOUNCE_MS = 150;
const MAX_BG_PASSES = 6;
/** Time without edits before a document that could not be opened is tried again. */
const REOPEN_DEBOUNCE_MS = 600;
/** How long the first document waits for the answer about full LaTeX before it opens without it. */
const TEX_FIRST_ANSWER_WAIT_MS = 3000;
/** Pauses before asking again after the server could not be reached; the last one is kept. */
const TEX_RETRY_DELAYS_MS = [2000, 5000, 15000, 60000];

const sleep = (ms: number): Promise<void> => new Promise((resolve) => setTimeout(resolve, ms));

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
let activeEngine: TypesettingEngine = 'builtin';
/** Set once the user picks an engine, so that the answer about full LaTeX does not change it. */
let engineChosen = false;
/** Set once the first document is being opened. */
let booted = false;
let resolveTexAnswer: () => void = () => undefined;
const texAnswered = new Promise<void>((resolve) => {
  resolveTexAnswer = resolve;
});
/** Whether there is only room for one pane; the same condition as in styles.css. */
const smallScreen = window.matchMedia(
  '(max-width: 760px), (max-height: 500px) and (pointer: coarse)',
);
const initialZoom = smallScreen.matches ? 'fit' : 1;
/** The text that the open document in the worker has applied so far. */
let workerText: string | null = null;
/** Set while a job in `editQueue` will send the editor's text to the worker. */
let syncQueued = false;
let backgroundRuns = false;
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
const suggestButton = document.createElement('button');
suggestButton.type = 'button';
suggestButton.className = 'toggle-btn suggest-btn';
suggestButton.textContent = 'Simulate AI edit';
suggestButton.title =
  'Streams a fixed reply, as a language model would, over the selection or at the cursor';
editorSubheader.append(editorFileLabel, editorHint, suggestButton);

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
      // TeX reports its pages bit by bit and ends by itself.
      const maxPasses = activeEngine === 'xetex' ? Infinity : MAX_BG_PASSES;
      for (let pass = 0; pass < maxPasses; pass += 1) {
        // An edit goes first and then schedules the background pass again.
        if (gen !== openGeneration || syncQueued) {
          return;
        }
        backgroundRuns = true;
        const bg = await worker.driveBackground(viewer.currentDpi).finally(() => {
          backgroundRuns = false;
        });
        if (gen !== openGeneration || bg.interrupted) {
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
          viewer.syncPages(bg.pageCount, bg.pageSizes);
          if (bg.compacted) {
            viewer.invalidateAllPages();
            showToast(
              `Auto-compacted session PDF (${formatBytes(bg.totalPdfBytes)}, 1 %%EOF)`,
              'success',
            );
          } else if (bg.dirtyRects.length > 0) {
            viewer.applyDirtyRegions(bg.dirtyRegions, bg.dirtyRects);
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

function handleEdits(): void {
  if (activeFileId === null) {
    // `openDocument` sends the text that changed meanwhile when it is ready.
    if (openFailed) {
      if (reopenTimer !== null) {
        window.clearTimeout(reopenTimer);
      }
      reopenTimer = window.setTimeout(() => void openDocument(false), REOPEN_DEBOUNCE_MS);
    }
    return;
  }
  queueEditSync();
}

/**
 * Queues a job that sends the difference between the worker's text and the editor's text. Edits
 * that arrive while a job waits are sent together by that job.
 */
function queueEditSync(): void {
  if (syncQueued) {
    return;
  }
  syncQueued = true;
  if (backgroundRuns) {
    worker.interrupt();
  }
  let gen = openGeneration;
  editQueue = editQueue
    .then(async () => {
      syncQueued = false;
      gen = openGeneration;
      await syncWorkerText();
      scheduleBackgroundPass();
    })
    .catch((err: unknown) => {
      showToast(`Edit failed: ${formatError(err)}`, 'error', 6000);
      if (gen === openGeneration) {
        // The worker may have applied only a part of the edit, so the document starts over.
        activeFileId = null;
        openFailed = true;
        handleEdits();
      }
    });
}

async function syncWorkerText(): Promise<void> {
  if (activeFileId === null || workerText === null) {
    return;
  }
  const gen = openGeneration;
  const fileId = activeFileId;
  const before = workerText;
  const after = editor.getCompileValue();
  const edit = computeMinimalUtf8Edit(before, after);
  if (edit === null) {
    return;
  }
  const res = await worker.applyEdit(fileId, [edit], viewer.currentDpi);
  if (gen !== openGeneration) {
    return;
  }
  workerText = after;
  lastLatencyMs = res.latencyMs;
  revision = res.revision;
  eofCount = res.eofCount;
  pageCount = res.pageCount;
  if (res.changed) {
    lastPatchSizeBytes = res.patchSizeBytes;
  }

  viewer.syncPages(res.pageCount, res.pageSizes);
  if (res.compacted) {
    viewer.invalidateAllPages();
  } else if (res.dirtyRects.length > 0) {
    viewer.applyDirtyRegions(res.dirtyRegions, res.dirtyRects);
  }

  diagnosticsPanel.update(res.diagnostics);
  editor.setDiagnostics(res.diagnostics);
  updateHud();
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

  const source = editor.getCompileValue();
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
    workerText = source;
    revision = res.revision;
    eofCount = res.eofCount;
    pageCount = res.pageCount;
    lastLatencyMs = res.latencyMs;
    lastPatchSizeBytes = res.totalPdfBytes;

    diagnosticsPanel.update(res.diagnostics);
    editor.setDiagnostics(res.diagnostics);
    viewer.setDocument(res.pageSizes);
    updateHud();
    if (!res.converged) {
      scheduleBackgroundPass();
    }
    queueEditSync();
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
  xetexState: 'checking',
  licensesUrl: import.meta.env.VITE_LICENSES_URL,
  onEngineChange: (engine) => {
    engineChosen = true;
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
  onEdit: () => {
    handleEdits();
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

suggestButton.addEventListener('click', () => {
  simulateReply(editor.suggestAtSelection());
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
        // The page is requested again by the next scroll or edit.
        viewer.renderFailed(pageIndex, dpi);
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

/** Applies the server's answer about the full LaTeX files. */
function applyTexAnswer(available: boolean): void {
  toolbar.setXetexState(available ? 'available' : 'missing');
  if (available && !engineChosen && activeEngine !== 'xetex') {
    activeEngine = 'xetex';
    toolbar.setEngine('xetex');
    if (booted) {
      void openDocument(true);
    }
  } else if (!available && activeEngine === 'xetex') {
    activeEngine = 'builtin';
    toolbar.setEngine('builtin');
    if (booted) {
      showToast('This site does not host full LaTeX, so the built-in engine is used.', 'error', 6000);
      void openDocument(true);
    }
  }
  resolveTexAnswer();
}

/** Asks the server about the full LaTeX files until it gives a definite answer. */
async function probeFullLatex(): Promise<void> {
  for (let attempt = 0; ; attempt += 1) {
    const answer = await probeTexFiles(TEX_BASE_URL);
    if (answer !== 'unreachable') {
      applyTexAnswer(answer === 'available');
      return;
    }
    toolbar.setXetexState('unreachable');
    await sleep(TEX_RETRY_DELAYS_MS[attempt] ?? 60_000);
  }
}

// Boot the WASM worker and load the initial template. The probe runs alongside, and the first
// document waits a short time for it, so that it can open with full LaTeX when that is hosted.
void probeFullLatex();
void worker
  .init()
  .then(() => Promise.race([texAnswered, sleep(TEX_FIRST_ANSWER_WAIT_MS)]))
  .then(() => {
    booted = true;
    return openTemplate(activeTemplate);
  })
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
