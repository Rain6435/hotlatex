import { gunzipSync } from 'fflate';

import { texFormatOf } from './texFormat.ts';

/** `index.json` of the packed TeX Live tree; see `tools/xetex-wasm/pack.py`. */
export interface TreeIndex {
  /** Name of each blob. */
  blobs: string[];
  /** Blobs with the packages that the packages of a blob load. */
  needs: Record<string, number[]>;
  /** Files of each directory, with one blob for all of them or one for each. */
  directories: Record<string, { files: string[]; blob: number | number[] }>;
}

/** Where the TeX tree is mounted for the engines. */
export const TREE_ROOT = '/texmf';

/**
 * Read-only TeX Live tree whose files are downloaded when an engine first opens them.
 *
 * Engines read files synchronously, so a blob that `prefetch` did not load in time is fetched with
 * `fetchBlob` while the engine waits.
 */
export class TexTree {
  readonly #index: TreeIndex;
  readonly #fetchBlob: (name: string) => Uint8Array;
  readonly #blobOf = new Map<string, number>();
  readonly #directories = new Set<string>();
  readonly #contents = new Map<string, Uint8Array>();
  readonly #unpacked = new Set<number>();
  readonly #downloads = new Map<number, Promise<void>>();
  #pathOfName: Map<string, string> | null = null;

  constructor(index: TreeIndex, fetchBlob: (name: string) => Uint8Array) {
    this.#index = index;
    this.#fetchBlob = fetchBlob;
    let listing = '% ls-R -- filename database for kpathsea; do not change this line.\n';
    for (const [directory, { files, blob }] of Object.entries(index.directories)) {
      const prefix = directory === '' ? TREE_ROOT : `${TREE_ROOT}/${directory}`;
      this.#addDirectory(prefix);
      listing += `\n${directory === '' ? '.' : `./${directory}`}:\n${files.join('\n')}\n`;
      files.forEach((name, i) => {
        this.#blobOf.set(`${prefix}/${name}`, typeof blob === 'number' ? blob : blob[i]!);
      });
    }
    this.#contents.set(`${TREE_ROOT}/ls-R`, new TextEncoder().encode(listing));
    // The engines look for the directory of their own program.
    for (const program of ['xetex', 'pdftex', 'luahbtex', 'bibtex', 'makeindex']) {
      this.add(`${TREE_ROOT}/bin/${program}`, new Uint8Array());
    }
  }

  /** Adds a file that is not part of the index, such as the format. */
  add(path: string, bytes: Uint8Array): void {
    this.#addDirectory(path.slice(0, path.lastIndexOf('/')));
    this.#contents.set(path, bytes);
  }

  stat(path: string): 'file' | 'directory' | null {
    if (this.#contents.has(path) || this.#blobOf.has(path)) {
      return 'file';
    }
    return this.#directories.has(path) ? 'directory' : null;
  }

  read(path: string): Uint8Array | null {
    const known = this.#contents.get(path);
    if (known) {
      return known;
    }
    const blob = this.#blobOf.get(path);
    if (blob === undefined) {
      return null;
    }
    this.#unpack(blob, this.#fetchBlob(this.#index.blobs[blob]!));
    return this.#contents.get(path) ?? null;
  }

  /** Reads the first file with the given name, wherever it is. */
  readByName(name: string): Uint8Array | null {
    if (!this.#pathOfName) {
      this.#pathOfName = new Map();
      for (const path of this.#blobOf.keys()) {
        const known = path.slice(path.lastIndexOf('/') + 1);
        if (!this.#pathOfName.has(known)) {
          this.#pathOfName.set(known, path);
        }
      }
    }
    const path = this.#pathOfName.get(name);
    return path === undefined ? null : this.read(path);
  }

  /**
   * Downloads the classes and packages that `source` loads, and what those load in turn, side by
   * side. The engine would otherwise ask for them one after another.
   */
  async prefetch(source: string, download: (name: string) => Promise<Uint8Array>): Promise<void> {
    const wanted = new Set<number>();
    const add = (blob: number): void => {
      if (!wanted.has(blob)) {
        wanted.add(blob);
        this.#index.needs[blob]?.forEach(add);
      }
    };
    const names = loadedPackages(source);
    if (needsBiber(source)) {
      names.add('hlx-biber.pl');
    }
    if (texFormatOf(source) === 'luahbtex-lualatex') {
      LUALATEX_FILES.forEach((name) => names.add(name));
    }
    for (const [path, blob] of this.#blobOf) {
      if (names.has(path.slice(path.lastIndexOf('/') + 1))) {
        add(blob);
      }
    }
    await Promise.all(
      [...wanted]
        .filter((blob) => !this.#unpacked.has(blob))
        .map((blob) => {
          let running = this.#downloads.get(blob);
          if (!running) {
            running = download(this.#index.blobs[blob]!)
              .then((bytes) => this.#unpack(blob, bytes))
              // A failed download is tried again when the engine opens the file.
              .catch(() => undefined)
              .finally(() => this.#downloads.delete(blob));
            this.#downloads.set(blob, running);
          }
          return running;
        }),
    );
  }

  #addDirectory(path: string): void {
    for (let end = path.length; end > 0; end = path.lastIndexOf('/', end - 1)) {
      this.#directories.add(path.slice(0, end));
    }
  }

  #unpack(blob: number, compressed: Uint8Array): void {
    if (this.#unpacked.has(blob)) {
      return;
    }
    // Some servers and browsers have already undone the compression.
    const raw =
      compressed[0] === 0x1f && compressed[1] === 0x8b ? gunzipSync(compressed) : compressed;
    const headerSize = new DataView(raw.buffer, raw.byteOffset).getUint32(0, true);
    const header = new TextDecoder().decode(raw.subarray(4, 4 + headerSize));
    let offset = 4 + headerSize;
    for (const [path, size] of JSON.parse(header) as [string, number][]) {
      this.#contents.set(`${TREE_ROOT}/${path}`, raw.subarray(offset, offset + size));
      offset += size;
    }
    this.#unpacked.add(blob);
  }
}

/** What LuaLaTeX reads for every document, besides its format. */
const LUALATEX_FILES = [
  'texmf.cnf',
  'lualatexquotejobname.lua',
  'lualibs.lua',
  'lualibs-basic.lua',
  'lualibs-extended.lua',
  'luaotfload.lua',
  'luaotfload-main.lua',
  'luaotfload-configuration.lua',
  'luaotfload-fallback.lua',
  'luaotfload-colors.lua',
  'luaotfload-harf-define.lua',
  'luaotfload-names.luc',
  'fontloader-basics-gen.lua',
  'fontloader-2023-08-19.lua',
  'lua-uni-case.lua',
  'UnicodeData.txt',
  'Scripts.txt',
  'ScriptExtensions.txt',
  'WordBreakProperty.txt',
  'CaseFolding.txt',
  'lmroman10-regular.luc',
  'texfonts.map',
  'pdftex.map',
];

/** Whether LaTeX source loads `biblatex` in a way that needs Biber. */
export function needsBiber(source: string): boolean {
  const load = /\\usepackage\s*(\[[^\]]*\])?\s*\{[^}]*\bbiblatex\b[^}]*\}/.exec(source);
  return load !== null && !/\bbackend\s*=\s*\{?\s*bibtex/.test(load[1] ?? '');
}

/** Whether LaTeX source loads a package that highlights code with Pygments. */
export function needsPygments(source: string): boolean {
  return /\\usepackage\s*(\[[^\]]*\])?\s*\{[^}]*\bminted\b[^}]*\}/.test(source);
}

/** Returns the file names of the classes and packages that LaTeX source loads. */
export function loadedPackages(source: string): Set<string> {
  const names = new Set<string>(['latex.ltx', 'size10.clo', 'l3backend-xetex.def']);
  const command =
    /\\(documentclass|usepackage|RequirePackage|LoadClass|usetheme|usetikzlibrary)\s*(?:\[[^\]]*\])?\s*\{([^}]*)\}/g;
  for (const [, kind, list] of source.matchAll(command)) {
    for (const item of list!.split(',')) {
      const name = item.replace(/%.*/g, '').trim();
      if (kind === 'usetheme') {
        names.add(`beamertheme${name}.sty`);
      } else if (kind === 'usetikzlibrary') {
        names.add(`tikzlibrary${name}.code.tex`);
      } else {
        names.add(`${name}.sty`).add(`${name}.cls`);
      }
    }
  }
  return names;
}
