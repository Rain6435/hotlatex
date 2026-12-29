import type { Utf8EditDelta, VirtualAsset } from '../types/protocol.ts';
import { WORK } from './engineHost.ts';
import type { IndexPlanner } from './indexes.ts';
import type { TexInstallation } from './loadTex.ts';
import type { ConvertedFigure } from './projectFiles.ts';
import {
  asksForLualatex,
  asksForHypertex,
  asksForXelatex,
  BEGIN_DOCUMENT,
  hasFiguresForPdf,
  hasOtherOutput,
  isForDvips,
  PDF_OUTPUT,
  PDF_OUTPUT_RANGE,
  preambleOf,
  rejectsFigures,
  setupLines,
  texFormatOf,
  type TexFormat,
} from './texFormat.ts';
import {
  TexSession,
  type FinishedPass,
  type StepResult,
  type TexModules,
  type TexSink,
} from './texSession.ts';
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
export interface PageReceiver extends IndexPlanner {
  tex_page(xdv: Uint8Array, synctex: Uint8Array): void;
  tex_pdf_page(pdf: Uint8Array, info: string, synctex: Uint8Array): void;
  tex_pdf_end(pdf: Uint8Array): void;
  tex_checkpoint(): void;
  tex_rewind(pageCount: number): void;
  tex_finished(log: string): void;
  convert_figure(source: Uint8Array): ConvertedFigure;
}

/** What to use in place of formats that the server does not have. */
const STAND_INS: Partial<Record<TexFormat, TexFormat>> = {
  // LaTeX then says what is wrong.
  'pdftex-plain': 'pdftex-pdflatex',
  'pdftex-pdflatex': 'pdflatex',
  'pdftex-latex': 'pdftex-pdflatex',
  // This can do most of what documents want from LuaLaTeX.
  'luahbtex-lualatex': 'xelatex',
};

/** Document that pdfTeX, LuaHBTeX or XeTeX typesets for a `WasmHotLatexEngine`. */
export class TexDocument {
  readonly #installation: TexInstallation;
  readonly #receiver: PageReceiver;
  readonly #rootPath: string;
  readonly #files: Map<string, Uint8Array>;
  #format: TexFormat;
  /** Missing until the engine for the format is there. */
  #session: TexSession | null = null;
  /** The format that a run with another one asked for, and the setup of the document then. */
  #asked: { format: TexFormat; setup: string } | null = null;
  readonly #missing = new Set<TexFormat>();
  readonly #figures = new WeakMap<Uint8Array, ConvertedFigure>();
  #source: Uint8Array;
  /** The part of the source that can load packages. */
  #preamble = '';
  #preambleEnd = 0;
  /** The format that the source asks for. */
  #sourceFormat: TexFormat = 'pdftex-pdflatex';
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
  }

  get format(): TexFormat {
    return this.#format;
  }

  /** A file that TeX wrote, such as a figure in the source, by its path in the project. */
  outputFile(path: string): Uint8Array | null {
    return this.#session?.outputFile(path) ?? null;
  }

  /** Typesets until there is something to show. */
  async open(): Promise<void> {
    await this.#prepare();
    while (this.#pageCount === 0 && this.#step(1) !== 'done') {
      await this.#prepare();
    }
    if (this.#pageCount === 0) {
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
    // Edits in the text do not count, as each would cost a run of an engine that cannot be used.
    if (this.#asked && this.#asked.setup !== this.#setup()) {
      this.#asked = null;
    }
    if (!this.#changeFormat()) {
      this.#session?.edit(withoutPdfOutput(this.#source), start);
    }
    await this.#prepare();
    const deadline = performance.now() + VIEWPORT_MS;
    while (
      this.#pageCount <= lastPage &&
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

  get #pageCount(): number {
    return this.#session?.pageCount ?? 0;
  }

  #newSession(modules: TexModules): TexSession {
    const receiver = this.#receiver;
    const files = new Map(this.#files).set(this.#rootPath, withoutPdfOutput(this.#source));
    const sink: TexSink = {
      rewind: (count) => receiver.tex_rewind(count),
      checkpoint: () => receiver.tex_checkpoint(),
      page: ({ output, info, synctex }) => {
        if (info === null) {
          receiver.tex_page(output, synctex);
        } else {
          receiver.tex_pdf_page(output, info, synctex);
        }
      },
      finished: (pass) => this.#finishPass(pass),
    };
    return new TexSession(
      modules,
      this.#installation.tree,
      this.#format,
      sink,
      this.#rootPath,
      files,
      (source) => this.#convertFigure(source),
      receiver,
    );
  }

  #finishPass({ log, end, reads, files }: FinishedPass): void {
    this.#log = log;
    const format = this.#formatAskedBy(log, reads, files);
    if (format) {
      this.#asked = { format, setup: this.#setup() };
    } else {
      if (end) {
        this.#receiver.tex_pdf_end(end);
      }
      this.#receiver.tex_finished(log);
    }
  }

  /** The other format that the document needs, going by a run with the current one. */
  #formatAskedBy(
    log: string,
    reads: FinishedPass['reads'],
    files: FinishedPass['files'],
  ): TexFormat | null {
    if (this.#format === 'luahbtex-lualatex') {
      return null;
    }
    if (!this.#missing.has('luahbtex-lualatex') && asksForLualatex(log)) {
      return 'luahbtex-lualatex';
    }
    if (this.#format !== 'xelatex' && asksForXelatex(log)) {
      return 'xelatex';
    }
    const hasOther = !this.#asked && hasOtherOutput(log, this.#format);
    // XeTeX draws figures for both.
    const isForBoth = hasFiguresForPdf(reads, files);
    if (this.#format === 'pdftex-latex') {
      return isForBoth || rejectsFigures(log) ? 'pdflatex' : hasOther ? 'pdftex-pdflatex' : null;
    }
    if (this.#format !== 'pdftex-pdflatex' || !isForDvips(log, reads, files)) {
      return hasOther && !this.#missing.has('pdftex-latex') ? 'pdftex-latex' : null;
    }
    return isForBoth || asksForHypertex(log) || this.#missing.has('pdftex-latex') ? 'pdflatex' : 'pdftex-latex';
  }

  /** Remembers the results, as each run asks for all figures again. */
  #convertFigure(source: Uint8Array): ConvertedFigure {
    let figure = this.#figures.get(source);
    if (!figure) {
      figure = this.#receiver.convert_figure(source);
      this.#figures.set(source, figure);
    }
    return figure;
  }

  #step(pages: number, milliseconds = SLICE_MS): StepResult {
    const result = this.#session?.step(milliseconds, pages) ?? 'running';
    return this.#changeFormat() ? 'running' : result;
  }

  /** Lets the document start again if it needs another format than now, and says so. */
  #changeFormat(): boolean {
    const format = this.#wantedFormat();
    if (format === this.#format) {
      return false;
    }
    this.#format = format;
    this.#session = null;
    return true;
  }

  #wantedFormat(): TexFormat {
    let format = this.#asked?.format ?? this.#sourceFormat;
    while (this.#missing.has(format)) {
      format = STAND_INS[format] ?? 'pdflatex';
    }
    return format;
  }

  #setup(): string {
    return setupLines(new TextDecoder().decode(this.#source));
  }

  #readPreamble(): void {
    const source = new TextDecoder().decode(this.#source);
    this.#preamble = preambleOf(source);
    this.#sourceFormat = texFormatOf(source);
    const lastLine = this.#preamble.slice(this.#preamble.lastIndexOf('\n') + 1);
    // In a comment, or in plain TeX, `\begin{document}` ends nothing.
    const isEnded =
      lastLine.endsWith(BEGIN_DOCUMENT) &&
      !lastLine.includes('%') &&
      this.#sourceFormat !== 'pdftex-plain';
    this.#preambleEnd = isEnded ? new TextEncoder().encode(this.#preamble).length : Infinity;
  }

  /** Downloads what the next step needs. */
  async #prepare(): Promise<void> {
    const prefetching = this.#prefetch();
    let modules = await this.#installation.load(this.#format);
    while (!modules) {
      this.#missing.add(this.#format);
      if (this.#asked?.format === this.#format) {
        this.#asked = null;
      }
      this.#changeFormat();
      modules = await this.#installation.load(this.#format);
    }
    await prefetching;
    this.#session ??= this.#newSession(modules);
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
  document: Pick<TexDocument, 'outputFile'> | null = null,
): Uint8Array | null {
  if (`/${path}`.startsWith(`${TREE_ROOT}/`)) {
    return tree.read(`/${path}`);
  }
  if (`/${path}`.startsWith(`${WORK}/`)) {
    const name = path.slice(WORK.length);
    const asset = assets.find((asset) => asset.path === name);
    return asset?.bytes ?? document?.outputFile(name) ?? null;
  }
  // Specials name files as the source does.
  const output = document?.outputFile(path);
  if (output) {
    return output;
  }
  return path.includes('/') ? null : tree.readByName(path);
}

/**
 * Blanks out `\pdfoutput=1`, which arXiv asks for. XeTeX has no such command, and packages would
 * take one for a sign of pdfTeX.
 */
export function withoutPdfOutput(source: Uint8Array): Uint8Array {
  // One character per byte keeps the offsets.
  const text = new TextDecoder('latin1').decode(source.subarray(0, PDF_OUTPUT_RANGE));
  const matches = [...text.matchAll(PDF_OUTPUT)];
  const changed = matches.length ? source.slice() : source;
  for (const { 0: match, index } of matches) {
    changed.fill(0x20, index, index + match.length);
  }
  return changed;
}

function splice(source: Uint8Array, { startByte, endByte, replacement }: Utf8EditDelta): Uint8Array {
  const inserted = new TextEncoder().encode(replacement);
  const result = new Uint8Array(source.length - (endByte - startByte) + inserted.length);
  result.set(source.subarray(0, startByte));
  result.set(inserted, startByte);
  result.set(source.subarray(endByte), startByte + inserted.length);
  return result;
}
