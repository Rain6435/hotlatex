import type { WasmDiagnostic } from '../types/protocol.ts';

export interface DiagnosticsPanelOptions {
  container: HTMLElement;
  onJump: (line0: number, colUtf16: number) => void;
}

/**
 * Collapsible diagnostics drawer beneath the LaTeX editor with clickable jump-to-source
 * rows and fuzzy command suggestions.
 */
export class DiagnosticsPanel {
  private readonly header: HTMLButtonElement;
  private readonly countBadge: HTMLSpanElement;
  private readonly chevron: HTMLSpanElement;
  private readonly list: HTMLDivElement;
  private readonly onJump: (line0: number, colUtf16: number) => void;
  private collapsed = true;

  constructor(options: DiagnosticsPanelOptions) {
    this.onJump = options.onJump;

    options.container.classList.add('diagnostics-panel');

    this.header = document.createElement('button');
    this.header.type = 'button';
    this.header.className = 'diagnostics-header';

    const titleWrap = document.createElement('span');
    titleWrap.className = 'diagnostics-title-wrap';

    const label = document.createElement('span');
    label.textContent = 'Diagnostics';

    this.countBadge = document.createElement('span');
    this.countBadge.className = 'diag-count diag-count-ok';
    this.countBadge.textContent = '0 issues';

    titleWrap.appendChild(label);
    titleWrap.appendChild(this.countBadge);

    this.chevron = document.createElement('span');
    this.chevron.className = 'diagnostics-chevron';
    this.chevron.textContent = '▸';

    this.header.appendChild(titleWrap);
    this.header.appendChild(this.chevron);
    this.header.addEventListener('click', () => this.toggle());

    this.list = document.createElement('div');
    this.list.className = 'diagnostics-list';
    this.list.hidden = true;

    options.container.appendChild(this.header);
    options.container.appendChild(this.list);
  }

  update(diagnostics: WasmDiagnostic[]): void {
    const errors = diagnostics.filter((d) => d.severity === 'error').length;
    const warnings = diagnostics.filter((d) => d.severity === 'warning').length;

    if (diagnostics.length === 0) {
      this.countBadge.className = 'diag-count diag-count-ok';
      this.countBadge.textContent = '0 issues';
      this.list.innerHTML =
        '<div class="diag-empty">No errors or warnings. Document compiled cleanly.</div>';
      return;
    }

    if (errors > 0) {
      this.countBadge.className = 'diag-count diag-count-err';
      this.countBadge.textContent = `${errors} err · ${warnings} warn`;
      if (this.collapsed) {
        this.setCollapsed(false);
      }
    } else {
      this.countBadge.className = 'diag-count diag-count-warn';
      this.countBadge.textContent = `${diagnostics.length} ${diagnostics.length === 1 ? 'warning' : 'warnings'}`;
    }

    this.list.innerHTML = '';
    for (const diag of diagnostics) {
      const row = document.createElement('button');
      row.type = 'button';
      row.className = `diag-row diag-row-${diag.severity}`;

      const sev = document.createElement('span');
      sev.className = `diag-sev diag-sev-${diag.severity}`;
      sev.textContent = diag.severity.toUpperCase();

      const body = document.createElement('span');
      body.className = 'diag-body';

      const msg = document.createElement('span');
      msg.className = 'diag-message';
      msg.textContent = diag.message;
      body.appendChild(msg);

      if (diag.suggestion) {
        const hint = document.createElement('span');
        hint.className = 'diag-suggestion';
        hint.textContent = diag.suggestion;
        body.appendChild(hint);
      }

      const locEl = document.createElement('span');
      locEl.className = 'diag-loc';
      if (diag.location) {
        locEl.textContent = `L${diag.location.line + 1}:C${diag.location.colUtf16 + 1}`;
        row.addEventListener('click', () => {
          this.onJump(diag.location!.line, diag.location!.colUtf16);
        });
      } else {
        locEl.textContent = 'global';
        row.disabled = true;
      }

      row.appendChild(sev);
      row.appendChild(body);
      row.appendChild(locEl);
      this.list.appendChild(row);
    }
  }

  private toggle(): void {
    this.setCollapsed(!this.collapsed);
  }

  private setCollapsed(collapsed: boolean): void {
    this.collapsed = collapsed;
    this.list.hidden = collapsed;
    this.chevron.textContent = collapsed ? '▸' : '▾';
  }
}
