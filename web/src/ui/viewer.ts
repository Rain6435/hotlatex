import type {
  DirtyRegionBitmap,
  RenderedPageBitmap,
  WasmDirtyRect,
  WasmPageSize,
  WasmPdfLocation,
  WasmRect,
} from '../types/protocol.ts';

/** A factor, or the width of the viewer. */
export type Zoom = number | 'fit';

interface PageSlot {
  pageIndex: number;
  card: HTMLDivElement;
  frame: HTMLDivElement;
  canvas: HTMLCanvasElement;
  overlay: HTMLDivElement;
  renderedDpi: number | null;
  pendingDpi: number | null;
  pageSize: WasmPageSize;
  syncHighlightEls: HTMLElement[];
}

export interface PdfViewerOptions {
  container: HTMLElement;
  onViewportChange: (startPage: number, endPage: number) => void;
  onRequestPage: (pageIndex: number, dpi: number) => void;
  onCanvasClick: (pageIndex: number, xPt: number, yPt: number) => void;
}

const BASE_CSS_DPI = 96;
const POINTS_PER_INCH = 72;

/**
 * Multi-page scrollable Canvas2D PDF viewer supporting:
 * - True dirty-rect compositing via `ctx.putImageData` without clearing pages
 * - "Flash Dirty Rects" amber/cyan inspector overlays fading over 400 ms
 * - HiDPI DPR-aware zoom (`75%` - `200%`, or the width of the viewer)
 * - `IntersectionObserver` viewport tracking + lazy page rasterization
 * - Forward & backward sync highlight boxes
 */
export class PdfCanvasViewer {
  private readonly container: HTMLElement;
  private readonly stack: HTMLDivElement;
  private readonly onViewportChange: (startPage: number, endPage: number) => void;
  private readonly onRequestPage: (pageIndex: number, dpi: number) => void;
  private readonly onCanvasClick: (
    pageIndex: number,
    xPt: number,
    yPt: number,
  ) => void;

  private slots: PageSlot[] = [];
  private defaultPageSize: WasmPageSize = { widthPt: 612, heightPt: 792 };
  private zoom = 1;
  private fitsWidth = false;
  private readonly resizeObserver: ResizeObserver;
  private flashDirtyRects = true;
  private observer: IntersectionObserver;
  private visiblePages = new Set<number>();
  private lastViewportKey = '';

  constructor(options: PdfViewerOptions) {
    this.container = options.container;
    this.onViewportChange = options.onViewportChange;
    this.onRequestPage = options.onRequestPage;
    this.onCanvasClick = options.onCanvasClick;

    this.stack = document.createElement('div');
    this.stack.className = 'pdf-page-stack';
    this.container.appendChild(this.stack);

    this.observer = new IntersectionObserver(
      (entries) => this.handleIntersection(entries),
      {
        root: this.container,
        rootMargin: '200px 0px',
        threshold: [0, 0.1],
      },
    );
    this.resizeObserver = new ResizeObserver(() => {
      if (this.fitsWidth) {
        this.applyZoom(this.zoomToFit());
      }
    });
    this.resizeObserver.observe(this.container);
  }

  get currentDpi(): number {
    const dpr = Math.min(window.devicePixelRatio || 1, 3);
    return Math.round(BASE_CSS_DPI * this.zoom * dpr * 10) / 10;
  }

  get currentZoom(): number {
    return this.zoom;
  }

  setFlashDirtyRects(enabled: boolean): void {
    this.flashDirtyRects = enabled;
  }

  setZoom(zoom: Zoom): void {
    this.fitsWidth = zoom === 'fit';
    this.applyZoom(zoom === 'fit' ? this.zoomToFit() : Math.max(0.75, Math.min(2.0, zoom)));
  }

  /** The factor at which the widest page fills the viewer. */
  private zoomToFit(): number {
    const style = getComputedStyle(this.container);
    const available =
      this.container.clientWidth - parseFloat(style.paddingLeft) - parseFloat(style.paddingRight);
    const widthPt = this.slots.reduce(
      (widest, slot) => Math.max(widest, slot.pageSize.widthPt),
      this.slots.length > 0 ? 0 : this.defaultPageSize.widthPt,
    );
    const zoom = (available * POINTS_PER_INCH) / (widthPt * BASE_CSS_DPI);
    return Math.max(0.1, Math.min(2.0, zoom));
  }

  private applyZoom(zoom: number): void {
    if (Math.abs(zoom - this.zoom) < 0.001) {
      return;
    }
    const scrollTop = (this.container.scrollTop * zoom) / this.zoom;
    this.zoom = zoom;
    const dpi = this.currentDpi;
    for (const slot of this.slots) {
      this.applySlotCssSize(slot);
      slot.renderedDpi = null;
      slot.pendingDpi = null;
      this.clearSyncHighlights(slot);
    }
    this.container.scrollTop = scrollTop;
    this.requestVisiblePages(dpi);
  }

  /**
   * Initializes all page slots for a freshly opened document.
   */
  setDocument(pageSizes: WasmPageSize[]): void {
    this.observer.disconnect();
    this.visiblePages.clear();
    this.lastViewportKey = '';
    this.stack.innerHTML = '';
    this.slots = [];

    if (pageSizes[0]) {
      this.defaultPageSize = pageSizes[0];
    }

    for (let i = 0; i < pageSizes.length; i += 1) {
      const size = pageSizes[i] ?? this.defaultPageSize;
      const slot = this.createPageSlot(i, size);
      this.slots.push(slot);
      this.stack.appendChild(slot.card);
      this.observer.observe(slot.card);
    }

    if (this.fitsWidth) {
      this.applyZoom(this.zoomToFit());
    }

    this.container.scrollTop = 0;
    // Kick off first visible pages immediately before IntersectionObserver settles.
    const initialCount = Math.min(2, this.slots.length);
    for (let i = 0; i < initialCount; i += 1) {
      this.visiblePages.add(i);
    }
    this.requestVisiblePages(this.currentDpi);
    if (initialCount > 0) {
      this.onViewportChange(0, initialCount - 1);
    }
  }

  /**
   * Grows, shrinks or resizes the pages after an incremental edit without clearing unchanged
   * canvases.
   */
  syncPages(pageCount: number, pageSizes: WasmPageSize[] | null): void {
    this.defaultPageSize = pageSizes?.[0] ?? this.defaultPageSize;
    while (this.slots.length > pageCount) {
      const removed = this.slots.pop();
      if (!removed) break;
      this.observer.unobserve(removed.card);
      this.visiblePages.delete(removed.pageIndex);
      removed.card.remove();
    }

    while (this.slots.length < pageCount) {
      const idx = this.slots.length;
      const slot = this.createPageSlot(idx, this.defaultPageSize);
      this.slots.push(slot);
      this.stack.appendChild(slot.card);
      this.observer.observe(slot.card);
    }

    pageSizes?.forEach((size, i) => {
      const slot = this.slots[i];
      if (
        slot &&
        (slot.pageSize.widthPt !== size.widthPt || slot.pageSize.heightPt !== size.heightPt)
      ) {
        slot.pageSize = size;
        this.applySlotCssSize(slot);
        this.clearSyncHighlights(slot);
        this.forgetBitmap(slot);
      }
    });
    if (pageSizes && this.fitsWidth) {
      this.applyZoom(this.zoomToFit());
    }
  }

  /** Has the page rendered again, at once if it is visible. */
  private forgetBitmap(slot: PageSlot): void {
    slot.renderedDpi = null;
    slot.pendingDpi = null;
    if (this.visiblePages.has(slot.pageIndex)) {
      this.ensurePageRequested(slot, this.currentDpi);
    }
  }

  /**
   * Paints a full rendered page bitmap onto its `<canvas>`.
   */
  paintFullPage(bitmap: RenderedPageBitmap): void {
    const slot = this.slots[bitmap.pageIndex];
    if (!slot) {
      return;
    }
    if (Math.abs(bitmap.dpi - this.currentDpi) > 0.5) {
      return;
    }

    if (
      slot.canvas.width !== bitmap.width ||
      slot.canvas.height !== bitmap.height
    ) {
      slot.canvas.width = bitmap.width;
      slot.canvas.height = bitmap.height;
    }

    const ctx = slot.canvas.getContext('2d');
    if (!ctx) {
      return;
    }
    const imageData = toImageData(bitmap.rgba, bitmap.width, bitmap.height);
    ctx.putImageData(imageData, bitmap.offsetX, bitmap.offsetY);
    slot.renderedDpi = bitmap.dpi;
    slot.pendingDpi = null;
    slot.card.dataset.rendered = 'true';
  }

  /** Clears the pending request of a page whose render failed, so that a later scroll or edit asks again. */
  renderFailed(pageIndex: number, dpi: number): void {
    const slot = this.slots[pageIndex];
    if (slot && slot.pendingDpi !== null && Math.abs(slot.pendingDpi - dpi) <= 0.5) {
      slot.pendingDpi = null;
    }
  }

  /**
   * Invalidates all cached pages (e.g., after background compaction) and repaints visible ones.
   */
  invalidateAllPages(): void {
    for (const slot of this.slots) {
      slot.renderedDpi = null;
      slot.pendingDpi = null;
    }
    this.requestVisiblePages(this.currentDpi);
  }

  /**
   * Composites ONLY the received dirty-rect strips onto their target page canvases
   * via `ctx.putImageData` — never clearing or repainting the rest of the page!
   *
   * Pages in `dirtyRects` that no region covers are rendered when they come into view.
   */
  applyDirtyRegions(regions: DirtyRegionBitmap[], dirtyRects: WasmDirtyRect[]): void {
    const painted = new Set(regions.map((region) => region.pageIndex));
    for (const pageIndex of new Set(dirtyRects.map((rect) => rect.pageIndex))) {
      const slot = this.slots[pageIndex];
      if (slot && !painted.has(pageIndex)) {
        this.forgetBitmap(slot);
      }
    }
    const dpi = this.currentDpi;
    for (const region of regions) {
      const slot = this.slots[region.pageIndex];
      if (!slot) {
        continue;
      }

      if (slot.renderedDpi === null || Math.abs(slot.renderedDpi - dpi) > 0.5) {
        if (this.visiblePages.has(slot.pageIndex)) {
          this.ensurePageRequested(slot, dpi);
        }
        continue;
      }

      const ctx = slot.canvas.getContext('2d');
      if (!ctx) {
        continue;
      }

      const maxW = Math.min(region.width, slot.canvas.width - region.offsetX);
      const maxH = Math.min(region.height, slot.canvas.height - region.offsetY);
      if (maxW <= 0 || maxH <= 0 || region.offsetX < 0 || region.offsetY < 0) {
        continue;
      }

      const imageData = toImageData(region.rgba, region.width, region.height);
      if (maxW === region.width && maxH === region.height) {
        ctx.putImageData(imageData, region.offsetX, region.offsetY);
      } else {
        ctx.putImageData(imageData, region.offsetX, region.offsetY, 0, 0, maxW, maxH);
      }

      slot.card.dataset.dirtyCount = String(
        Number(slot.card.dataset.dirtyCount ?? '0') + 1,
      );

      if (this.flashDirtyRects) {
        this.spawnDirtyFlash(slot, region.pdfRect);
      }
    }
  }

  /**
   * Highlights forward-sync target rectangles on their pages and optionally scrolls into view.
   */
  highlightForwardSync(
    locations: WasmPdfLocation[],
    scrollIntoView: boolean,
  ): void {
    for (const slot of this.slots) {
      this.clearSyncHighlights(slot);
    }

    if (locations.length === 0) {
      return;
    }

    for (const loc of locations) {
      const slot = this.slots[loc.pageIndex];
      if (!slot) {
        continue;
      }
      const box = this.createRectOverlay(
        slot,
        { x: loc.x, y: loc.y, width: loc.width, height: loc.height },
        'sync-highlight-box',
      );
      slot.overlay.appendChild(box);
      slot.syncHighlightEls.push(box);
    }

    const first = locations[0];
    if (scrollIntoView && first) {
      const slot = this.slots[first.pageIndex];
      if (slot && !this.isRectVisibleInViewport(slot, first.y, first.height)) {
        // Centre the highlight itself: a page can be taller than the viewport.
        slot.syncHighlightEls[0]?.scrollIntoView({
          behavior: 'smooth',
          block: 'center',
          inline: 'nearest',
        });
      }
    }
  }

  /**
   * Highlights the clicked backward-sync PDF bounding box.
   */
  highlightBackwardSync(pageIndex: number, rect: WasmRect): void {
    for (const slot of this.slots) {
      this.clearSyncHighlights(slot);
    }
    const slot = this.slots[pageIndex];
    if (!slot) {
      return;
    }
    const box = this.createRectOverlay(
      slot,
      rect,
      'sync-highlight-box sync-highlight-click',
    );
    slot.overlay.appendChild(box);
    slot.syncHighlightEls.push(box);
  }

  dispose(): void {
    this.resizeObserver.disconnect();
    this.observer.disconnect();
    this.stack.remove();
  }

  private createPageSlot(pageIndex: number, pageSize: WasmPageSize): PageSlot {
    const card = document.createElement('div');
    card.className = 'page-card';
    card.dataset.pageIndex = String(pageIndex);

    const badge = document.createElement('div');
    badge.className = 'page-badge';
    badge.textContent = `Page ${pageIndex + 1}`;
    card.appendChild(badge);

    const frame = document.createElement('div');
    frame.className = 'page-frame';

    const canvas = document.createElement('canvas');
    canvas.className = 'page-canvas';

    const overlay = document.createElement('div');
    overlay.className = 'page-overlay';

    frame.appendChild(canvas);
    frame.appendChild(overlay);
    card.appendChild(frame);

    const slot: PageSlot = {
      pageIndex,
      card,
      frame,
      canvas,
      overlay,
      renderedDpi: null,
      pendingDpi: null,
      pageSize,
      syncHighlightEls: [],
    };
    this.applySlotCssSize(slot);

    canvas.addEventListener('click', (event) => {
      const rect = canvas.getBoundingClientRect();
      if (rect.width <= 0 || rect.height <= 0) {
        return;
      }
      const xPt = ((event.clientX - rect.left) / rect.width) * slot.pageSize.widthPt;
      const yPt = ((event.clientY - rect.top) / rect.height) * slot.pageSize.heightPt;
      this.onCanvasClick(slot.pageIndex, xPt, yPt);
    });

    return slot;
  }

  private applySlotCssSize(slot: PageSlot): void {
    const cssWidth = (slot.pageSize.widthPt * BASE_CSS_DPI * this.zoom) / POINTS_PER_INCH;
    const cssHeight = (slot.pageSize.heightPt * BASE_CSS_DPI * this.zoom) / POINTS_PER_INCH;
    slot.frame.style.width = `${cssWidth}px`;
    slot.frame.style.height = `${cssHeight}px`;
  }

  private handleIntersection(entries: IntersectionObserverEntry[]): void {
    for (const entry of entries) {
      const idx = Number((entry.target as HTMLElement).dataset.pageIndex ?? '-1');
      if (idx < 0 || idx >= this.slots.length) {
        continue;
      }
      if (entry.isIntersecting) {
        this.visiblePages.add(idx);
      } else {
        this.visiblePages.delete(idx);
      }
    }

    if (this.visiblePages.size === 0) {
      return;
    }

    let first = Infinity;
    let last = -1;
    for (const idx of this.visiblePages) {
      if (idx < first) first = idx;
      if (idx > last) last = idx;
    }

    const key = `${first}:${last}`;
    if (key !== this.lastViewportKey) {
      this.lastViewportKey = key;
      this.onViewportChange(first, last);
    }

    this.requestVisiblePages(this.currentDpi);
  }

  private requestVisiblePages(dpi: number): void {
    for (const idx of this.visiblePages) {
      const slot = this.slots[idx];
      if (slot) {
        this.ensurePageRequested(slot, dpi);
      }
    }
  }

  private ensurePageRequested(slot: PageSlot, dpi: number): void {
    if (
      (slot.renderedDpi !== null && Math.abs(slot.renderedDpi - dpi) <= 0.5) ||
      (slot.pendingDpi !== null && Math.abs(slot.pendingDpi - dpi) <= 0.5)
    ) {
      return;
    }
    slot.pendingDpi = dpi;
    this.onRequestPage(slot.pageIndex, dpi);
  }

  private spawnDirtyFlash(slot: PageSlot, pdfRect: WasmRect): void {
    const el = this.createRectOverlay(slot, pdfRect, 'dirty-flash-box');
    el.addEventListener(
      'animationend',
      () => {
        el.remove();
      },
      { once: true },
    );
    // Safety cleanup in case reduced-motion disables animations.
    window.setTimeout(() => {
      el.remove();
    }, 500);
    slot.overlay.appendChild(el);
  }

  private createRectOverlay(
    slot: PageSlot,
    rect: WasmRect,
    className: string,
  ): HTMLDivElement {
    const el = document.createElement('div');
    el.className = className;
    const leftPct = (rect.x / slot.pageSize.widthPt) * 100;
    const topPct = (rect.y / slot.pageSize.heightPt) * 100;
    const widthPct = (rect.width / slot.pageSize.widthPt) * 100;
    const heightPct = (rect.height / slot.pageSize.heightPt) * 100;

    el.style.left = `${Math.max(0, leftPct)}%`;
    el.style.top = `${Math.max(0, topPct)}%`;
    el.style.width = `${Math.max(0.4, Math.min(100 - leftPct, widthPct))}%`;
    el.style.height = `${Math.max(0.4, Math.min(100 - topPct, heightPct))}%`;
    return el;
  }

  private clearSyncHighlights(slot: PageSlot): void {
    for (const el of slot.syncHighlightEls) {
      el.remove();
    }
    slot.syncHighlightEls = [];
  }

  private isRectVisibleInViewport(
    slot: PageSlot,
    yPt: number,
    heightPt: number,
  ): boolean {
    const cRect = this.container.getBoundingClientRect();
    const fRect = slot.frame.getBoundingClientRect();
    if (fRect.height <= 0) {
      return false;
    }
    const yTop = fRect.top + (yPt / slot.pageSize.heightPt) * fRect.height;
    const yBottom = yTop + (heightPt / slot.pageSize.heightPt) * fRect.height;
    return yTop >= cRect.top && yBottom <= cRect.bottom;
  }
}

function toImageData(
  rgba: Uint8ClampedArray,
  width: number,
  height: number,
): ImageData {
  // ImageData needs an ArrayBuffer, and the worker sends its bitmaps in one. Copy only other buffers.
  const data = rgba.buffer instanceof ArrayBuffer
    ? (rgba as Uint8ClampedArray<ArrayBuffer>)
    : new Uint8ClampedArray(rgba);
  return new ImageData(data, width, height);
}
