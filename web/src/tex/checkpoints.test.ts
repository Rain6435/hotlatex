import { expect, it } from 'vitest';

import { addCheckpoint, PAGE, savePages, writePages, type Checkpoint } from './checkpoints.ts';

/** Memory of eight pages, with a full copy behind it. */
const PAGES = 8;
const COPY = PAGES * PAGE;

function values(memory: Uint8Array): number[] {
  return Array.from({ length: PAGES }, (_, page) => memory[page * PAGE + 7]!);
}

function save(memory: Uint8Array, shipped: number, large: number): Checkpoint {
  const addresses = Array.from({ length: PAGES }, (_, page) => page * PAGE);
  const changed = addresses.filter((page) => memory[page] !== memory[page + COPY]);
  return {
    ...savePages(memory, COPY, Uint32Array.from(changed), large),
    ranges: new Uint32Array(),
    isAtEdit: shipped === 3,
    files: { descriptors: new Map(), outputs: new Map(), reads: new Map() },
    shipped,
    outputEnd: 0,
    synctexEnd: 0,
  };
}

it.each([4, 9, 14, 100])('restores any checkpoint with a budget of %i pages', (budget) => {
  const memory = new Uint8Array(2 * COPY);
  const checkpoints: Checkpoint[] = [];
  const states: number[][] = [];
  // Some change few pages, others many.
  const changes = [[], [1], [1, 2, 3, 4], [2], [5, 6], [0, 1, 2, 3, 4], [7], [3], [1, 2, 6, 7], [0]];
  changes.forEach((pages, shipped) => {
    for (const page of pages) {
      memory.fill(shipped * 10 + page, page * PAGE, (page + 1) * PAGE);
    }
    addCheckpoint(checkpoints, save(memory, shipped, 4 * PAGE), budget * PAGE);
    states.push(values(memory));
  });
  expect(checkpoints[0]!.shipped).toBe(0);
  expect(checkpoints.at(-1)!.shipped).toBe(changes.length - 1);
  expect(checkpoints.some(({ isAtEdit }) => isAtEdit)).toBe(true);
  expect(checkpoints.length === changes.length).toBe(budget === 100);

  while (checkpoints.length > 0) {
    const { pages, replaced, shipped } = checkpoints.pop()!;
    memory.copyWithin(0, COPY);
    writePages(memory, pages, 0);
    expect(values(memory)).toEqual(states[shipped]);
    writePages(memory, replaced, COPY);
  }
});
