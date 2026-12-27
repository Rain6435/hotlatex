import type { Utf8EditDelta, VirtualAsset } from '../types/protocol.ts';
import { WORK } from './engineHost.ts';
import type { TexInstallation } from './loadTex.ts';
import { BEGIN_DOCUMENT, preambleOf, texFormatOf } from './texFormat.ts';
import { TexSession, type StepResult, type TexFormat } from './texSession.ts';
import { loadedPackages, TREE_ROOT } from './texTree.ts';

/** Longest time that the typesetting blocks its worker at once. */
const SLICE_MS = 150;
/** The same for work in the background, which edits wait for. */
const BACKGROUND_SLICE_MS = 12;
/** Time in the background after which new pages are shown. */
const BACKGROUND_MS = 48;
/** Time that an edit waits for the visible pages before it is left to the background. */
const VIEWPORT_MS = 500;

/** The part of `WasmHotLatexEngine` that takes the pages. */
export interface PageReceiver {
  tex_page(xdv: Uint8Array, synctex: Uint8Array): void;
  tex_checkpoint(): void;
  tex_rewind(pageCount: number): void;
  tex_finished(log: string): void;
}

/** Document that XeTeX typesets for a `WasmHotLatexEngine`. */
export class TexDocument {
  readonly #installation: TexInstallation;
  readonly #receiver: PageReceiver;
  readonly #rootPath: string;
  readonly #files: Map<string, Uint8Array>;
  #format: TexFormat;
  #session: TexSession;
  /** Whether the document turned out to need XeLaTeX, whatever its source says. */
  #needsXelatex = false;
  #source: Uint8Array;
  /** The part of the source that can load packages. */
  #preamble = '';
  #preambleEnd = 0;
  #prefetched = '';
  #packages = new Set<string>();
  #log = '';

  constructor(
    installation: TexInstallation,
    receiver: PageReceiver,
    rootPath: string,
    source: string,
    assets: VirtualAsset[],
  ) {
    this.#installation = installation;
    this.#receiver = receiver;
    this.#rootPath = rootPath;
    this.#source = new TextEncoder().encode(source);
    this.#readPreamble();
    this.#files = new Map(assets.map(({ path, bytes }) => [path, bytes]));
    this.#format = this.#wantedFormat();
    this.#session = this.#newSession();
  }

  get format(): TexFormat {
    return this.#format;
  }

  /** Typesets until there is something to show. */
  async open(): Promise<void> {
    await this.#prepare();
    while (this.#session.pageCount === 0 && this.#step(1) !== 'done') {
      await this.#prepare();
    }
    if (this.#session.pageCount === 0) {
      const error = /^(?:! |\S+:\d+: )(.*)/m.exec(this.#log)?.[1];
      throw new Error(error ?? 'LaTeX produced no pages');
    }
  }

  /** Applies `edits` and typesets up to and including `lastPage`, unless that takes too long. */
  async edit(edits: Utf8EditDelta[], lastPage: number): Promise<void> {
    const before = this.#source;
    try {
      await this.#applyEdits(edits, lastPage);
    } catch (err) {
      // The sender still has the edits, because the PDF engine never got them.
      this.#source = before;
      this.#readPreamble();
      throw err;
    }
  }

  async #applyEdits(edits: Utf8EditDelta[], lastPage: number): Promise<void> {
    let start = Infinity;
    for (const edit of edits) {
      this.#source = splice(this.#source, edit);
      start = Math.min(start, edit.startByte);
    }
    // Behind the preamble, nothing changes the format or the packages.
    if (start < this.#preambleEnd) {
      this.#readPreamble();
    }
    const format = this.#wantedFormat();
    if (format === this.#format) {
      this.#session.edit(withoutPdfOutput(this.#source), start);
    } else {
      this.#use(format);
    }
    await this.#prepare();
    const deadline = performance.now() + VIEWPORT_MS;
    while (
      this.#session.pageCount <= lastPage &&
      performance.now() < deadline &&
      this.#step(lastPage + 1) !== 'done'
    ) {
      await this.#prepare();
    }
  }

  /** Continues with the rest of the document for a short time, or until `isWanted` elsewhere. */
  async proceed(isWanted: () => boolean): Promise<StepResult> {
    const deadline = performance.now() + BACKGROUND_MS;
    let result: StepResult;
    do {
      await this.#prepare();
      result = this.#step(Infinity, BACKGROUND_SLICE_MS);
      await receiveMessages();
    } while (result === 'running' && performance.now() < deadline && !isWanted());
    return result;
  }

  #newSession(): TexSession {
    const receiver = this.#receiver;
    const files = new Map(this.#files).set(this.#rootPath, withoutPdfOutput(this.#source));
    return new TexSession(
      this.#installation.modules,
      this.#installation.tree,
      this.#format,
      {
        rewind: (count) => receiver.tex_rewind(count),
        checkpoint: () => receiver.tex_checkpoint(),
        page: ({ xdv, synctex }) => receiver.tex_page(xdv, synctex),
        finished: (log) => {
          this.#log = log;
          if (log.includes(NEEDS_XELATEX)) {
            this.#needsXelatex = true;
          } else {
            receiver.tex_finished(log);
          }
        },
      },
      this.#rootPath,
      files,
    );
  }

  #step(pages: number, milliseconds = SLICE_MS): StepResult {
    const result = this.#session.step(milliseconds, pages);
    if (this.#needsXelatex && this.#format !== 'xelatex') {
      this.#use('xelatex');
      return 'running';
    }
    return result;
  }

  /** Starts the document again with another format. */
  #use(format: TexFormat): void {
    this.#format = format;
    this.#session = this.#newSession();
  }

  #wantedFormat(): TexFormat {
    // Packages of the project that need XeLaTeX are noticed when they load `fontspec`.
    return this.#needsXelatex ? 'xelatex' : texFormatOf(this.#preamble);
  }

  #readPreamble(): void {
    this.#preamble = preambleOf(new TextDecoder().decode(this.#source));
    this.#preambleEnd = this.#preamble.endsWith(BEGIN_DOCUMENT)
      ? new TextEncoder().encode(this.#preamble).length
      : Infinity;
  }

  /** Downloads what the next step needs. */
  async #prepare(): Promise<void> {
    await Promise.all([this.#installation.loadFormat(this.#format), this.#prefetch()]);
  }

  /** Downloads packages side by side that the source did not load before. */
  async #prefetch(): Promise<void> {
    const source = this.#preamble;
    if (source === this.#prefetched) {
      return;
    }
    const packages = loadedPackages(source);
    if ([...packages].some((name) => !this.#packages.has(name))) {
      await this.#installation.prefetch(source);
      this.#packages = packages;
    }
    this.#prefetched = source;
  }
}

/** Lets the worker take in messages that have arrived. */
function receiveMessages(): Promise<void> {
  return new Promise((resolve) => {
    const { port1, port2 } = new MessageChannel();
    port1.onmessage = () => {
      port1.close();
      resolve();
    };
    port2.postMessage(null);
  });
}

/**
 * Reads a file for the PDF writer, which asks for full paths of either the tree or the project,
 * without their first slash, or for bare file names.
 */
export function readTexFile(
  { tree }: TexInstallation,
  assets: VirtualAsset[],
  path: string,
): Uint8Array | null {
  if (`/${path}`.startsWith(`${TREE_ROOT}/`)) {
    return tree.read(`/${path}`);
  }
  if (`/${path}`.startsWith(`${WORK}/`)) {
    const name = path.slice(WORK.length);
    return assets.find((asset) => asset.path === name)?.bytes ?? null;
  }
  return path.includes('/') ? null : tree.readByName(path);
}

/** Written to the log by the pdfLaTeX format when a package loads OpenType fonts. */
const NEEDS_XELATEX = 'hlx: this document needs xelatex';

/**
 * Blanks out `\pdfoutput=1`, which arXiv asks for. XeTeX has no such command, and packages would
 * take one for a sign of pdfTeX.
 */
export function withoutPdfOutput(source: Uint8Array): Uint8Array {
  // One character per byte keeps the offsets.
  const text = new TextDecoder('latin1').decode(source.subarray(0, PREAMBLE_START));
  const match = /\\pdfoutput\s*=?\s*[01]/.exec(text);
  return match ? source.slice().fill(0x20, match.index, match.index + match[0].length) : source;
}

/** Bytes in which `\pdfoutput` is looked for; arXiv wants it in the first lines. */
const PREAMBLE_START = 4096;

function splice(source: Uint8Array, { startByte, endByte, replacement }: Utf8EditDelta): Uint8Array {
  const inserted = new TextEncoder().encode(replacement);
  const result = new Uint8Array(source.length - (endByte - startByte) + inserted.length);
  result.set(source.subarray(0, startByte));
  result.set(inserted, startByte);
  result.set(source.subarray(endByte), startByte + inserted.length);
  return result;
}
