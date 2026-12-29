import { EngineHost, WORK, type FileState } from './engineHost.ts';
import { sameBytes, type ProjectFiles } from './projectFiles.ts';
import type { TexTree } from './texTree.ts';

/** One call of MakeIndex. Paths are relative to the project directory. */
export interface IndexJob {
  arguments: string[];
  input: string;
  output: string;
  transcript: string;
  isGlossary: boolean;
}

export interface IndexPlan {
  jobs: IndexJob[];
  /** Why some lists will be missing or look different. */
  warnings: string[];
}

/** The part of `WasmHotLatexEngine` that knows which indexes a document has; see `hlx-index`. */
export interface IndexPlanner {
  plan_indexes(
    jobName: string,
    log: string,
    written: string[],
    read: string[],
    contents: (path: string) => Uint8Array | null,
  ): IndexPlan;
  index_warnings(job: IndexJob, status: number, terminal: string, transcript: string): string[];
  without_index_clashes(glossary: Uint8Array): Uint8Array | undefined;
}

/** A finished call. */
interface IndexRun {
  key: string;
  /** What MakeIndex read. */
  files: Map<string, Uint8Array | null>;
  warnings: string[];
}

/** Sorts the indexes and glossaries of a document with MakeIndex. */
export class Indexes {
  readonly #makeindex: WebAssembly.Module | null;
  readonly #tree: TexTree;
  readonly #work: ProjectFiles;
  readonly #planner: IndexPlanner;
  /** Files that the project came with. */
  readonly #supplied: ReadonlyMap<string, Uint8Array>;
  /** Finished calls, by the file that they wrote. */
  #runs = new Map<string, IndexRun>();

  constructor(
    makeindex: WebAssembly.Module | null,
    tree: TexTree,
    work: ProjectFiles,
    planner: IndexPlanner,
  ) {
    this.#makeindex = makeindex;
    this.#tree = tree;
    this.#work = work;
    this.#planner = planner;
    this.#supplied = new Map(work);
  }

  /** Repeats the calls whose input has changed in a pass, and returns the problems of all. */
  sort(jobName: string, log: string, pass: FileState): string[] {
    const names = (paths: Iterable<string>): string[] =>
      [...paths]
        .filter((path) => path.startsWith(`${WORK}/`))
        .map((path) => path.slice(WORK.length + 1));
    const { jobs, warnings } = this.#planner.plan_indexes(
      jobName,
      log,
      names(pass.outputs.keys()).sort(),
      names(pass.reads.keys()).sort(),
      (path) => this.#work.get(`${WORK}/${path}`) ?? null,
    );
    const known = this.#runs;
    this.#runs = new Map();
    for (const job of jobs) {
      const key = JSON.stringify(job);
      let run = known.get(job.output);
      if (run?.key !== key || !this.#isCurrent(run)) {
        run = this.#run(job, key);
      }
      known.delete(job.output);
      this.#runs.set(job.output, run);
      warnings.push(...run.warnings);
    }
    // Lists that the document no longer has.
    for (const output of known.keys()) {
      this.#forget(output);
    }
    return warnings;
  }

  #isCurrent({ files }: IndexRun): boolean {
    return [...files].every(([path, contents]) => (this.#work.get(path) ?? null) === contents);
  }

  #run(job: IndexJob, key: string): IndexRun {
    const makeindex = this.#makeindex;
    if (!makeindex) {
      const warning = `\`${job.output}' cannot be made, because the TeX files are without MakeIndex`;
      return { key, files: new Map(), warnings: [warning] };
    }
    const start = (): { engine: EngineHost; status: number; transcript: string } => {
      const program = ['/texmf/bin/makeindex', ...job.arguments];
      const engine = new EngineHost(makeindex, program, this.#tree, this.#work);
      let status: number;
      try {
        status = engine.call('_start') ?? 0;
      } catch (reason) {
        status = -1;
        engine.terminal = String(reason);
      }
      const transcript = engine.output(`${WORK}/${job.transcript}`);
      return { engine, status, transcript: new TextDecoder().decode(transcript) };
    };
    let run = start();
    const files = new Map(
      [...run.engine.files.reads].map(([path, { contents }]) => [path, contents]),
    );
    const input = `${WORK}/${job.input}`;
    const entries = this.#work.get(input);
    if (entries && job.isGlossary && run.transcript.includes('multiple encaps')) {
      const repaired = this.#planner.without_index_clashes(entries);
      if (repaired) {
        this.#work.set(input, repaired);
        run = start();
        this.#work.set(input, entries);
      }
    }
    const { engine, status, transcript } = run;
    const sorted = engine.output(`${WORK}/${job.output}`);
    const output = `${WORK}/${job.output}`;
    const previous = this.#work.get(output);
    if (status === 0 && sorted.length > 0) {
      // An unchanged file keeps its identity, by which a pass is compared with the files it read.
      if (!previous || !sameBytes(previous, sorted)) {
        this.#work.set(output, sorted.slice());
      }
    } else {
      this.#forget(job.output);
    }
    const warnings = this.#planner.index_warnings(job, status, engine.terminal, transcript);
    return { key, files, warnings };
  }

  /** Brings back the file that the project came with, if any. */
  #forget(output: string): void {
    const path = `${WORK}/${output}`;
    const supplied = this.#supplied.get(path);
    if (supplied) {
      this.#work.set(path, supplied);
    } else {
      this.#work.delete(path);
    }
  }
}
