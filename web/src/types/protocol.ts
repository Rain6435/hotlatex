export interface WasmEngineConfig {
  pdfVersion?: '1.7' | '2.0';
  maxRevisions?: number;
  maxDeadByteRatio?: number;
  tileSizePx?: number;
  tileCacheBudgetMiB?: number;
}

/** `builtin` is this project's own fast typesetter, `xetex` a complete LaTeX with pdfTeX, LuaHBTeX or XeTeX. */
export type TypesettingEngine = 'builtin' | 'xetex';

export interface WasmPageSize {
  widthPt: number;
  heightPt: number;
}

export interface WasmRect {
  x: number;
  y: number;
  width: number;
  height: number;
}

export interface WasmDirtyRect {
  pageIndex: number;
  x: number;
  y: number;
  width: number;
  height: number;
}

export type WasmSeverity = 'error' | 'warning' | 'info';

export interface WasmSourceLocation {
  fileId: number;
  line: number;
  colUtf8: number;
  colUtf16: number;
  byteOffset: number;
}

export interface WasmDiagnostic {
  severity: WasmSeverity;
  code: string;
  message: string;
  suggestion: string | null;
  location: WasmSourceLocation | null;
}

export type WasmMatchConfidence =
  | 'exact'
  | 'enclosing'
  | 'nearestSibling'
  | 'nearest';

export interface WasmPdfLocation {
  pageIndex: number;
  x: number;
  y: number;
  width: number;
  height: number;
  confidence: WasmMatchConfidence;
}

export interface WasmSourceHit {
  fileId: number;
  line: number;
  colUtf8: number;
  colUtf16: number;
  byteOffset: number;
  /** End of the clicked word or symbol; equals the start when only the line is known. */
  endLine: number;
  endColUtf8: number;
  endColUtf16: number;
  endByteOffset: number;
  pdfRect: WasmRect;
  confidence: WasmMatchConfidence;
}

export interface WasmPdfDate {
  year: number;
  month: number;
  day: number;
  hour: number;
  minute: number;
  second: number;
  utcOffsetMinutes?: number;
}

export interface WasmExportMetadata {
  title?: string | null;
  author?: string | null;
  subject?: string | null;
  keywords?: string[] | null;
  language?: string | null;
  creator?: string | null;
  creationDate?: WasmPdfDate | null;
  modDate?: WasmPdfDate | null;
}

export interface WasmComplianceIssue {
  kind: string;
  message: string;
  pageIndex?: number;
  itemId?: string;
  reason?: string;
}

export interface WasmErrorPayload {
  name: string;
  code: string;
  message: string;
  details?: {
    issues: WasmComplianceIssue[];
  };
}

export interface Utf8EditDelta {
  startByte: number;
  endByte: number;
  replacement: string;
}

export interface VirtualAsset {
  path: string;
  bytes: Uint8Array;
}

export interface DirtyRegionBitmap {
  pageIndex: number;
  offsetX: number;
  offsetY: number;
  width: number;
  height: number;
  rgba: Uint8ClampedArray;
  pdfRect: WasmRect;
}

export interface RenderedPageBitmap {
  pageIndex: number;
  dpi: number;
  offsetX: number;
  offsetY: number;
  width: number;
  height: number;
  rgba: Uint8ClampedArray;
}

export type ExportPdfMode =
  | 'live-session'
  | 'standard'
  | 'pdf-a4'
  | 'pdf-ua2'
  | 'pdf-a4-ua2';

export interface OpenRootResponseData {
  fileId: number;
  pageCount: number;
  revision: number;
  eofCount: number;
  totalPdfBytes: number;
  pageSizes: WasmPageSize[];
  diagnostics: WasmDiagnostic[];
  converged: boolean;
  latencyMs: number;
}

export interface PatchUpdateResponseData {
  changed: boolean;
  converged: boolean;
  compacted: boolean;
  revision: number;
  eofCount: number;
  baseOffset: number;
  patchSizeBytes: number;
  totalPdfBytes: number;
  latencyMs: number;
  dirtyRegions: DirtyRegionBitmap[];
  dirtyRects: WasmDirtyRect[];
  diagnostics: WasmDiagnostic[];
  pageCount: number;
  /** Set if the size of any page has changed. */
  pageSizes: WasmPageSize[] | null;
  /** Whether background work stopped for an edit before it had a result. */
  interrupted?: boolean;
}

export interface ExportPdfResponseData {
  profile: ExportPdfMode;
  pdfBytes: Uint8Array;
  eofCount: number;
}

export type WorkerRequest =
  | { id: number; type: 'init'; config?: WasmEngineConfig }
  | {
      id: number;
      type: 'openRoot';
      rootPath: string;
      source: string;
      assets?: VirtualAsset[];
      config?: WasmEngineConfig;
      engine?: TypesettingEngine;
    }
  | { id: number; type: 'setViewport'; startPage: number; endPage: number }
  | {
      id: number;
      type: 'applyEdit';
      fileId: number;
      edits: Utf8EditDelta[];
      dpi: number;
    }
  | { id: number; type: 'driveBackground'; dpi: number }
  /** Ends background work early. There is no response. */
  | { id: number; type: 'interrupt' }
  | { id: number; type: 'renderPage'; pageIndex: number; dpi: number }
  | {
      id: number;
      type: 'forwardSync';
      fileId: number;
      line: number;
      colUtf8: number;
    }
  | {
      id: number;
      type: 'backwardSync';
      pageIndex: number;
      xPt: number;
      yPt: number;
      radiusPt: number;
    }
  | {
      id: number;
      type: 'exportPdf';
      profile: ExportPdfMode;
      metadata?: WasmExportMetadata;
    };

export type WorkerSuccessPayload =
  | { type: 'init'; ok: true }
  | { type: 'openRoot'; ok: true; data: OpenRootResponseData }
  | { type: 'setViewport'; ok: true }
  | { type: 'applyEdit'; ok: true; data: PatchUpdateResponseData }
  | { type: 'driveBackground'; ok: true; data: PatchUpdateResponseData }
  | { type: 'renderPage'; ok: true; data: RenderedPageBitmap }
  | { type: 'forwardSync'; ok: true; data: WasmPdfLocation[] }
  | { type: 'backwardSync'; ok: true; data: WasmSourceHit | null }
  | { type: 'exportPdf'; ok: true; data: ExportPdfResponseData };

/** Sent without a request while TeX is being downloaded. */
export interface DownloadProgress {
  id: 0;
  type: 'downloadProgress';
  bytes: number;
}

export type WorkerResponse =
  | ({ id: number } & WorkerSuccessPayload)
  | { id: number; ok: false; type: WorkerRequest['type']; error: WasmErrorPayload };
