import type {
  DownloadProgress,
  ExportPdfMode,
  ExportPdfResponseData,
  OpenRootResponseData,
  PatchUpdateResponseData,
  RenderedPageBitmap,
  TypesettingEngine,
  Utf8EditDelta,
  VirtualAsset,
  WasmEngineConfig,
  WasmErrorPayload,
  WasmExportMetadata,
  WasmPdfLocation,
  WasmSourceHit,
  WorkerRequest,
  WorkerResponse,
  WorkerSuccessPayload,
} from '../types/protocol.ts';

type DistributiveOmit<T, K extends keyof T> = T extends unknown
  ? Omit<T, K>
  : never;

type WorkerRequestBody = DistributiveOmit<WorkerRequest, 'id'>;

export class HlxWorkerError extends Error {
  readonly code: string;
  readonly details?: WasmErrorPayload['details'];

  constructor(payload: WasmErrorPayload) {
    super(payload.message);
    this.name = payload.name || 'HotLatexError';
    this.code = payload.code;
    this.details = payload.details;
  }
}

interface PendingEntry {
  resolve: (value: WorkerSuccessPayload) => void;
  reject: (err: Error) => void;
}

/**
 * Strongly-typed RPC wrapper around the dedicated `hlx.worker.ts` ES module worker.
 */
export class HlxWorkerClient {
  private readonly worker: Worker;
  private nextId = 1;
  private readonly pending = new Map<number, PendingEntry>();
  private readonly onDownload: (bytes: number) => void;

  /** `onDownload` gets the bytes downloaded so far whenever TeX or its packages are loading. */
  constructor(onDownload: (bytes: number) => void = () => {}) {
    this.onDownload = onDownload;
    this.worker = new Worker(new URL('./hlx.worker.ts', import.meta.url), {
      type: 'module',
    });
    this.worker.addEventListener('message', this.handleMessage);
    this.worker.addEventListener('error', this.handleWorkerError);
  }

  async init(config?: WasmEngineConfig): Promise<void> {
    await this.call({ type: 'init', config });
  }

  async openRoot(
    rootPath: string,
    source: string,
    assets: VirtualAsset[] = [],
    engine: TypesettingEngine = 'builtin',
    config?: WasmEngineConfig,
  ): Promise<OpenRootResponseData> {
    const transfer: Transferable[] = [];
    const clonedAssets: VirtualAsset[] = assets.map((asset) => {
      const copy = asset.bytes.slice();
      if (copy.buffer instanceof ArrayBuffer) {
        transfer.push(copy.buffer);
      }
      return { path: asset.path, bytes: copy };
    });

    const res = await this.call(
      { type: 'openRoot', rootPath, source, assets: clonedAssets, engine, config },
      transfer,
    );
    if (res.type !== 'openRoot') {
      throw new Error(`Unexpected worker response type: ${res.type}`);
    }
    return res.data;
  }

  async setViewport(startPage: number, endPage: number): Promise<void> {
    await this.call({ type: 'setViewport', startPage, endPage });
  }

  async applyEdit(
    fileId: number,
    edits: Utf8EditDelta[],
    dpi: number,
  ): Promise<PatchUpdateResponseData> {
    const res = await this.call({ type: 'applyEdit', fileId, edits, dpi });
    if (res.type !== 'applyEdit') {
      throw new Error(`Unexpected worker response type: ${res.type}`);
    }
    return res.data;
  }

  async driveBackground(dpi: number): Promise<PatchUpdateResponseData> {
    const res = await this.call({ type: 'driveBackground', dpi });
    if (res.type !== 'driveBackground') {
      throw new Error(`Unexpected worker response type: ${res.type}`);
    }
    return res.data;
  }

  /** Makes room for an edit that waits for `driveBackground`. */
  interrupt(): void {
    this.worker.postMessage({ id: 0, type: 'interrupt' } satisfies WorkerRequest);
  }

  async renderPage(
    pageIndex: number,
    dpi: number,
  ): Promise<RenderedPageBitmap> {
    const res = await this.call({ type: 'renderPage', pageIndex, dpi });
    if (res.type !== 'renderPage') {
      throw new Error(`Unexpected worker response type: ${res.type}`);
    }
    return res.data;
  }

  async forwardSync(
    fileId: number,
    line: number,
    colUtf8: number,
  ): Promise<WasmPdfLocation[]> {
    const res = await this.call({ type: 'forwardSync', fileId, line, colUtf8 });
    if (res.type !== 'forwardSync') {
      throw new Error(`Unexpected worker response type: ${res.type}`);
    }
    return res.data;
  }

  async backwardSync(
    pageIndex: number,
    xPt: number,
    yPt: number,
    radiusPt = 18,
  ): Promise<WasmSourceHit | null> {
    const res = await this.call({
      type: 'backwardSync',
      pageIndex,
      xPt,
      yPt,
      radiusPt,
    });
    if (res.type !== 'backwardSync') {
      throw new Error(`Unexpected worker response type: ${res.type}`);
    }
    return res.data;
  }

  async exportPdf(
    profile: ExportPdfMode,
    metadata?: WasmExportMetadata,
  ): Promise<ExportPdfResponseData> {
    const res = await this.call({ type: 'exportPdf', profile, metadata });
    if (res.type !== 'exportPdf') {
      throw new Error(`Unexpected worker response type: ${res.type}`);
    }
    return res.data;
  }

  dispose(): void {
    this.worker.removeEventListener('message', this.handleMessage);
    this.worker.removeEventListener('error', this.handleWorkerError);
    this.worker.terminate();
    for (const entry of this.pending.values()) {
      entry.reject(new Error('Worker disposed'));
    }
    this.pending.clear();
  }

  private call(
    payload: WorkerRequestBody,
    transfer: Transferable[] = [],
  ): Promise<WorkerSuccessPayload> {
    const id = this.nextId;
    this.nextId += 1;
    const message = { ...payload, id } as WorkerRequest;

    return new Promise((resolve, reject) => {
      this.pending.set(id, { resolve, reject });
      this.worker.postMessage(message, transfer);
    });
  }

  private readonly handleMessage = (
    event: MessageEvent<WorkerResponse | DownloadProgress>,
  ): void => {
    const msg = event.data;
    if (msg.type === 'downloadProgress') {
      this.onDownload(msg.bytes);
      return;
    }
    const entry = this.pending.get(msg.id);
    if (!entry) {
      return;
    }
    this.pending.delete(msg.id);
    if (msg.ok) {
      entry.resolve(msg);
    } else {
      entry.reject(new HlxWorkerError(msg.error));
    }
  };

  private readonly handleWorkerError = (event: ErrorEvent): void => {
    const err = new Error(event.message || 'Unhandled Web Worker error');
    for (const entry of this.pending.values()) {
      entry.reject(err);
    }
    this.pending.clear();
  };
}
