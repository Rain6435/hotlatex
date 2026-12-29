import { EngineHost, WORK, type FileState } from './engineHost.ts';
import type { ProjectFiles } from './projectFiles.ts';
import type { TexTree } from './texTree.ts';

/** Folder with the results, as in `hlx-shell`. */
const RESULTS = `${WORK}/.hlx-pygments/`;
/** Where Python finds its modules. */
const LIBRARY = '/python.zip';

/** Python with Pygments; see `tools/pygments-wasm`. */
export interface PygmentsProgram {
  python: WebAssembly.Module;
  /** The file `python.zip`. */
  library: Uint8Array;
}

/** The part of `WasmHotLatexEngine` that knows how Pygments gets its jobs; see `hlx-shell`. */
export interface PygmentsHelper {
  pygments_input(results: string[], jobs: string[]): string;
  pygments_failure(reason: string): Uint8Array;
  pygments_warning(result: Uint8Array): string | undefined;
}

/** Highlights the code that a pass of TeX could only show without colours. */
export class Pygments {
  /** Gives the program, or `null` if the server does not have it. */
  readonly #program: () => PygmentsProgram | null;
  readonly #tree: TexTree;
  readonly #work: ProjectFiles;
  readonly #helper: PygmentsHelper;
  /** Results that the project has. */
  #results = new Set<string>();

  constructor(
    program: () => PygmentsProgram | null,
    tree: TexTree,
    work: ProjectFiles,
    helper: PygmentsHelper,
  ) {
    this.#program = program;
    this.#tree = tree;
    this.#work = work;
    this.#helper = helper;
  }

  /** Runs Pygments if results are missing, and returns the problems of all. */
  update(pass: FileState, requests: ReadonlyMap<string, string>): string[] {
    // Listings that the document no longer has.
    for (const path of this.#results) {
      if (!pass.reads.has(path)) {
        this.#work.delete(path);
        this.#results.delete(path);
      }
    }
    const jobs = new Map<string, string>();
    for (const path of pass.reads.keys()) {
      const name = path.slice(WORK.length + 1);
      if (path.startsWith(RESULTS) && !this.#work.has(path) && requests.has(name)) {
        jobs.set(name, requests.get(name)!);
      }
    }
    const warnings: string[] = [];
    if (jobs.size > 0) {
      let program: PygmentsProgram | null;
      try {
        program = this.#program();
      } catch (reason) {
        return [`Pygments: ${String(reason)}`];
      }
      if (!program) {
        return ['Code has no colours, because the TeX files are without Pygments'];
      }
      this.#run(program, jobs);
    }
    for (const path of this.#results) {
      const warning = this.#helper.pygments_warning(this.#work.get(path)!);
      if (warning !== undefined) {
        warnings.push(warning);
      }
    }
    return warnings;
  }

  #run({ python, library }: PygmentsProgram, jobs: ReadonlyMap<string, string>): void {
    const engine = new EngineHost(
      python,
      ['python', '-S', '-B', LIBRARY],
      this.#tree,
      new Map([[LIBRARY, library]]),
      {},
      ['PYTHONHOME=/', `PYTHONPATH=${LIBRARY}`, 'PYTHONHASHSEED=0'],
    );
    const input = this.#helper.pygments_input([...jobs.keys()], [...jobs.values()]);
    engine.openRoot(new TextEncoder().encode(input));
    let crash = '';
    try {
      engine.call('_start');
    } catch (reason) {
      crash = String(reason);
    }
    const said = engine.terminal.trimEnd().split('\n').pop()!;
    // The order in which Pygments gets them.
    for (const name of [...jobs.keys()].sort()) {
      const path = `${WORK}/${name}`;
      const result = engine.output(path);
      this.#results.add(path);
      if (result.length === 0) {
        // This one is to blame, and would fail again. The next pass asks for the others.
        this.#work.set(path, this.#helper.pygments_failure(crash || said));
        break;
      }
      this.#work.set(path, result.slice());
    }
  }
}
