import type { FileState } from './engineHost.ts';

/** Size of a page of memory, by which engines report what changed. */
export const PAGE = 4096;

const MAX_CHECKPOINTS = 32;
/** Memory that all checkpoints may take. */
const MAX_CHECKPOINT_BYTES = 256 * 1024 * 1024;
/**
 * Size from which a checkpoint takes the place of the full copy, because later ones would have the
 * same differences from it. LuaTeX fills most of its memory only after `\begin{document}`.
 */
const LARGE_CHECKPOINT = 8 * 1024 * 1024;

/** Pages of an engine's memory. */
export interface Pages {
  addresses: Uint32Array;
  contents: Uint8Array;
}

/** What an engine needs to continue from an earlier point, besides the full copy of its memory. */
export interface Checkpoint {
  /** Start and end of each part of the memory that was in use. */
  ranges: Uint32Array;
  /** Pages that differ from the full copy. */
  pages: Pages;
  /**
   * What was in the full copy before this checkpoint became the new one. Earlier checkpoints need
   * that.
   */
  replaced: Pages;
  /** Whether the last edit was in the next line. */
  isAtEdit: boolean;
  files: FileState;
  shipped: number;
  outputEnd: number;
  synctexEnd: number;
}

export function noPages(): Pages {
  return { addresses: new Uint32Array(), contents: new Uint8Array() };
}

/** Copies the pages at `addresses`, each `offset` bytes further on. */
function readPages(memory: Uint8Array, addresses: Uint32Array, offset: number): Pages {
  const contents = new Uint8Array(addresses.length * PAGE);
  addresses.forEach((page, i) => {
    contents.set(memory.subarray(page + offset, page + offset + PAGE), i * PAGE);
  });
  return { addresses, contents };
}

export function writePages(memory: Uint8Array, pages: Pages, offset: number): void {
  pages.addresses.forEach((page, i) => {
    memory.set(contentsOf(pages, i), page + offset);
  });
}

function contentsOf({ contents }: Pages, index: number): Uint8Array {
  return contents.subarray(index * PAGE, (index + 1) * PAGE);
}

/** Joins two sets of pages. Where both have a page, that of `newer` counts. */
function overwritten(older: Pages, newer: Pages): Pages {
  const known = new Set(newer.addresses);
  const kept = [...older.addresses.keys()].filter((i) => !known.has(older.addresses[i]!));
  const contents = new Uint8Array(newer.contents.length + kept.length * PAGE);
  contents.set(newer.contents);
  kept.forEach((index, i) => {
    contents.set(contentsOf(older, index), newer.contents.length + i * PAGE);
  });
  const addresses = [...newer.addresses, ...kept.map((index) => older.addresses[index]!)];
  return { addresses: Uint32Array.from(addresses), contents };
}

/**
 * Saves the pages at `addresses`, which differ from the full copy at `copyAddress`. If they take
 * `large` bytes, they go there instead, and `replaced` is what was there.
 */
export function savePages(
  memory: Uint8Array,
  copyAddress: number,
  addresses: Uint32Array,
  large = LARGE_CHECKPOINT,
): Pick<Checkpoint, 'pages' | 'replaced'> {
  if (addresses.length * PAGE < large) {
    return { pages: readPages(memory, addresses, 0), replaced: noPages() };
  }
  const replaced = readPages(memory, addresses, copyAddress);
  for (const page of addresses) {
    memory.copyWithin(copyAddress + page, page, page + PAGE);
  }
  return { pages: noPages(), replaced };
}

function sizeOf({ pages, replaced }: Checkpoint): number {
  return pages.contents.length + replaced.contents.length;
}

/**
 * Adds a checkpoint. Before that, drops those that are closest to their neighbours until there is
 * space for it.
 */
export function addCheckpoint(
  checkpoints: Checkpoint[],
  added: Checkpoint,
  budget = MAX_CHECKPOINT_BYTES,
): void {
  let bytes = checkpoints.reduce((sum, checkpoint) => sum + sizeOf(checkpoint), sizeOf(added));
  while (checkpoints.length >= MAX_CHECKPOINTS || bytes > budget) {
    const victim = leastUseful(checkpoints);
    if (victim === null) {
      break;
    }
    const [dropped] = checkpoints.splice(victim, 1);
    const next = checkpoints[victim]!;
    bytes -= sizeOf(dropped!) + sizeOf(next);
    if (dropped!.replaced.addresses.length > 0) {
      next.replaced = overwritten(next.replaced, dropped!.replaced);
    }
    bytes += sizeOf(next);
  }
  checkpoints.push(added);
}

/** Index of the checkpoint to drop next. The first and the last one stay. */
function leastUseful(checkpoints: Checkpoint[]): number | null {
  const edited = checkpoints.map(({ isAtEdit }) => isAtEdit).lastIndexOf(true);
  let victim: number | null = null;
  let smallest = Infinity;
  for (let i = 1; i < checkpoints.length - 1; i += 1) {
    // Those that still follow need the full copy that one of them brought.
    const isNeeded =
      checkpoints[i]!.replaced.addresses.length > 0 &&
      checkpoints[i + 1]!.replaced.addresses.length === 0;
    const gap = checkpoints[i + 1]!.shipped - checkpoints[i - 1]!.shipped;
    if (i !== edited && !isNeeded && gap < smallest) {
      smallest = gap;
      victim = i;
    }
  }
  return victim;
}
