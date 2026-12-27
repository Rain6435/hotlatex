import { EngineHost, WORK, type FileState, type WorkFiles } from './engineHost.ts';
import type { TexTree } from './texTree.ts';

/** Bits of the `events` argument of the engine's safe points; see `host.c`. */
const EVENT_LINE = 1;
const EVENT_PAGE = 2;

/** Typesetting time between two automatic checkpoints. */
const CHECKPOINT_INTERVAL_MS = 200;
const MAX_CHECKPOINTS = 10;
/** Room for the engine to grow after the first checkpoint, before the copy of its memory. */
const HEAP_HEADROOM = 96 * 1024 * 1024;
/** Passes after which cross-references that keep changing are left as they are. */
const MAX_PASSES = 5;
/** Time after which a pass without any safe point is given up. */
const STUCK_MS = 20_000;

/**
 * LaTeX as XeLaTeX or, with 8-bit fonts, as pdfLaTeX has it. XeTeX is the engine of both, so the
 * second one only looks like pdfTeX.
 */
export type TexFormat = 'pdflatex' | 'xelatex';

export interface TexModules {
  xetex: WebAssembly.Module;
  bibtex: WebAssembly.Module;
}

/** Page that TeX finished, as the bytes that it added to its output files. */
export interface ShippedPage {
  xdv: Uint8Array;
  synctex: Uint8Array;
}

export interface TexSink {
  /** Drops all pages from `count` on, because they are about to be typeset again. */
  rewind(count: number): void;
  /** Notes that `rewind` may return to the current page count. */
  checkpoint(): void;
  /** Receives the next page. */
  page(page: ShippedPage): void;
  /** Reports the end of a pass. */
  finished(log: string): void;
}

export type StepResult =
  /** There is more to do. */
  | 'running'
  /** The document is complete and its cross-references are settled. */
  | 'done';

interface Checkpoint {
  /** Pages that differ from the full copy, with their contents. */
  pages: Uint32Array;
  contents: Uint8Array;
  heapEnd: number;
  files: FileState;
  shipped: number;
  xdvEnd: number;
  synctexEnd: number;
}

/** Thrown at a safe point to leave the engine, which continues there later. */
const PAUSE = Symbol('pause');
const STUCK = Symbol('stuck');

/**
 * Typesets one document with XeTeX and, after edits, repeats only what follows the edited line.
 *
 * The engine runs in slices, so that its worker stays responsive. During a pass, copies of its
 * memory are taken; after an edit, the last copy from before the edited line is put back.
 */
export class TexSession {
  readonly #modules: TexModules;
  readonly #tree: TexTree;
  readonly #format: TexFormat;
  readonly #sink: TexSink;
  readonly #work: WorkFiles;
  readonly #mainPath: string;
  #main: Uint8Array;
  #engine: EngineHost | null = null;
  /** `start` begins a pass from nothing, `resume` continues at the current memory. */
  #state: 'start' | 'resume' | 'idle' = 'start';
  #stack = 0;
  #saved: { address: number; length: number } | null = null;
  #checkpoints: Checkpoint[] = [];
  #checkpointing = true;
  #shipped = 0;
  #xdvEnd = 0;
  #synctexEnd = 0;
  #passes = 0;
  #pageGoal = Infinity;
  /** Byte offset of the last edit, where more edits are likely. */
  #editOffset = -1;
  #deadline = 0;
  #passStart = 0;
  #lastCheckpoint = 0;
  #bibliographyInput = '';

  /** Paths of `files` are relative to the project directory, as is `mainPath`. */
  constructor(
    modules: TexModules,
    tree: TexTree,
    format: TexFormat,
    sink: TexSink,
    mainPath: string,
    files: Map<string, Uint8Array>,
  ) {
    this.#modules = modules;
    this.#tree = tree;
    this.#format = format;
    this.#sink = sink;
    this.#mainPath = `${WORK}/${mainPath}`;
    this.#work = new Map([...files].map(([path, bytes]) => [`${WORK}/${path}`, bytes]));
    this.#main = this.#work.get(this.#mainPath) ?? new Uint8Array();
  }

  get pageCount(): number {
    return this.#shipped;
  }

  /** Replaces the main file, whose first change is at byte `offset`. */
  edit(source: Uint8Array, offset: number): void {
    this.#work.set(this.#mainPath, source);
    this.#main = source;
    this.#editOffset = offset;
    this.#passes = 0;
    this.#rewind((state) => {
      const end = state.reads.get(this.#mainPath)?.end ?? 0;
      return end < offset || (end === offset && (end === 0 || source[end - 1] === NEWLINE));
    });
  }

  /** Works for about `milliseconds`, or until `pages` pages are complete. */
  step(milliseconds: number, pages = Infinity): StepResult {
    this.#deadline = performance.now() + milliseconds;
    this.#pageGoal = pages;
    if (this.#state === 'idle') {
      return 'done';
    }
    let status: number | undefined;
    try {
      if (this.#state === 'resume') {
        this.#engine!.call('hlx_restore_stack', this.#stack);
        status = this.#engine!.call('hlx_resume');
      } else {
        status = this.#startPass();
      }
    } catch (reason) {
      if (reason === PAUSE) {
        return 'running';
      }
      // The engine ran out of memory, crashed or is caught in a loop.
      const log = this.#log();
      this.#discard();
      this.#state = 'idle';
      const message =
        reason === STUCK ? 'the document seems to contain an endless loop' : String(reason);
      this.#sink.finished(`${log}\n! TeX stopped: ${message}.\n`);
      return 'done';
    }
    if (status === undefined) {
      throw new Error('the TeX engine returned without exiting');
    }
    return this.#finishPass();
  }

  #startPass(): number | undefined {
    this.#discard();
    this.#state = 'resume';
    this.#passStart = this.#lastCheckpoint = performance.now();
    const name = this.#mainPath.slice(WORK.length + 1);
    this.#engine = new EngineHost(
      this.#modules.xetex,
      [
        '/texmf/bin/xetex',
        `-fmt=${this.#format}`,
        '-progname=xelatex',
        '-interaction=nonstopmode',
        '-synctex=-1',
        '-no-pdf',
        `-jobname=${this.#jobName}`,
        name,
      ],
      this.#tree,
      this.#work,
      {
        safePoint: (events) => this.#safePoint(events),
        tick: () => {
          if (performance.now() - this.#passStart > STUCK_MS) {
            throw STUCK;
          }
        },
      },
    );
    this.#shipped = this.#xdvEnd = this.#synctexEnd = 0;
    this.#sink.rewind(0);
    return this.#engine.call('_start');
  }

  #safePoint(events: number): void {
    const engine = this.#engine!;
    const now = performance.now();
    this.#stack ||= engine.call('hlx_stack')!;
    this.#passStart = now;
    if (events & EVENT_PAGE) {
      this.#ship(this.#xdvBytes());
    }
    if (events !== 0 && this.#checkpointing && this.#wantsCheckpoint(events, now)) {
      this.#takeCheckpoint();
    }
    if (performance.now() >= this.#deadline || this.#shipped >= this.#pageGoal) {
      throw PAUSE;
    }
  }

  // --- Output -------------------------------------------------------------------------------------

  get #jobName(): string {
    const name = this.#mainPath.slice(this.#mainPath.lastIndexOf('/') + 1);
    return name.replace(/\.[^.]*$/, '');
  }

  #outputPath(extension: string): string {
    return `${WORK}/${this.#jobName}.${extension}`;
  }

  /** Returns the XDV output, including the part that TeX has not written yet. */
  #xdvBytes(): Uint8Array {
    const engine = this.#engine!;
    engine.call('hlx_flush');
    const written = engine.output(this.#outputPath('xdv'));
    const list = engine.call('hlx_heap_end')!;
    this.#reserve(list + 16);
    engine.call('hlx_pending_dvi', list);
    const [first, firstLength, second, secondLength] = new Uint32Array(
      engine.memory.buffer,
      list,
      4,
    ) as unknown as [number, number, number, number];
    const bytes = new Uint8Array(written.length + firstLength + secondLength);
    bytes.set(written);
    bytes.set(new Uint8Array(engine.memory.buffer, first, firstLength), written.length);
    bytes.set(
      new Uint8Array(engine.memory.buffer, second, secondLength),
      written.length + firstLength,
    );
    return bytes;
  }

  #ship(xdv: Uint8Array): void {
    // SyncTeX renames its file at the end of the document.
    const synctex = this.#engine!.output(this.#outputPath('synctex(busy)'));
    this.#sink.page({
      xdv: xdv.slice(this.#xdvEnd),
      synctex: synctex.slice(this.#synctexEnd),
    });
    this.#xdvEnd = xdv.length;
    this.#synctexEnd = synctex.length;
    this.#shipped += 1;
  }

  #log(): string {
    try {
      this.#engine?.call('hlx_flush');
    } catch {
      // A crashed engine may not be able to write the rest of its log.
    }
    const log = this.#engine?.output(this.#outputPath('log')) ?? new Uint8Array();
    return new TextDecoder().decode(log);
  }

  #finishPass(): StepResult {
    const engine = this.#engine!;
    this.#passes += 1;
    for (const [path, { file }] of engine.files.outputs) {
      if (/\.(log|xdv|synctex(\(busy\))?)$/.test(path)) {
        continue;
      }
      const previous = this.#work.get(path);
      const bytes = file.view();
      // Unchanged files keep their identity, by which `#isCurrent` compares them.
      if (!previous || !sameBytes(previous, bytes)) {
        this.#work.set(path, bytes.slice());
      }
    }
    this.#runBibtex();
    this.#sink.finished(this.#log());
    // Another pass is due if a file that this one read has changed, such as the `.aux` file.
    if (this.#passes < MAX_PASSES && !this.#isCurrent(engine.files)) {
      this.#rewind(() => true);
      return 'running';
    }
    this.#state = 'idle';
    return 'done';
  }

  #runBibtex(): void {
    const decoder = new TextDecoder('latin1');
    const read = (path: string): string => decoder.decode(this.#work.get(path));
    const commands: string[] = [];
    const visit = (path: string): void => {
      for (const line of read(path).split('\n')) {
        const nested = /^\\@input\{([^}]*)\}/.exec(line);
        if (nested) {
          visit(`${WORK}/${nested[1]}`);
        } else if (/^\\(citation|bibdata|bibstyle)\{/.test(line)) {
          commands.push(line);
        }
      }
    };
    visit(this.#outputPath('aux'));
    if (!commands.some((line) => line.startsWith('\\bibdata'))) {
      return;
    }
    const input = commands.join('\n');
    if (input === this.#bibliographyInput) {
      return;
    }
    this.#bibliographyInput = input;
    const engine = new EngineHost(
      this.#modules.bibtex,
      ['/texmf/bin/bibtex', this.#jobName],
      this.#tree,
      this.#work,
    );
    try {
      engine.call('_start');
    } catch {
      // A crash leaves the bibliography as it was.
      return;
    }
    const bibliography = engine.output(this.#outputPath('bbl'));
    if (bibliography.length > 0) {
      this.#work.set(this.#outputPath('bbl'), bibliography.slice());
    }
  }

  // --- Checkpoints --------------------------------------------------------------------------------

  /** Whether the files that were read in `state` are the same now. The main file is not checked. */
  #isCurrent(state: FileState): boolean {
    for (const [path, { contents }] of state.reads) {
      if (path !== this.#mainPath && (this.#work.get(path) ?? null) !== contents) {
        return false;
      }
    }
    return true;
  }

  #wantsCheckpoint(events: number, now: number): boolean {
    const engine = this.#engine!;
    if (!(events & EVENT_LINE) && now - this.#lastCheckpoint < CHECKPOINT_INTERVAL_MS) {
      return false;
    }
    engine.call('hlx_positions');
    const position = engine.files.reads.get(this.#mainPath)?.end ?? 0;
    const next = this.#line(position);
    // Everything that depends on the `.aux` file starts here.
    if (/^\s*\\begin\s*\{document\}/.test(next.text)) {
      return true;
    }
    if (this.#checkpoints.length === 0) {
      return false;
    }
    // More edits of the same line are likely.
    if (position <= this.#editOffset && this.#editOffset < next.end) {
      return true;
    }
    return now - this.#lastCheckpoint >= CHECKPOINT_INTERVAL_MS;
  }

  #line(start: number): { text: string; end: number } {
    const newline = this.#main.indexOf(NEWLINE, start);
    const end = newline < 0 ? this.#main.length + 1 : newline + 1;
    return { text: new TextDecoder().decode(this.#main.subarray(start, Math.min(end, start + 80))), end };
  }

  #takeCheckpoint(): void {
    const engine = this.#engine!;
    const heapEnd = alignPage(engine.call('hlx_heap_end')!);
    let pages = new Uint32Array();
    let contents = new Uint8Array();
    engine.call('hlx_flush');
    if (!this.#saved) {
      const address = heapEnd + HEAP_HEADROOM;
      engine.call('hlx_limit_heap', address);
      if (!this.#reserve(address * 2)) {
        this.#checkpointing = false;
        return;
      }
      this.#saved = { address, length: heapEnd };
      new Uint8Array(engine.memory.buffer).copyWithin(address, 0, heapEnd);
    } else {
      // The list goes into the unused space after the heap.
      const list = this.#saved.address - HEAP_HEADROOM / 32;
      if (heapEnd > list) {
        return;
      }
      const count = engine.call('hlx_changed_pages', heapEnd, this.#saved.address, list)!;
      pages = new Uint32Array(engine.memory.buffer, list, count).slice();
      const memory = new Uint8Array(engine.memory.buffer);
      contents = new Uint8Array(count * PAGE);
      pages.forEach((page, i) => contents.set(memory.subarray(page, page + PAGE), i * PAGE));
    }
    this.#dropCheckpointForSpace();
    this.#checkpoints.push({
      pages,
      contents,
      heapEnd,
      files: engine.saveFiles(),
      shipped: this.#shipped,
      xdvEnd: this.#xdvEnd,
      synctexEnd: this.#synctexEnd,
    });
    this.#sink.checkpoint();
    this.#lastCheckpoint = performance.now();
  }

  /** Drops the checkpoint that is closest to its predecessor. */
  #dropCheckpointForSpace(): void {
    if (this.#checkpoints.length < MAX_CHECKPOINTS) {
      return;
    }
    let victim = 1;
    let smallest = Infinity;
    for (let i = 1; i < this.#checkpoints.length - 1; i += 1) {
      const gap = this.#checkpoints[i + 1]!.shipped - this.#checkpoints[i - 1]!.shipped;
      if (gap < smallest) {
        smallest = gap;
        victim = i;
      }
    }
    this.#checkpoints.splice(victim, 1);
  }

  /** Goes back to the last checkpoint that is `usable` and up to date, or to the start. */
  #rewind(usable: (state: FileState) => boolean): void {
    const isValid = ({ files }: Checkpoint): boolean => usable(files) && this.#isCurrent(files);
    while (this.#checkpoints.length > 0 && !isValid(this.#checkpoints.at(-1)!)) {
      this.#checkpoints.pop();
    }
    const checkpoint = this.#checkpoints.at(-1);
    const engine = this.#engine;
    if (!checkpoint || !engine || !this.#saved) {
      this.#discard();
      this.#state = 'start';
      return;
    }
    const memory = new Uint8Array(engine.memory.buffer);
    memory.copyWithin(0, this.#saved.address, this.#saved.address + checkpoint.heapEnd);
    checkpoint.pages.forEach((page, i) =>
      memory.set(checkpoint.contents.subarray(i * PAGE, (i + 1) * PAGE), page),
    );
    engine.restoreFiles(checkpoint.files);
    this.#shipped = checkpoint.shipped;
    this.#xdvEnd = checkpoint.xdvEnd;
    this.#synctexEnd = checkpoint.synctexEnd;
    this.#lastCheckpoint = this.#passStart = performance.now();
    this.#state = 'resume';
    this.#sink.rewind(this.#shipped);
  }

  #discard(): void {
    this.#engine = null;
    this.#checkpoints = [];
    this.#saved = null;
    this.#stack = 0;
  }

  /** Grows the memory to at least `end` bytes. */
  #reserve(end: number): boolean {
    const memory = this.#engine!.memory;
    const missing = end - memory.buffer.byteLength;
    try {
      if (missing > 0) {
        memory.grow(Math.ceil(missing / 65536));
      }
      return true;
    } catch {
      return false;
    }
  }
}

const PAGE = 4096;
const NEWLINE = 10;

function alignPage(address: number): number {
  return Math.ceil(address / PAGE) * PAGE;
}

function sameBytes(a: Uint8Array, b: Uint8Array): boolean {
  return a.length === b.length && a.every((byte, i) => byte === b[i]);
}
