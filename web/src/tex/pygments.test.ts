import { describe, expect, it } from 'vitest';
import { WORK, type FileState } from './engineHost.ts';
import { ProjectFiles } from './projectFiles.ts';
import { Pygments } from './pygments.ts';
import { needsPygments, TexTree } from './texTree.ts';

const RESULT = '.hlx-pygments/1';
const REQUESTS = new Map([[RESULT, '{}']]);

/** Exits at once and writes nothing. */
const IDLE = new WebAssembly.Module(
  new Uint8Array([
    0, 0x61, 0x73, 0x6d, 1, 0, 0, 0, 1, 4, 1, 0x60, 0, 0, 3, 2, 1, 0, 5, 3, 1, 0, 1, 7, 19, 2, 6,
    0x6d, 0x65, 0x6d, 0x6f, 0x72, 0x79, 2, 0, 6, 0x5f, 0x73, 0x74, 0x61, 0x72, 0x74, 0, 0, 10, 4, 1,
    2, 0, 0x0b,
  ]),
);

function pass(...paths: string[]): FileState {
  const record = { contents: null, end: 0, closed: true };
  const reads = new Map(paths.map((path) => [`${WORK}/${path}`, record]));
  return { descriptors: new Map(), outputs: new Map(), reads };
}

function open(python: WebAssembly.Module | null) {
  const work = new ProjectFiles([], () => ({ pdf: null, warnings: [] }));
  const tree = new TexTree({ blobs: [], needs: {}, directories: {} }, () => new Uint8Array());
  const program = python && { python, library: new Uint8Array() };
  const pygments = new Pygments(() => program, tree, work, {
    pygments_input: () => '{}',
    pygments_failure: () => new Uint8Array([1]),
    pygments_warning: (result) => `problem ${result[0]}`,
  });
  return { work, pygments };
}

describe('Pygments', () => {
  it('says that it is missing only if there is code', () => {
    const { pygments } = open(null);
    expect(pygments.update(pass('main.tex'), new Map())).toEqual([]);
    const warnings = pygments.update(pass(RESULT), REQUESTS);
    expect(warnings).toEqual([expect.stringContaining('without Pygments')]);
  });

  it('blames the first missing result, and asks again for the others', () => {
    const { pygments, work } = open(IDLE);
    const requests = new Map([...REQUESTS, ['.hlx-pygments/0', '{}']]);
    const reads = pass(RESULT, '.hlx-pygments/0');
    expect(pygments.update(reads, requests)).toHaveLength(1);
    expect(work.has(`${WORK}/.hlx-pygments/0`)).toBe(true);
    expect(work.has(`${WORK}/${RESULT}`)).toBe(false);
    expect(pygments.update(reads, requests)).toHaveLength(2);
  });

  it('does not repeat a run that gave nothing, and drops old results', () => {
    const { pygments, work } = open(IDLE);
    expect(pygments.update(pass(RESULT), REQUESTS)).toEqual(['problem 1']);
    const result = work.get(`${WORK}/${RESULT}`);
    expect(result).toEqual(new Uint8Array([1]));
    expect(pygments.update(pass(RESULT), REQUESTS)).toEqual(['problem 1']);
    expect(work.get(`${WORK}/${RESULT}`)).toBe(result);
    expect(pygments.update(pass('main.tex'), new Map())).toEqual([]);
    expect(work.has(`${WORK}/${RESULT}`)).toBe(false);
  });
});

describe('needsPygments', () => {
  it('looks for the packages that use it', () => {
    expect(needsPygments('\\usepackage[newfloat]{minted}')).toBe(true);
    expect(needsPygments('\\usepackage{xcolor, minted}')).toBe(true);
    expect(needsPygments('\\usepackage{listings} % minted')).toBe(false);
  });
});
