import { EngineHost, WORK, type FileState } from './engineHost.ts';
import type { ProjectFiles } from './projectFiles.ts';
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
  /** Whether the same would happen again, unlike after a failed download. */
  isFinal: boolean;
}

/** Time after which a run is given up. */
const LIMIT_MS = 120_000;

const loadedOf = new WeakMap<WebAssembly.Module, Loaded>();

/** Makes the bibliography of a document with `biblatex`; see `tools/biber-wasm`. */
export class Biber {
  /** Gives the program, or `null` if the server does not have it. */
  readonly #program: () => WebAssembly.Module | null;
  readonly #tree: TexTree;
  readonly #work: ProjectFiles;
  readonly #jobName: string;
  readonly #output: string;
  /** Whether the project came with a `.bbl` file. */
  readonly #hasBibliography: boolean;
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
    this.#hasBibliography = work.has(this.#output);
  }

  /** Runs Biber if the pass wrote other citations for it, and returns its problems. */
  update(pass: FileState): string[] {
    if (!pass.outputs.has(`${WORK}/${this.#jobName}.bcf`)) {
      if (this.#run) {
        // BibTeX may be next, or the file that came with the project.
        this.#run = null;
        this.#work.setOutput(this.#output, null);
      }
      return [];
    }
    let run = this.#run;
    if (!run || ![...run.files].every(([path, then]) => (this.#work.get(path) ?? null) === then)) {
      run = this.#start();
    }
    this.#run = run.isFinal ? run : null;
    // Papers from arXiv often come with the finished `.bbl` file only, which counts again if there
    // is no new one.
    this.#work.setOutput(this.#output, run.bibliography);
    return run.warnings;
  }

  #start(): BiberRun {
    const failed = (warnings: string[], isFinal: boolean): BiberRun => {
      return { files: new Map(), bibliography: null, warnings, isFinal };
    };
    let module: WebAssembly.Module | null;
    try {
      module = this.#program();
    } catch (reason) {
      return failed([`Biber: ${String(reason)}`], false);
    }
    if (!module) {
      const name = `${this.#jobName}.bbl`;
      const warning = `\`${name}' cannot be made, because the TeX files are without Biber`;
      return failed(this.#hasBibliography ? [] : [warning], true);
    }
    const program = module;
    const start = performance.now();
    let isStuck = false;
    const engine = new EngineHost(program, ['biber', `${this.#jobName}.bcf`], this.#tree, this.#work, {
      tick: () => {
        if (performance.now() - start > LIMIT_MS) {
          isStuck = true;
          throw new Error(`it took longer than ${LIMIT_MS / 1000} s`);
        }
      },
      safePoint: () => {
        // What the project has may not get into the runs of other projects.
        if ([...engine.files.reads.values()].some(({ contents }) => contents !== null)) {
          return;
        }
        const memory = new Uint8Array(engine.memory.buffer).slice();
        loadedOf.set(program, { memory, stack: engine.call('hlx_stack')! });
      },
    });
    let crash: string | null = null;
    try {
      const loaded = loadedOf.get(program);
      if (loaded) {
        const missing = loaded.memory.length - engine.memory.buffer.byteLength;
        engine.memory.grow(Math.max(0, missing) >> 16);
        new Uint8Array(engine.memory.buffer).set(loaded.memory);
        engine.call('hlx_restore_stack', loaded.stack);
        engine.call('hlx_resume');
      } else {
        engine.call('_start');
      }
    } catch (reason) {
      crash = `Biber stopped: ${String(reason)}`;
    }
    const { reads, outputs } = engine.files;
    const files = [...reads].filter(([path]) => !outputs.has(path));
    const bytes = engine.output(this.#output);
    // It also exits with an error if it only left out an entry. After a worse one, it writes nothing.
    const bibliography = crash === null && bytes.length > 0 ? bytes.slice() : null;
    return {
      files: new Map(files.map(([path, { contents }]) => [path, contents])),
      bibliography,
      warnings: crash ? [crash] : biberWarnings(engine.terminal, bibliography !== null),
      isFinal: crash === null || isStuck,
    };
  }
}

/**
 * Returns what Biber said about problems. Without a bibliography, the last thing that it said is
 * the reason, if there is no other.
 */
export function biberWarnings(terminal: string, hasOutput: boolean): string[] {
  const found = terminal
    .replace(
      /^INFO - Globbed data source '(.*)' to ''$/gm,
      "WARN - cannot look for the databases `$1'; name each one",
    )
    .matchAll(/^(?:ERROR|WARN) - (.*?)\.*$/gm);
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
