import { Biber } from './biber.ts';
import { lacksSources } from './bibliography.ts';
import {
  addCheckpoint,
  noPages,
  PAGE,
  savePages,
  writePages,
  type Checkpoint,
} from './checkpoints.ts';
import {
  EngineHost,
  WORK,
  type CommandRunner,
  type FileState,
  type ReadRecord,
} from './engineHost.ts';
import { originalOf, ProjectFiles, sameBytes, type ConvertedFigure } from './projectFiles.ts';
import { Indexes, type IndexPlanner } from './indexes.ts';
import { Pygments, type PygmentsHelper, type PygmentsProgram } from './pygments.ts';
import { engineOf, type TexFormat } from './texFormat.ts';
import type { TexTree } from './texTree.ts';

/** Bits of the `events` argument of the engine's safe points; see `host.c`. */
const EVENT_LINE = 1;
const EVENT_PAGE = 2;
/** LuaTeX finished a page in the middle of a command, where it can neither pause nor be copied. */
const EVENT_PAGE_ONLY = 4;

/** Typesetting time between two automatic checkpoints. */
const CHECKPOINT_INTERVAL_MS = 100;
/** Room for the engine to grow after the first checkpoint, before the copy of its memory. */
const HEAP_HEADROOM = 96 * 1024 * 1024;
/** Passes after which cross-references that keep changing are left as they are. */
const MAX_PASSES = 5;
/** Time after which a pass without any safe point is given up. */
const STUCK_MS = 30_000;

/** Space for what an engine says about a page, at first and at most. */
const FIRST_INFO_SPACE = 64 * 1024;
const MAX_INFO_SPACE = 16 * 1024 * 1024;

/** Tells an engine to write its PDF file so that each page can be read at once. */
const PAGES_VARIABLE = 'HLX_PAGES=1';
/** Search path for each format of pdfTeX. Some files for plain TeX have namesakes for LaTeX. */
const LATEX_INPUTS = 'TEXINPUTS=.;!!/texmf/tex/{latex,generic,plain,}//';
const PLAIN_INPUTS = 'TEXINPUTS=.;!!/texmf/tex/{plain,amstex,generic,latex,}//';
/** The same for LuaHBTeX, whose libraries want to know the last two. */
const LUATEX_VARIABLES = [
  PAGES_VARIABLE,
  'TEXMFCNF=/texmf/web2c/luatex',
  'PATH=/bin',
  'HOME=/work',
];

/**
 * Where LuaTeX keeps what it has prepared of fonts. `luamplib` compares the times of its files, which
 * do not tell here whether a file of the project is newer.
 */
const KEPT_CACHES = /^\/texmf\/luatex-cache\/(generic\/fonts|luatexja)\//;

/** Programs for one format. */
export interface TexModules {
  /** pdfTeX, LuaHBTeX or XeTeX. */
  tex: WebAssembly.Module;
  bibtex: WebAssembly.Module;
  /** `null` if the server does not have it. */
  makeindex: WebAssembly.Module | null;
  /** Gives Biber, which is downloaded when a document needs it. The same applies to it. */
  biber: () => WebAssembly.Module | null;
  /** The same for Pygments. */
  pygments: () => PygmentsProgram | null;
}

/** What the page's own engine does for TeX. */
export type TexHelper = IndexPlanner & CommandRunner & PygmentsHelper;

/** Page that TeX finished, as the bytes that it added to its output files. */
export interface ShippedPage {
  /** PDF, or DVI for dvips, or XDV of XeTeX. */
  output: Uint8Array;
  /** What `hlx_page_info` says about a page in PDF; see `tools/pdftex-wasm`. */
  info: string | null;
  synctex: Uint8Array;
}

/** What a pass leaves behind. */
export interface FinishedPass {
  log: string;
  /** What the PDF has after the last page. */
  end: Uint8Array | null;
  /** Files of the project that TeX has read. */
  reads: ReadonlyMap<string, ReadRecord>;
  files: ProjectFiles;
}

export interface TexSink {
  /** Drops all pages from `count` on, because they are about to be typeset again. */
  rewind(count: number): void;
  /** Notes that `rewind` may return to the current page count. */
  checkpoint(): void;
  /** Receives the next page. */
  page(page: ShippedPage): void;
  /** Reports the end of a pass. */
  finished(pass: FinishedPass): void;
}

export type StepResult =
  /** There is more to do. */
  | 'running'
  /** The document is complete and its cross-references are settled. */
  | 'done';

/** Why a checkpoint is useful. */
type Place =
  /** Everything that depends on the `.aux` file starts here. */
  | 'start'
  /** The next line has the last edit, and more are likely there. */
  | 'edit'
  /** Some time after the last one. */
  | 'later';

/** Thrown at a safe point to leave the engine, which continues there later. */
const PAUSE = Symbol('pause');
const STUCK = Symbol('stuck');

/**
 * Typesets one document with pdfTeX, LuaHBTeX or XeTeX and, after edits, repeats only what follows
 * the edited line.
 *
 * The engine runs in slices, so that its worker stays responsive. During a pass, copies of its
 * memory are taken; after an edit, the last copy from before the edited line is put back.
 */
export class TexSession {
  readonly #modules: TexModules;
  readonly #tree: TexTree;
  readonly #format: TexFormat;
  readonly #sink: TexSink;
  readonly #work: ProjectFiles;
  readonly #mainPath: string;
  #main: Uint8Array;
  #engine: EngineHost | null = null;
  /** `start` begins a pass from nothing, `resume` continues at the current memory. */
  #state: 'start' | 'resume' | 'idle' = 'start';
  #stack = 0;
  /** Where the full copy of the engine's memory is kept, or 0. */
  #copyAddress = 0;
  #checkpoints: Checkpoint[] = [];
  #checkpointing = true;
  #shipped = 0;
  #outputEnd = 0;
  #synctexEnd = 0;
  #passes = 0;
  #pageGoal = Infinity;
  /** Byte offset of the last edit, where more edits are likely. */
  #editOffset = -1;
  #deadline = 0;
  #passStart = 0;
  #lastCheckpoint = 0;
  #bibliographyInput = '';
  /** Whether the project came with a `.bbl` file. */
  readonly #hasBibliography: boolean;
  readonly #indexes: Indexes;
  readonly #biber: Biber;
  readonly #pygments: Pygments;
  readonly #helper: TexHelper;

  /** Paths of `files` are relative to the project directory, as is `mainPath`. */
  constructor(
    modules: TexModules,
    tree: TexTree,
    format: TexFormat,
    sink: TexSink,
    mainPath: string,
    files: Map<string, Uint8Array>,
    convertFigure: (source: Uint8Array) => ConvertedFigure,
    helper: TexHelper,
  ) {
    this.#helper = helper;
    this.#modules = modules;
    this.#tree = tree;
    this.#format = format;
    this.#sink = sink;
    this.#mainPath = `${WORK}/${mainPath}`;
    this.#work = new ProjectFiles(
      [...files].map(([path, bytes]) => [`${WORK}/${path}`, bytes]),
      convertFigure,
    );
    this.#main = this.#work.get(this.#mainPath) ?? new Uint8Array();
    this.#hasBibliography = this.#work.has(this.#outputPath('bbl'));
    this.#indexes = new Indexes(modules.makeindex, tree, this.#work, helper);
    this.#pygments = new Pygments(modules.pygments, tree, this.#work, helper);
    this.#biber = new Biber(modules.biber, tree, this.#work, this.#jobName);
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
    if (this.#state === 'start') {
      // Whoever waits for a page now waits for its new state.
      this.#shipped = 0;
    }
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
      const reads = this.#engine?.files.reads ?? new Map<string, ReadRecord>();
      this.#discard();
      this.#state = 'idle';
      const message =
        reason === STUCK ? 'the document seems to contain an endless loop' : String(reason);
      this.#sink.finished({
        log: `${log}\n! TeX stopped: ${message}.\n`,
        end: null,
        reads,
        files: this.#work,
      });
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
    const { program, variables } = this.#program();
    this.#engine = new EngineHost(
      this.#modules.tex,
      [
        ...program,
        `-fmt=${this.#format}`,
        '-interaction=nonstopmode',
        '-synctex=-1',
        `-jobname=${this.#jobName}`,
        name,
      ],
      this.#tree,
      this.#work,
      {
        commands: this.#helper,
        safePoint: (events) => this.#safePoint(events),
        tick: () => {
          if (performance.now() - this.#passStart > STUCK_MS) {
            throw STUCK;
          }
        },
      },
      variables,
    );
    this.#shipped = this.#outputEnd = this.#synctexEnd = 0;
    this.#sink.rewind(0);
    return this.#engine.call('_start');
  }

  /** The engine as it is called, and environment variables for it. */
  #program(): { program: string[]; variables: string[] } {
    // LaTeX only looks for converted figures if it could convert them itself, and `minted` wants to
    // give commands, too. The host answers them without any program.
    const shell = '-shell-escape';
    switch (this.#format) {
      case 'pdftex-plain':
        return {
          program: ['/texmf/bin/pdftex', '-progname=pdftex', shell],
          variables: [PAGES_VARIABLE, PLAIN_INPUTS],
        };
      case 'pdftex-pdflatex':
        return {
          program: ['/texmf/bin/pdftex', '-progname=pdflatex', shell],
          variables: [PAGES_VARIABLE, LATEX_INPUTS],
        };
      case 'pdftex-latex':
        return {
          program: ['/texmf/bin/pdftex', '-progname=latex', shell],
          variables: [PAGES_VARIABLE, LATEX_INPUTS],
        };
      case 'luahbtex-lualatex':
        return {
          // Without the last option, it would load its library for network connections.
          program: ['/texmf/bin/luahbtex', '-progname=lualatex', shell, '--nosocket'],
          variables: LUATEX_VARIABLES,
        };
      case 'pdflatex':
      case 'xelatex':
        return {
          program: ['/texmf/bin/xetex', '-progname=xelatex', '-no-pdf', shell],
          variables: [],
        };
    }
  }

  #safePoint(events: number): void {
    const engine = this.#engine!;
    const now = performance.now();
    if (events === EVENT_PAGE_ONLY) {
      this.#passStart = now;
      this.#ship();
      return;
    }
    this.#stack ||= engine.call('hlx_stack')!;
    this.#passStart = now;
    if (events & EVENT_PAGE) {
      this.#ship();
    }
    const place =
      events !== 0 && this.#checkpointing ? this.#checkpointPlace(events, now) : null;
    if (place) {
      this.#takeCheckpoint(place);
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

  /** A file of the project or from TeX, by its path in the project. */
  outputFile(path: string): Uint8Array | null {
    return this.#work.get(`${WORK}/${path}`) ?? null;
  }

  #outputPath(extension: string): string {
    return `${WORK}/${this.#jobName}.${extension}`;
  }

  /** Whether the engine writes PDF, and not DVI or XDV. */
  get #isPdf(): boolean {
    return engineOf(this.#format) !== 'xetex' && this.#format !== 'pdftex-latex';
  }

  /** Path of the file with the pages. */
  get #pagesPath(): string {
    if (this.#isPdf) {
      return this.#outputPath('pdf');
    }
    return this.#outputPath(this.#format === 'pdftex-latex' ? 'dvi' : 'xdv');
  }

  /** Returns the output since the last page, including what TeX has not written yet. */
  #newOutput(): Uint8Array {
    const engine = this.#engine!;
    engine.call('hlx_flush');
    const written = engine.output(this.#pagesPath);
    const list = this.#freeSpace();
    this.#reserve(list + 16);
    engine.call('hlx_pending_dvi', list);
    const [first, firstLength, second, secondLength] = new Uint32Array(
      engine.memory.buffer,
      list,
      4,
    ) as unknown as [number, number, number, number];
    const length = written.length + firstLength + secondLength;
    const bytes = new Uint8Array(length - this.#outputEnd);
    // Some of the pending bytes may belong to earlier pages.
    let skipped = this.#outputEnd;
    let end = 0;
    for (const part of [
      written,
      new Uint8Array(engine.memory.buffer, first, firstLength),
      new Uint8Array(engine.memory.buffer, second, secondLength),
    ]) {
      const fresh = part.subarray(skipped);
      skipped -= Math.min(skipped, part.length);
      bytes.set(fresh, end);
      end += fresh.length;
    }
    return bytes;
  }

  /** Address of unused memory: behind the copy, since the space between it and the heap may be small. */
  #freeSpace(): number {
    return this.#findCopy() * 2 || this.#engine!.call('hlx_heap_end')!;
  }

  /** Returns what the engine says about the page that it just finished. */
  #pageInfo(): string {
    const engine = this.#engine!;
    const address = this.#freeSpace();
    for (let capacity = FIRST_INFO_SPACE; ; ) {
      const end = address + capacity;
      if (capacity > MAX_INFO_SPACE) {
        throw new Error('the description of a page is too long');
      }
      if (!this.#reserve(end)) {
        throw new Error('there is no memory left to describe a page');
      }
      const length = engine.call('hlx_page_info', address, capacity)!;
      if (length < capacity) {
        return new TextDecoder().decode(new Uint8Array(engine.memory.buffer, address, length));
      }
      capacity = length + 1;
    }
  }

  #ship(): void {
    const output = this.#newOutput();
    const info = this.#isPdf ? this.#pageInfo() : null;
    // SyncTeX renames its file at the end of the document.
    const synctex = this.#engine!.output(this.#outputPath('synctex(busy)'));
    this.#sink.page({
      output,
      info,
      synctex: synctex.slice(this.#synctexEnd),
    });
    this.#outputEnd += output.length;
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
    let hasNewFigures = false;
    for (const [path, { file, isByCommand }] of engine.files.outputs) {
      if (isByCommand || /\.(log|xdv|dvi|synctex(\(busy\))?)$/.test(path) || path === this.#pagesPath) {
        continue;
      }
      // The next pass reads the fonts that LuaTeX prepared, too.
      if (!path.startsWith(`${WORK}/`) && (!KEPT_CACHES.test(path) || this.#tree.stat(path))) {
        continue;
      }
      const previous = this.#work.get(path);
      const bytes = file.view();
      // Unchanged files keep their identity, by which `#isCurrent` compares them.
      if (!previous || !sameBytes(previous, bytes)) {
        this.#work.set(path, bytes.slice());
        // The pages that show it are drawn already. Specials for dvips also name headers and plots.
        const isForDvips = this.#format === 'pdftex-latex' && !engine.files.reads.has(path);
        hasNewFigures ||= isForDvips || /\.e?ps$/i.test(path);
      }
    }
    const otherWarnings = this.#pygments.update(engine.files, engine.requests);
    otherWarnings.push(...this.#biber.update(engine.files));
    this.#runBibtex(engine.files.outputs.has(this.#outputPath('bcf')));
    let log = this.#log();
    const warnings = this.#indexes.sort(this.#jobName, log, engine.files);
    warnings.push(...otherWarnings);
    for (const warning of warnings) {
      log += `\nLaTeX Warning: ${warning}.\n\n`;
    }
    let end: Uint8Array | null = null;
    if (this.#isPdf) {
      end = engine.output(this.#pagesPath).slice(this.#outputEnd);
      for (const path of engine.files.reads.keys()) {
        for (const warning of this.#work.warnings(path)) {
          const name = (originalOf(path) ?? path).slice(WORK.length + 1);
          log += `\nLaTeX Warning: Figure \`${name}': ${warning}.\n\n`;
        }
      }
    }
    this.#sink.finished({ log, end, reads: engine.files.reads, files: this.#work });
    // Another pass is due if a file that this one read has changed, such as the `.aux` file.
    const isCurrent = !hasNewFigures && this.#isCurrent(engine.files);
    if (this.#passes < MAX_PASSES && !isCurrent) {
      this.#rewind(() => true);
      return 'running';
    }
    this.#state = 'idle';
    return 'done';
  }

  #runBibtex(hasBiber: boolean): void {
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
      if (this.#bibliographyInput && !hasBiber) {
        this.#work.setOutput(this.#outputPath('bbl'), null);
      }
      this.#bibliographyInput = '';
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
    const log = new TextDecoder().decode(engine.output(this.#outputPath('blg')));
    const bibliography = engine.output(this.#outputPath('bbl'));
    const isUsable = bibliography.length > 0 && !(this.#hasBibliography && lacksSources(log));
    this.#work.setOutput(this.#outputPath('bbl'), isUsable ? bibliography.slice() : null);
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

  #checkpointPlace(events: number, now: number): Place | null {
    const engine = this.#engine!;
    if (!(events & EVENT_LINE) && now - this.#lastCheckpoint < CHECKPOINT_INTERVAL_MS) {
      return null;
    }
    engine.call('hlx_positions');
    const position = engine.files.reads.get(this.#mainPath)?.end ?? 0;
    const next = this.#line(position);
    // Everything that depends on the `.aux` file starts here.
    if (/^\s*\\begin\s*\{document\}/.test(next.text)) {
      return 'start';
    }
    if (this.#checkpoints.length === 0) {
      // Plain TeX has no such line, so its first checkpoint is as early as possible.
      return this.#format === 'pdftex-plain' ? 'start' : null;
    }
    // More edits of the same line are likely.
    if (position <= this.#editOffset && this.#editOffset < next.end) {
      return 'edit';
    }
    return now - this.#lastCheckpoint >= CHECKPOINT_INTERVAL_MS ? 'later' : null;
  }

  #line(start: number): { text: string; end: number } {
    const newline = this.#main.indexOf(NEWLINE, start);
    const end = newline < 0 ? this.#main.length + 1 : newline + 1;
    return { text: new TextDecoder().decode(this.#main.subarray(start, Math.min(end, start + 80))), end };
  }

  #takeCheckpoint(place: Place): void {
    const engine = this.#engine!;
    engine.call('hlx_flush');
    const heapEnd = alignPage(engine.call('hlx_heap_end')!);
    let saved = { pages: noPages(), replaced: noPages() };
    let ranges: Uint32Array;
    this.#findCopy();
    if (!this.#checkpointing) {
      return;
    }
    if (!this.#copyAddress) {
      const address = heapEnd + HEAP_HEADROOM;
      if (!this.#reserve(address * 2 + LIST_SPACE)) {
        this.#checkpointing = false;
        return;
      }
      engine.call('hlx_keep_copy', address);
      this.#copyAddress = address;
      ranges = this.#list('hlx_used_ranges', 2, heapEnd);
      const memory = new Uint8Array(engine.memory.buffer);
      for (let i = 0; i < ranges.length; i += 2) {
        memory.copyWithin(address + ranges[i]!, ranges[i]!, ranges[i + 1]!);
      }
    } else {
      ranges = this.#list('hlx_used_ranges', 2, heapEnd);
      // The ranges are still in the space for lists.
      const changed = this.#list(
        'hlx_changed_pages',
        1,
        this.#copyAddress * 2,
        ranges.length / 2,
      );
      saved = savePages(new Uint8Array(engine.memory.buffer), this.#copyAddress, changed);
    }
    addCheckpoint(this.#checkpoints, {
      ranges,
      ...saved,
      isAtEdit: place === 'edit',
      files: engine.saveFiles(),
      shipped: this.#shipped,
      outputEnd: this.#outputEnd,
      synctexEnd: this.#synctexEnd,
    });
    this.#sink.checkpoint();
    this.#lastCheckpoint = performance.now();
  }

  /**
   * Returns where the copy of the memory is, or 0. LuaHBTeX moves it when its heap gets there, and
   * gives it up if there is no room, with which all checkpoints are lost.
   */
  #findCopy(): number {
    const engine = this.#engine!;
    if (this.#copyAddress && 'hlx_copy_address' in engine.instance.exports) {
      this.#copyAddress = engine.call('hlx_copy_address')! >>> 0;
      if (!this.#copyAddress) {
        this.#checkpoints = [];
        this.#checkpointing = false;
      }
    }
    return this.#copyAddress;
  }

  /** Calls an export that lists `size` numbers for each item. */
  #list(name: string, size: number, ...args: number[]): Uint32Array<ArrayBuffer> {
    const engine = this.#engine!;
    // Behind the ranges, if those are an argument.
    const address = this.#copyAddress * 2 + (args.length > 1 ? 1024 : 0);
    const count = engine.call(name, ...args, address)!;
    return new Uint32Array(engine.memory.buffer, address, count * size).slice();
  }

  /** Goes back to the last checkpoint that is `usable` and up to date, or to the start. */
  #rewind(usable: (state: FileState) => boolean): void {
    const isValid = ({ files }: Checkpoint): boolean => usable(files) && this.#isCurrent(files);
    const engine = this.#engine;
    if (engine) {
      this.#findCopy();
    }
    const dropped: Checkpoint[] = [];
    while (this.#checkpoints.length > 0 && !isValid(this.#checkpoints.at(-1)!)) {
      dropped.push(this.#checkpoints.pop()!);
    }
    const checkpoint = this.#checkpoints.at(-1);
    if (!checkpoint || !engine || !this.#copyAddress) {
      this.#discard();
      this.#state = 'start';
      return;
    }
    const memory = new Uint8Array(engine.memory.buffer);
    for (const { replaced } of dropped) {
      writePages(memory, replaced, this.#copyAddress);
    }
    const restore = (start: number, end: number): void => {
      memory.copyWithin(start, this.#copyAddress + start, this.#copyAddress + end);
    };
    const written = this.#list('hlx_written_pages', 1);
    for (let i = 0; i < checkpoint.ranges.length; i += 2) {
      restore(checkpoint.ranges[i]!, checkpoint.ranges[i + 1]!);
    }
    written.forEach((page) => restore(page, page + PAGE));
    writePages(memory, checkpoint.pages, 0);
    if ('hlx_copy_moved' in engine.instance.exports) {
      // The memory may be from before the engine moved the copy.
      engine.call('hlx_copy_moved', this.#copyAddress);
    }
    engine.restoreFiles(checkpoint.files);
    this.#shipped = checkpoint.shipped;
    this.#outputEnd = checkpoint.outputEnd;
    this.#synctexEnd = checkpoint.synctexEnd;
    this.#lastCheckpoint = this.#passStart = performance.now();
    this.#state = 'resume';
    this.#sink.rewind(this.#shipped);
  }

  #discard(): void {
    this.#engine = null;
    this.#checkpoints = [];
    this.#checkpointing = true;
    this.#copyAddress = 0;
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

/** Space for lists of ranges and pages, after the copy of the memory. */
const LIST_SPACE = 4 * 1024 * 1024;
const NEWLINE = 10;

function alignPage(address: number): number {
  return Math.ceil(address / PAGE) * PAGE;
}
