import { describe, expect, it } from 'vitest';
import { WORK, type FileState } from './engineHost.ts';
import { Indexes, type IndexJob, type IndexPlanner } from './indexes.ts';
import { ProjectFiles } from './projectFiles.ts';
import { TexTree } from './texTree.ts';

const JOB: IndexJob = {
  arguments: ['main.idx'],
  input: 'main.idx',
  output: 'main.ind',
  transcript: 'main.ilg',
  isGlossary: false,
};
const PASS: FileState = { descriptors: new Map(), outputs: new Map(), reads: new Map() };

/** Exits at once with status 0 and writes nothing. */
const IDLE = new WebAssembly.Module(
  new Uint8Array([
    0, 0x61, 0x73, 0x6d, 1, 0, 0, 0, 1, 4, 1, 0x60, 0, 0, 3, 2, 1, 0, 5, 3, 1, 0, 1, 7, 19, 2, 6,
    0x6d, 0x65, 0x6d, 0x6f, 0x72, 0x79, 2, 0, 6, 0x5f, 0x73, 0x74, 0x61, 0x72, 0x74, 0, 0, 10, 4, 1,
    2, 0, 0x0b,
  ]),
);

function open(makeindex: WebAssembly.Module | null, jobs: IndexJob[]) {
  const supplied = new Uint8Array([1]);
  const files: [string, Uint8Array][] = [[`${WORK}/main.ind`, supplied]];
  const work = new ProjectFiles(files, () => ({ pdf: null, warnings: [] }));
  const planner: IndexPlanner = {
    plan_indexes: () => ({ jobs, warnings: ['first'] }),
    index_warnings: (_job, status) => [`status ${status}`],
    without_index_clashes: () => undefined,
  };
  const tree = new TexTree({ blobs: [], needs: {}, directories: {} }, () => new Uint8Array());
  return { work, supplied, indexes: new Indexes(makeindex, tree, work, planner) };
}

describe('Indexes', () => {
  it('says that MakeIndex is missing', () => {
    const { indexes } = open(null, [JOB]);
    const warnings = indexes.sort('main', '', PASS);
    expect(warnings).toEqual(['first', expect.stringContaining('without MakeIndex')]);
    expect(indexes.sort('main', '', PASS)).toEqual(warnings);
  });

  it('brings back a supplied index if there is no new one', () => {
    const jobs = [JOB];
    const { indexes, work, supplied } = open(IDLE, jobs);
    const path = `${WORK}/main.ind`;
    expect(indexes.sort('main', '', PASS)).toEqual(['first', 'status 0']);
    expect(work.get(path)).toBe(supplied);
    work.set(path, new Uint8Array([2]));
    jobs.pop();
    expect(indexes.sort('main', '', PASS)).toEqual(['first']);
    expect(work.get(path)).toBe(supplied);
  });
});
