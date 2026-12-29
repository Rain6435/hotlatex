/// <reference lib="webworker" />
/// <reference types="vite/client" />

import initWasm, {
  WasmHotLatexEngine,
  type InitOutput,
} from '../wasm-pkg/hlx_wasm.js';
import { loadTex, type TexInstallation } from '../tex/loadTex.ts';
import { TEX_BASE_URL } from '../tex/location.ts';
import { readTexFile, TexDocument } from '../tex/texDocument.ts';
import type {
  DirtyRegionBitmap,
  DownloadProgress,
  ExportPdfResponseData,
  OpenRootResponseData,
  PatchUpdateResponseData,
  RenderedPageBitmap,
  WasmDirtyRect,
  WasmDiagnostic,
  WasmEngineConfig,
  WasmErrorPayload,
  WasmPageSize,
  WasmPdfLocation,
  WasmSourceHit,
  WorkerRequest,
  WorkerResponse,
} from '../types/protocol.ts';
import { LivePdfBuffer, countEofMarkers } from '../utils/livePdfBuffer.ts';

interface RawOpenRootResult {
  pageCount: number;
  revision: number;
  pdfBytes: Uint8Array;
  pageSizes: WasmPageSize[];
  diagnostics: WasmDiagnostic[];
  converged: boolean;
}

interface RawPatchResult {
  changed: boolean;
  converged: boolean;
  revision: number;
  baseOffset: number;
  patchBytes: Uint8Array;
  dirtyRects: WasmDirtyRect[];
  diagnostics: WasmDiagnostic[];
  pageCount: number;
  pageSizes: WasmPageSize[] | null;
  latencyMs: number;
  compacted: boolean;
}

interface RawBitmap {
  width: number;
  height: number;
  offsetX: number;
  offsetY: number;
  rgba: Uint8ClampedArray;
}

const DEFAULT_CONFIG: WasmEngineConfig = {
  pdfVersion: '2.0',
  maxRevisions: 64,
  maxDeadByteRatio: 8.0,
};

let wasmReady: Promise<InitOutput> | null = null;
let engine: WasmHotLatexEngine | null = null;
let currentConfig: WasmEngineConfig = { ...DEFAULT_CONFIG };
const livePdf = new LivePdfBuffer();
let texReady: Promise<TexInstallation> | null = null;
/** The open document, if a real TeX typesets it. */
let texDocument: TexDocument | null = null;
let visiblePages = { first: 0, last: 0 };

function ensureTex(source: string): Promise<TexInstallation> {
  texReady ??= loadTex(TEX_BASE_URL, source, (bytes) => {
    const progress: DownloadProgress = { id: 0, type: 'downloadProgress', bytes };
    self.postMessage(progress);
  }).catch((err: unknown) => {
    // The next document tries again.
    texReady = null;
    throw err;
  });
  return texReady;
}

function ensureWasm(): Promise<InitOutput> {
  if (!wasmReady) {
    wasmReady = initWasm();
  }
  return wasmReady;
}

function requireEngine(): WasmHotLatexEngine {
  if (!engine) {
    throw new Error('WasmHotLatexEngine has not been initialized');
  }
  return engine;
}

function isolateRgba(
  rgba: Uint8ClampedArray,
  transferSet: Set<ArrayBuffer>,
): Uint8ClampedArray {
  let out = rgba;
  if (
    out.byteOffset !== 0 ||
    out.byteLength !== out.buffer.byteLength ||
    !(out.buffer instanceof ArrayBuffer)
  ) {
    out = new Uint8ClampedArray(out);
  }
  if (out.buffer instanceof ArrayBuffer) {
    transferSet.add(out.buffer);
  }
  return out;
}

function isolateUint8(
  bytes: Uint8Array,
  transferSet: Set<ArrayBuffer>,
): Uint8Array {
  let out = bytes;
  if (
    out.byteOffset !== 0 ||
    out.byteLength !== out.buffer.byteLength ||
    !(out.buffer instanceof ArrayBuffer)
  ) {
    out = out.slice();
  }
  if (out.buffer instanceof ArrayBuffer) {
    transferSet.add(out.buffer);
  }
  return out;
}

function normalizeError(err: unknown): WasmErrorPayload {
  if (err && typeof err === 'object') {
    const rec = err as Record<string, unknown>;
    const name = typeof rec.name === 'string' ? rec.name : 'Error';
    const code = typeof rec.code === 'string' ? rec.code : 'WORKER_ERROR';
    const message =
      typeof rec.message === 'string' ? rec.message : String(err);
    const details =
      rec.details && typeof rec.details === 'object'
        ? (rec.details as WasmErrorPayload['details'])
        : undefined;
    return details ? { name, code, message, details } : { name, code, message };
  }
  return {
    name: 'Error',
    code: 'WORKER_ERROR',
    message: typeof err === 'string' ? err : String(err),
  };
}

function deduplicateDirtyRects(rects: WasmDirtyRect[]): WasmDirtyRect[] {
  const seen = new Set<string>();
  const out: WasmDirtyRect[] = [];
  for (const r of rects) {
    if (
      !Number.isFinite(r.x) ||
      !Number.isFinite(r.y) ||
      !Number.isFinite(r.width) ||
      !Number.isFinite(r.height) ||
      r.width <= 0 ||
      r.height <= 0
    ) {
      continue;
    }
    const key = `${r.pageIndex}:${r.x.toFixed(2)}:${r.y.toFixed(2)}:${r.width.toFixed(2)}:${r.height.toFixed(2)}`;
    if (!seen.has(key)) {
      seen.add(key);
      out.push(r);
    }
  }
  return out;
}

function applyPatchToLiveBuffer(
  eng: WasmHotLatexEngine,
  res: RawPatchResult,
): void {
  if (!res.changed && !res.compacted) {
    return;
  }
  try {
    livePdf.applyPatch(res.baseOffset, res.patchBytes, res.compacted);
  } catch {
    // Recover cleanly if a batch or compaction shifted offsets unexpectedly.
    livePdf.reset(eng.current_pdf_bytes());
  }
}

function renderDirtyRegions(
  eng: WasmHotLatexEngine,
  dirtyRects: WasmDirtyRect[],
  dpi: number,
  pageCount: number,
  transferSet: Set<ArrayBuffer>,
): DirtyRegionBitmap[] {
  const regions: DirtyRegionBitmap[] = [];
  for (const dr of dirtyRects) {
    // The viewer asks for other pages when they come into view.
    if (
      dr.pageIndex < visiblePages.first ||
      dr.pageIndex > visiblePages.last ||
      dr.pageIndex >= pageCount
    ) {
      continue;
    }
    const bmp = eng.render_region(
      dr.pageIndex,
      dr.x,
      dr.y,
      dr.width,
      dr.height,
      dpi,
    ) as RawBitmap;
    if (bmp.width === 0 || bmp.height === 0) {
      continue;
    }
    const rgba = isolateRgba(bmp.rgba, transferSet);
    regions.push({
      pageIndex: dr.pageIndex,
      offsetX: bmp.offsetX,
      offsetY: bmp.offsetY,
      width: bmp.width,
      height: bmp.height,
      rgba,
      pdfRect: {
        x: dr.x,
        y: dr.y,
        width: dr.width,
        height: dr.height,
      },
    });
  }
  return regions;
}

function postReply(response: WorkerResponse, transfer: Transferable[]): void {
  self.postMessage(response, transfer);
}

async function handleRequest(req: WorkerRequest): Promise<void> {
  const transferSet = new Set<ArrayBuffer>();

  try {
    switch (req.type) {
      case 'init': {
        await ensureWasm();
        currentConfig = { ...DEFAULT_CONFIG, ...(req.config ?? {}) };
        if (engine) {
          engine.free();
        }
        engine = new WasmHotLatexEngine(currentConfig);
        postReply({ id: req.id, type: 'init', ok: true }, []);
        return;
      }

      case 'openRoot': {
        const [tex] = await Promise.all([
          req.engine === 'xetex' ? ensureTex(req.source) : null,
          ensureWasm(),
        ]);
        const t0 = performance.now();
        currentConfig = { ...DEFAULT_CONFIG, ...(req.config ?? currentConfig) };
        if (engine) {
          engine.free();
        }
        engine = null;
        texDocument = null;
        visiblePages = { first: 0, last: 0 };
        engine = new WasmHotLatexEngine(
          currentConfig,
          tex && ((path: string) => readTexFile(tex, req.assets ?? [], path, texDocument)),
        );

        if (req.assets) {
          for (const asset of req.assets) {
            engine.mount_file(asset.path, asset.bytes);
          }
        }
        const fileId = engine.mount_text_file(req.rootPath, req.source);
        if (tex) {
          texDocument = new TexDocument(tex, engine, req.rootPath, req.source, req.assets ?? []);
          await texDocument.open();
        }
        const raw = engine.open_root(req.rootPath) as RawOpenRootResult;
        livePdf.reset(raw.pdfBytes);
        const latencyMs = performance.now() - t0;

        const data: OpenRootResponseData = {
          fileId,
          pageCount: raw.pageCount,
          revision: raw.revision,
          eofCount: livePdf.eofCount,
          totalPdfBytes: livePdf.byteLength,
          pageSizes: raw.pageSizes,
          diagnostics: raw.diagnostics,
          converged: !tex && raw.converged,
          latencyMs,
        };
        postReply({ id: req.id, type: 'openRoot', ok: true, data }, []);
        return;
      }

      case 'setViewport': {
        const eng = requireEngine();
        eng.set_viewport(req.startPage, req.endPage);
        visiblePages = { first: req.startPage, last: req.endPage };
        postReply({ id: req.id, type: 'setViewport', ok: true }, []);
        return;
      }

      case 'applyEdit': {
        const eng = requireEngine();
        const t0 = performance.now();

        let changed = false;
        let compacted = false;
        let converged = false;
        let revision = 0;
        let baseOffset = livePdf.byteLength;
        let totalPatchBytes = 0;
        let diagnostics: WasmDiagnostic[] = [];
        let pageCount = 0;
        let pageSizes: WasmPageSize[] | null = null;
        const allDirty: WasmDirtyRect[] = [];

        for (const edit of req.edits) {
          if (texDocument && edit === req.edits.at(-1)) {
            await texDocument.edit(req.edits, visiblePages.last);
          }
          const raw = eng.apply_edit(
            req.fileId,
            edit.startByte,
            edit.endByte,
            edit.replacement,
          ) as RawPatchResult;
          applyPatchToLiveBuffer(eng, raw);

          if (raw.changed) {
            changed = true;
            baseOffset = raw.baseOffset;
            totalPatchBytes += raw.patchBytes.byteLength;
          }
          if (raw.compacted) {
            compacted = true;
          }
          converged = raw.converged;
          revision = raw.revision;
          diagnostics = raw.diagnostics;
          pageCount = raw.pageCount;
          pageSizes = raw.pageSizes ?? pageSizes;
          allDirty.push(...raw.dirtyRects);
        }

        const dirtyRects = deduplicateDirtyRects(allDirty);
        const dirtyRegions = compacted
          ? []
          : renderDirtyRegions(eng, dirtyRects, req.dpi, pageCount, transferSet);
        const latencyMs = performance.now() - t0;

        const data: PatchUpdateResponseData = {
          changed,
          converged,
          compacted,
          revision,
          eofCount: livePdf.eofCount,
          baseOffset,
          patchSizeBytes: totalPatchBytes,
          totalPdfBytes: livePdf.byteLength,
          latencyMs,
          dirtyRegions,
          dirtyRects,
          diagnostics,
          pageCount,
          pageSizes,
        };
        postReply(
          { id: req.id, type: 'applyEdit', ok: true, data },
          Array.from(transferSet),
        );
        return;
      }

      case 'driveBackground': {
        const eng = requireEngine();
        const t0 = performance.now();
        interrupted = false;
        const texState = await texDocument?.proceed(() => interrupted || waiting > 0);
        if (interrupted && texState === 'running') {
          // The next edit takes in the pages that are still valid.
          const data: PatchUpdateResponseData = {
            changed: false,
            converged: false,
            compacted: false,
            revision: 0,
            eofCount: livePdf.eofCount,
            baseOffset: livePdf.byteLength,
            patchSizeBytes: 0,
            totalPdfBytes: livePdf.byteLength,
            latencyMs: performance.now() - t0,
            dirtyRegions: [],
            dirtyRects: [],
            diagnostics: [],
            pageCount: 0,
            pageSizes: null,
            interrupted: true,
          };
          postReply({ id: req.id, type: 'driveBackground', ok: true, data }, []);
          return;
        }
        const raw = eng.drive_background() as RawPatchResult;
        applyPatchToLiveBuffer(eng, raw);

        const dirtyRects = deduplicateDirtyRects(raw.dirtyRects);
        const dirtyRegions = raw.compacted
          ? []
          : renderDirtyRegions(
              eng,
              dirtyRects,
              req.dpi,
              raw.pageCount,
              transferSet,
            );
        const latencyMs = performance.now() - t0;

        const data: PatchUpdateResponseData = {
          changed: raw.changed,
          converged: texState ? texState === 'done' : raw.converged,
          compacted: raw.compacted,
          revision: raw.revision,
          eofCount: livePdf.eofCount,
          baseOffset: raw.baseOffset,
          patchSizeBytes: raw.patchBytes.byteLength,
          totalPdfBytes: livePdf.byteLength,
          latencyMs,
          dirtyRegions,
          dirtyRects,
          diagnostics: raw.diagnostics,
          pageCount: raw.pageCount,
          pageSizes: raw.pageSizes,
        };
        postReply(
          { id: req.id, type: 'driveBackground', ok: true, data },
          Array.from(transferSet),
        );
        return;
      }

      case 'renderPage': {
        const eng = requireEngine();
        const bmp = eng.render_page(req.pageIndex, req.dpi) as RawBitmap;
        const rgba = isolateRgba(bmp.rgba, transferSet);
        const data: RenderedPageBitmap = {
          pageIndex: req.pageIndex,
          dpi: req.dpi,
          offsetX: bmp.offsetX,
          offsetY: bmp.offsetY,
          width: bmp.width,
          height: bmp.height,
          rgba,
        };
        postReply(
          { id: req.id, type: 'renderPage', ok: true, data },
          Array.from(transferSet),
        );
        return;
      }

      case 'forwardSync': {
        const eng = requireEngine();
        const hits = eng.forward_sync(
          req.fileId,
          req.line,
          req.colUtf8,
        ) as WasmPdfLocation[];
        postReply({ id: req.id, type: 'forwardSync', ok: true, data: hits }, []);
        return;
      }

      case 'backwardSync': {
        const eng = requireEngine();
        const hit = eng.backward_sync(
          req.pageIndex,
          req.xPt,
          req.yPt,
          req.radiusPt,
        ) as WasmSourceHit | null;
        postReply({ id: req.id, type: 'backwardSync', ok: true, data: hit }, []);
        return;
      }

      case 'exportPdf': {
        const eng = requireEngine();
        if (req.profile === 'live-session') {
          const pdfBytes = isolateUint8(livePdf.snapshot(), transferSet);
          const data: ExportPdfResponseData = {
            profile: req.profile,
            pdfBytes,
            eofCount: livePdf.eofCount,
          };
          postReply(
            { id: req.id, type: 'exportPdf', ok: true, data },
            Array.from(transferSet),
          );
          return;
        }

        const exported = eng.export_pdf(req.profile, req.metadata ?? null);
        const pdfBytes = isolateUint8(exported, transferSet);
        const data: ExportPdfResponseData = {
          profile: req.profile,
          pdfBytes,
          eofCount: countEofMarkers(pdfBytes),
        };
        postReply(
          { id: req.id, type: 'exportPdf', ok: true, data },
          Array.from(transferSet),
        );
        return;
      }
    }
  } catch (err) {
    postReply(
      {
        id: req.id,
        type: req.type,
        ok: false,
        error: normalizeError(err),
      },
      [],
    );
  }
}

let requests: Promise<void> = Promise.resolve();
/** Requests that wait for the current one. */
let waiting = 0;
let interrupted = false;

self.addEventListener('message', (event: MessageEvent<WorkerRequest>) => {
  // Requests that wait for a download must not be overtaken.
  if (event.data.type === 'interrupt') {
    interrupted = true;
    return;
  }
  waiting += 1;
  requests = requests.then(() => {
    waiting -= 1;
    return handleRequest(event.data);
  });
});
