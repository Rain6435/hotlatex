import type { ExportPdfMode, TypesettingEngine } from '../types/protocol.ts';
import type { SampleTemplate } from '../templates/samples.ts';

export interface TelemetryState {
  latencyMs: number | null;
  patchSizeBytes: number | null;
  revision: number;
  eofCount: number;
  pageCount: number;
  status?: string;
}

export interface ToolbarOptions {
  container: HTMLElement;
  templates: SampleTemplate[];
  initialTemplateId: SampleTemplate['id'];
  initialTheme: 'dark' | 'light';
  initialFlashDirty: boolean;
  initialEngine: TypesettingEngine;
  /** Whether the site hosts XeTeX. */
  hasXetex: boolean;
  /** The page with the licenses, on sites that have one. */
  licensesUrl?: string;
  onTemplateChange: (id: SampleTemplate['id']) => void;
  onEngineChange: (engine: TypesettingEngine) => void;
  onOpenFiles: (files: File[]) => void;
  onZoomChange: (zoom: number) => void;
  onToggleFlashDirty: (enabled: boolean) => void;
  onToggleTheme: (theme: 'dark' | 'light') => void;
  onExport: (mode: ExportPdfMode) => void;
}

const ZOOM_STEPS = [0.75, 1.0, 1.25, 1.5, 1.75, 2.0] as const;

export function formatBytes(bytes: number | null): string {
  if (bytes === null) {
    return '—';
  }
  if (bytes < 1024) {
    return `${bytes} B`;
  }
  if (bytes < 1024 * 1024) {
    return `${(bytes / 1024).toFixed(1)} KB`;
  }
  return `${(bytes / (1024 * 1024)).toFixed(2)} MB`;
}

export function formatLatency(ms: number | null): string {
  if (ms === null) {
    return '—';
  }
  return ms < 10 ? `${ms.toFixed(1)} ms` : `${Math.round(ms)} ms`;
}

/**
 * Top telemetry HUD, template switcher, zoom & inspector controls, and export menu.
 */
export class AppToolbar {
  private readonly templateSelect: HTMLSelectElement;
  private readonly latencyValue: HTMLSpanElement;
  private readonly patchValue: HTMLSpanElement;
  private readonly revisionValue: HTMLSpanElement;
  private readonly pagesValue: HTMLSpanElement;
  private readonly zoomSelect: HTMLSelectElement;
  private readonly flashBtn: HTMLButtonElement;
  private readonly themeBtn: HTMLButtonElement;
  private readonly exportMenu: HTMLDivElement;

  private zoom = 1.0;
  private flashDirty: boolean;
  private theme: 'dark' | 'light';

  constructor(options: ToolbarOptions) {
    this.flashDirty = options.initialFlashDirty;
    this.theme = options.initialTheme;

    const bar = options.container;
    bar.className = 'toolbar';

    // Left: brand + template switcher
    const left = document.createElement('div');
    left.className = 'toolbar-group toolbar-left';

    const brand = document.createElement('div');
    brand.className = 'brand';
    brand.innerHTML =
      '<span class="brand-mark">hlx</span><span class="brand-name">hotlatex</span>';

    const templateSelect = document.createElement('select');
    templateSelect.className = 'toolbar-select';
    templateSelect.ariaLabel = 'Document template';
    for (const tpl of options.templates) {
      const opt = document.createElement('option');
      opt.value = tpl.id;
      opt.textContent = tpl.name;
      opt.title = tpl.description;
      if (tpl.id === options.initialTemplateId) {
        opt.selected = true;
      }
      templateSelect.appendChild(opt);
    }
    templateSelect.addEventListener('change', () => {
      options.onTemplateChange(templateSelect.value as SampleTemplate['id']);
    });

    this.templateSelect = templateSelect;

    const fileInput = document.createElement('input');
    fileInput.type = 'file';
    fileInput.multiple = true;
    fileInput.hidden = true;
    fileInput.addEventListener('change', () => {
      options.onOpenFiles([...(fileInput.files ?? [])]);
      // The same file can be opened again after a change.
      fileInput.value = '';
    });
    const openBtn = document.createElement('button');
    openBtn.type = 'button';
    openBtn.className = 'toggle-btn';
    openBtn.textContent = 'Open…';
    openBtn.title = 'Open .tex files with their figures, or a .zip from Overleaf';
    openBtn.addEventListener('click', () => fileInput.click());

    const engineSelect = document.createElement('select');
    engineSelect.className = 'toolbar-select engine-select';
    engineSelect.ariaLabel = 'Typesetting engine';
    engineSelect.title = options.hasXetex
      ? 'Full LaTeX looks like Overleaf. The built-in engine starts at once and covers common LaTeX.'
      : 'This site does not host the full LaTeX engine.';
    for (const [value, label] of [
      ['xetex', 'Full LaTeX (XeTeX)'],
      ['builtin', 'Built-in engine'],
    ] as const) {
      const opt = document.createElement('option');
      opt.value = value;
      opt.textContent = label;
      opt.disabled = value === 'xetex' && !options.hasXetex;
      opt.selected = value === options.initialEngine;
      engineSelect.appendChild(opt);
    }
    engineSelect.addEventListener('change', () => {
      options.onEngineChange(engineSelect.value as TypesettingEngine);
    });

    left.append(brand, templateSelect, openBtn, fileInput, engineSelect);
    if (options.licensesUrl) {
      const licenses = document.createElement('a');
      licenses.className = 'licenses-link';
      licenses.href = options.licensesUrl;
      licenses.target = '_blank';
      licenses.textContent = 'Licenses';
      licenses.title = 'Licenses and source code of everything on this page';
      left.append(licenses);
    }

    // Center: live telemetry HUD
    const center = document.createElement('div');
    center.className = 'toolbar-group telemetry-group';

    const lat = createMetric('Latency', '—', 'metric-latency');
    this.latencyValue = lat.value;
    const patch = createMetric('Last Patch', '—', 'metric-patch');
    this.patchValue = patch.value;
    const rev = createMetric('Revisions', 'Rev 0 · 0 %%EOF', 'metric-rev');
    this.revisionValue = rev.value;
    const pages = createMetric('Pages', '0', 'metric-pages');
    this.pagesValue = pages.value;

    center.append(lat.el, patch.el, rev.el, pages.el);

    // Right: zoom, flash dirty rects, theme, export dropdown
    const right = document.createElement('div');
    right.className = 'toolbar-group toolbar-right';

    const zoomOut = document.createElement('button');
    zoomOut.type = 'button';
    zoomOut.className = 'icon-btn';
    zoomOut.title = 'Zoom out';
    zoomOut.textContent = '−';
    zoomOut.addEventListener('click', () => {
      const next = Math.max(0.75, Math.round((this.zoom - 0.25) * 100) / 100);
      this.setZoom(next);
      options.onZoomChange(next);
    });

    this.zoomSelect = document.createElement('select');
    this.zoomSelect.className = 'toolbar-select zoom-select';
    this.zoomSelect.ariaLabel = 'Zoom level';
    for (const step of ZOOM_STEPS) {
      const opt = document.createElement('option');
      opt.value = String(step);
      opt.textContent = `${Math.round(step * 100)}%`;
      if (Math.abs(step - 1.0) < 0.001) {
        opt.selected = true;
      }
      this.zoomSelect.appendChild(opt);
    }
    this.zoomSelect.addEventListener('change', () => {
      const next = Number(this.zoomSelect.value);
      this.zoom = next;
      options.onZoomChange(next);
    });

    const zoomIn = document.createElement('button');
    zoomIn.type = 'button';
    zoomIn.className = 'icon-btn';
    zoomIn.title = 'Zoom in';
    zoomIn.textContent = '+';
    zoomIn.addEventListener('click', () => {
      const next = Math.min(2.0, Math.round((this.zoom + 0.25) * 100) / 100);
      this.setZoom(next);
      options.onZoomChange(next);
    });

    const zoomWrap = document.createElement('div');
    zoomWrap.className = 'zoom-control';
    zoomWrap.append(zoomOut, this.zoomSelect, zoomIn);

    this.flashBtn = document.createElement('button');
    this.flashBtn.type = 'button';
    this.flashBtn.className = 'toggle-btn';
    this.flashBtn.title = 'Outline repainted DirtyRect strips in amber/cyan';
    this.updateFlashButton();
    this.flashBtn.addEventListener('click', () => {
      this.flashDirty = !this.flashDirty;
      this.updateFlashButton();
      options.onToggleFlashDirty(this.flashDirty);
    });

    this.themeBtn = document.createElement('button');
    this.themeBtn.type = 'button';
    this.themeBtn.className = 'icon-btn theme-btn';
    this.themeBtn.title = 'Toggle dark / light theme';
    this.updateThemeButton();
    this.themeBtn.addEventListener('click', () => {
      this.theme = this.theme === 'dark' ? 'light' : 'dark';
      this.updateThemeButton();
      options.onToggleTheme(this.theme);
    });

    const exportWrap = document.createElement('div');
    exportWrap.className = 'export-dropdown';

    const exportTrigger = document.createElement('button');
    exportTrigger.type = 'button';
    exportTrigger.className = 'export-btn';
    exportTrigger.textContent = 'Export PDF ▾';

    this.exportMenu = document.createElement('div');
    this.exportMenu.className = 'export-menu';
    this.exportMenu.hidden = true;

    const exportItems: Array<{
      mode: ExportPdfMode;
      label: string;
      hint: string;
    }> = [
      {
        mode: 'live-session',
        label: 'Live Session PDF',
        hint: 'Incremental %%EOF revisions',
      },
      {
        mode: 'standard',
        label: 'Compacted PDF 2.0',
        hint: 'Single-xref font-subsetted',
      },
      {
        mode: 'pdf-a4',
        label: 'PDF/A-4 (ISO 19005-4)',
        hint: 'Long-term archival',
      },
      {
        mode: 'pdf-ua2',
        label: 'PDF/UA-2 (ISO 14289-2)',
        hint: 'Tagged accessibility',
      },
      {
        mode: 'pdf-a4-ua2',
        label: 'PDF/A-4 + PDF/UA-2',
        hint: 'Dual conformance export',
      },
    ];

    for (const item of exportItems) {
      const btn = document.createElement('button');
      btn.type = 'button';
      btn.className = 'export-item';
      btn.innerHTML = `<span class="export-item-label">${item.label}</span><span class="export-item-hint">${item.hint}</span>`;
      btn.addEventListener('click', () => {
        this.exportMenu.hidden = true;
        options.onExport(item.mode);
      });
      this.exportMenu.appendChild(btn);
    }

    exportTrigger.addEventListener('click', (e) => {
      e.stopPropagation();
      this.exportMenu.hidden = !this.exportMenu.hidden;
    });
    document.addEventListener('click', () => {
      this.exportMenu.hidden = true;
    });

    exportWrap.append(exportTrigger, this.exportMenu);
    right.append(zoomWrap, this.flashBtn, this.themeBtn, exportWrap);

    bar.append(left, center, right);
  }

  /** Shows the name of an opened project in place of a template's. */
  showProject(name: string): void {
    this.templateSelect.querySelector('[data-project]')?.remove();
    const opt = document.createElement('option');
    opt.dataset.project = '';
    opt.disabled = true;
    opt.textContent = name;
    this.templateSelect.append(opt);
    opt.selected = true;
  }

  setZoom(zoom: number): void {
    this.zoom = zoom;
    const match = ZOOM_STEPS.find((s) => Math.abs(s - zoom) < 0.01);
    if (match !== undefined) {
      this.zoomSelect.value = String(match);
    }
  }

  updateTelemetry(state: TelemetryState): void {
    this.latencyValue.textContent = formatLatency(state.latencyMs);
    this.patchValue.textContent = formatBytes(state.patchSizeBytes);
    this.revisionValue.textContent = `Rev ${state.revision} · ${state.eofCount} %%EOF`;
    this.pagesValue.textContent = `${state.pageCount} ${state.pageCount === 1 ? 'page' : 'pages'}`;

    this.latencyValue.classList.toggle(
      'metric-fast',
      state.latencyMs !== null && state.latencyMs <= 20,
    );
    this.patchValue.classList.toggle(
      'metric-fast',
      state.patchSizeBytes !== null && state.patchSizeBytes < 15 * 1024,
    );
  }

  private updateFlashButton(): void {
    this.flashBtn.classList.toggle('active', this.flashDirty);
    this.flashBtn.setAttribute('aria-pressed', String(this.flashDirty));
    this.flashBtn.textContent = this.flashDirty
      ? 'Flash Dirty Rects: ON'
      : 'Flash Dirty Rects: OFF';
  }

  private updateThemeButton(): void {
    this.themeBtn.textContent = this.theme === 'dark' ? '☀' : '☾';
  }
}

function createMetric(
  label: string,
  initial: string,
  id: string,
): { el: HTMLDivElement; value: HTMLSpanElement } {
  const el = document.createElement('div');
  el.className = 'telemetry-badge';

  const lbl = document.createElement('span');
  lbl.className = 'telemetry-label';
  lbl.textContent = label;

  const value = document.createElement('span');
  value.className = 'telemetry-value';
  value.id = id;
  value.textContent = initial;

  el.append(lbl, value);
  return { el, value };
}
