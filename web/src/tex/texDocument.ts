import type { Utf8EditDelta, VirtualAsset } from '../types/protocol.ts';
import { WORK } from './engineHost.ts';
import type { TexInstallation } from './loadTex.ts';
import { TexSession, type StepResult } from './texSession.ts';
import { loadedPackages, TREE_ROOT } from './texTree.ts';

/** Longest time that the typesetting blocks its worker at once. */
const SLICE_MS = 150;
/** Time that an edit waits for the visible pages before it is left to the background. */
const VIEWPORT_MS = 500;

/** The part of `WasmHotLatexEngine` that takes the pages. */
export interface PageReceiver {
  tex_page(xdv: Uint8Array, synctex: Uint8Array): void;
  tex_checkpoint(): void;
  tex_rewind(pageCount: number): void;
  tex_finished(log: string): void;
}

/** Document that XeTeX typesets for a `WasmHotLatexEngine`. */
export class TexDocument {
  readonly #installation: TexInstallation;
  readonly #session: TexSession;
  #source: Uint8Array;
  #packages = new Set<string>();
  #log = '';

  constructor(
    installation: TexInstallation,
    receiver: PageReceiver,
    rootPath: string,
    source: string,
    assets: VirtualAsset[],
  ) {
    this.#installation = installation;
    this.#source = new TextEncoder().encode(source);
    const files = new Map(assets.map(({ path, bytes }) => [path, bytes]));
    files.set(rootPath, this.#source);
    const sink = {
      rewind: (count: number) => receiver.tex_rewind(count),
      checkpoint: () => receiver.tex_checkpoint(),
      page: ({ xdv, synctex }: { xdv: Uint8Array; synctex: Uint8Array }) =>
        receiver.tex_page(xdv, synctex),
      finished: (log: string) => {
        this.#log = log;
        receiver.tex_finished(log);
      },
    };
    this.#session = new TexSession(installation.modules, installation.tree, sink, rootPath, files);
  }

  /** Typesets until there is something to show. */
  async open(): Promise<void> {
    await this.#prefetch();
    while (this.#session.pageCount === 0 && this.#session.step(SLICE_MS, 1) !== 'done');
    if (this.#session.pageCount === 0) {
      const error = /^! .*/m.exec(this.#log)?.[0].slice(2);
      throw new Error(error ?? 'LaTeX produced no pages');
    }
  }

  /** Applies `edits` and typesets up to and including `lastPage`, unless that takes too long. */
  async edit(edits: Utf8EditDelta[], lastPage: number): Promise<void> {
    let start = Infinity;
    for (const edit of edits) {
      this.#source = splice(this.#source, edit);
      start = Math.min(start, edit.startByte);
    }
    this.#session.edit(this.#source, start);
    await this.#prefetch();
    const deadline = performance.now() + VIEWPORT_MS;
    while (
      this.#session.pageCount <= lastPage &&
      performance.now() < deadline &&
      this.#session.step(SLICE_MS, lastPage + 1) !== 'done'
    );
  }

  /** Continues with the rest of the document for a short time. */
  proceed(): StepResult {
    return this.#session.step(SLICE_MS);
  }

  /** Downloads packages side by side that the source did not load before. */
  async #prefetch(): Promise<void> {
    const source = new TextDecoder().decode(this.#source);
    const packages = loadedPackages(source);
    if ([...packages].some((name) => !this.#packages.has(name))) {
      this.#packages = packages;
      await this.#installation.prefetch(source);
    }
  }
}

/**
 * Reads a file for the PDF writer, which asks for full paths of either the tree or the project,
 * without their first slash, or for bare file names.
 */
export function readTexFile(
  { tree }: TexInstallation,
  assets: VirtualAsset[],
  path: string,
): Uint8Array | null {
  if (`/${path}`.startsWith(`${TREE_ROOT}/`)) {
    return tree.read(`/${path}`);
  }
  if (`/${path}`.startsWith(`${WORK}/`)) {
    const name = path.slice(WORK.length);
    return assets.find((asset) => asset.path === name)?.bytes ?? null;
  }
  return path.includes('/') ? null : tree.readByName(path);
}

function splice(source: Uint8Array, { startByte, endByte, replacement }: Utf8EditDelta): Uint8Array {
  const inserted = new TextEncoder().encode(replacement);
  const result = new Uint8Array(source.length - (endByte - startByte) + inserted.length);
  result.set(source.subarray(0, startByte));
  result.set(inserted, startByte);
  result.set(source.subarray(endByte), startByte + inserted.length);
  return result;
}
