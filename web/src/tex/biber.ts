import { EngineHost, WORK, type FileState } from './engineHost.ts';
import { sameBytes, type ProjectFiles } from './projectFiles.ts';
import type { TexTree } from './texTree.ts';

/** Messages of one run that are shown. */
const MAX_MESSAGES = 20;

/** Memory of a Biber that has loaded all of its modules, from which later runs start. */
interface Loaded {
  memory: Uint8Array;
  stack: number;
}

interface BiberRun {
  /** The files that it read. */
  files: Map<string, Uint8Array | null>;
  bibliography: Uint8Array | null;
  warnings: string[];
}

const loadedOf = new WeakMap<WebAssembly.Module, Loaded>();

/** Makes the bibliography of a document with `biblatex`; see `tools/biber-wasm`. */
export class Biber {
  /** Gives the program, or `null` if the server does not have it. */
  readonly #program: () => WebAssembly.Module | null;
  readonly #tree: TexTree;
  readonly #work: ProjectFiles;
  readonly #jobName: string;
  readonly #output: string;
  /** The `.bbl` file that the project came with. */
  readonly #supplied: Uint8Array | null;
  #run: BiberRun | null = null;

  constructor(
    program: () => WebAssembly.Module | null,
    tree: TexTree,
    work: ProjectFiles,
    jobName: string,
  ) {
    this.#program = program;
    this.#tree = tree;
    this.#work = work;
    this.#jobName = jobName;
    this.#output = `${WORK}/${jobName}.bbl`;
    this.#supplied = work.get(this.#output) ?? null;
  }

  /** Runs Biber if the pass wrote other citations for it, and returns its problems. */
  update(pass: FileState): string[] {
    if (!pass.outputs.has(`${WORK}/${this.#jobName}.bcf`)) {
      this.#run = null;
      return [];
    }
    let run = this.#run;
    if (!run || ![...run.files].every(([path, then]) => (this.#work.get(path) ?? null) === then)) {
      run = this.#start();
    }
    this.#run = run;
    // Papers from arXiv often come with the finished `.bbl` file only, which counts again if there
    // is no new one.
    const bibliography = run.bibliography ?? this.#supplied;
    const previous = this.#work.get(this.#output);
    if (!bibliography) {
      this.#work.delete(this.#output);
    } else if (!previous || !sameBytes(previous, bibliography)) {
      // An unchanged file keeps its identity, by which a pass is compared with the files it read.
      this.#work.set(this.#output, bibliography);
    }
    return run.warnings;
  }

  #start(): BiberRun {
    let module: WebAssembly.Module | null;
    try {
      module = this.#program();
    } catch (reason) {
      return { files: new Map(), bibliography: null, warnings: [`Biber: ${String(reason)}`] };
    }
    if (!module) {
      const name = `${this.#jobName}.bbl`;
      const warning = `\`${name}' cannot be made, because the TeX files are without Biber`;
      return { files: new Map(), bibliography: null, warnings: this.#supplied ? [] : [warning] };
    }
    const program = module;
    const engine = new EngineHost(program, ['biber', `${this.#jobName}.bcf`], this.#tree, this.#work, {
      safePoint: () => {
        const memory = new Uint8Array(engine.memory.buffer).slice();
        loadedOf.set(program, { memory, stack: engine.call('hlx_stack')! });
      },
    });
    let status: number | undefined;
    try {
      const loaded = loadedOf.get(program);
      if (loaded) {
        const missing = loaded.memory.length - engine.memory.buffer.byteLength;
        engine.memory.grow(Math.max(0, missing) >> 16);
        new Uint8Array(engine.memory.buffer).set(loaded.memory);
        engine.call('hlx_restore_stack', loaded.stack);
        status = engine.call('hlx_resume');
      } else {
        status = engine.call('_start');
      }
    } catch (reason) {
      engine.terminal += `\n${String(reason)}`;
    }
    const { reads, outputs } = engine.files;
    const files = [...reads].filter(([path]) => !outputs.has(path));
    const bytes = engine.output(this.#output);
    const bibliography = status === 0 && bytes.length > 0 ? bytes.slice() : null;
    return {
      files: new Map(files.map(([path, { contents }]) => [path, contents])),
      bibliography,
      warnings: biberWarnings(engine.terminal, bibliography !== null),
    };
  }
}

/**
 * Returns what Biber said about problems. Without a bibliography, the last thing that it said is
 * the reason, if there is no other.
 */
export function biberWarnings(terminal: string, hasOutput: boolean): string[] {
  const found = terminal.matchAll(/^(?:ERROR|WARN) - (.*?)\.*$/gm);
  // It reads a copy of the database, whose name says nothing.
  const texts = [...found].map(([, text]) => text!.replace(/^.*?\.utf8, /, 'in a database, '));
  const messages = [...new Set(texts.map((text) => `Biber: ${text}`))];
  const more = messages.length - MAX_MESSAGES;
  if (more > 0) {
    messages.splice(MAX_MESSAGES, more, `Biber: ${more} more messages`);
  }
  if (messages.length === 0 && !hasOutput) {
    const said = terminal.trimEnd().split('\n').pop()!.replace(/\.+$/, '');
    messages.push(`Biber made no bibliography: ${said || 'it gave no reason'}`);
  }
  return messages;
}
