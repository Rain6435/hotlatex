import { needsBiber, needsPygments, TexTree, TREE_ROOT, type TreeIndex } from './texTree.ts';
import { engineOf, texFormatOf, type TexEngine, type TexFormat } from './texFormat.ts';
import type { PygmentsProgram } from './pygments.ts';
import type { TexModules } from './texSession.ts';

/** TeX tree, and the engines for it. */
export interface TexInstallation {
  tree: TexTree;
  /**
   * Downloads a format and its engine, unless that is done, and adds the format to the tree. Gives
   * `null` if the server does not have it. Only the formats of XeTeX are always there.
   */
  load(format: TexFormat): Promise<TexModules | null>;
  /** Downloads the packages that `source` loads. Failures show when the engine needs them. */
  prefetch(source: string): Promise<void>;
}

const BIBER = 'biber.wasm';
const PYTHON = 'python.wasm';
const PYTHON_LIBRARY = 'python.zip';
/** Pauses before another attempt at a download that has failed. */
const RETRY_DELAYS_MS = [500, 2000];
/** Time without any data after which a download counts as failed. */
const STALL_MS = 15_000;

/** The server has answered, so that another attempt would end the same way. */
export class MissingFileError extends Error {}

/**
 * Fetches `url` and reads the response, again if the connection fails or stalls. `read` calls
 * `onData` for each piece that arrives.
 */
export async function fetchWithRetries<T>(
  url: string,
  init: RequestInit,
  read: (response: Response, onData: () => void) => Promise<T>,
): Promise<T> {
  for (let attempt = 0; ; attempt += 1) {
    const abort = new AbortController();
    const stop = () => abort.abort(new Error(`the download of ${url} has stalled`));
    let timer = setTimeout(stop, STALL_MS);
    const onData = () => {
      clearTimeout(timer);
      timer = setTimeout(stop, STALL_MS);
    };
    try {
      return await read(await fetch(url, { ...init, signal: abort.signal }), onData);
    } catch (err) {
      const delay = RETRY_DELAYS_MS[attempt];
      if (err instanceof MissingFileError || delay === undefined) {
        throw err;
      }
      await new Promise((resolve) => setTimeout(resolve, delay));
    } finally {
      clearTimeout(timer);
    }
  }
}

/** Program that only some documents need. */
class LateProgram<T> {
  readonly #load: () => Promise<T>;
  readonly #loadNow: () => T;
  #isLoading = false;
  /** `null` if the server does not have it. */
  #program: T | null | undefined;

  constructor(load: () => Promise<T>, loadNow: () => T) {
    this.#load = load;
    this.#loadNow = loadNow;
  }

  /** Starts to download it, unless that was done before. */
  prefetch(): void {
    if (this.#isLoading) {
      return;
    }
    this.#isLoading = true;
    this.#load().then(
      (program) => (this.#program ??= program),
      (err: unknown) => {
        // `now` tries again after other failures.
        this.#isLoading = false;
        if (err instanceof MissingFileError) {
          this.#program ??= null;
        }
      },
    );
  }

  /** Returns it at once, after a download if necessary. */
  now(): T | null {
    if (this.#program === undefined) {
      try {
        this.#program = this.#loadNow();
      } catch (err) {
        if (!(err instanceof MissingFileError)) {
          throw err;
        }
        this.#program = null;
      }
    }
    return this.#program;
  }
}

/**
 * Downloads what every document needs, and at the same time what `source` needs. `onProgress` gets
 * the number of bytes so far, also for later downloads.
 */
export async function loadTex(
  baseUrl: string,
  source: string,
  onProgress: (bytes: number) => void,
): Promise<TexInstallation> {
  let received = 0;
  const fetchFile = <T>(
    path: string,
    read: (response: Response, onData: () => void) => Promise<T>,
  ): Promise<T> =>
    fetchWithRetries(baseUrl + path, {}, async (response, onData) => {
      if (!response.ok || !response.body) {
        const message = `cannot download ${path} (${response.status})`;
        throw response.status >= 500 ? new Error(message) : new MissingFileError(message);
      }
      // Servers of single-page apps answer with their HTML page for missing files.
      if (response.headers.get('content-type')?.includes('html')) {
        throw new MissingFileError(`${path} does not exist`);
      }
      return read(response, onData);
    });
  const readAll = async (response: Response, onData: () => void): Promise<Uint8Array> => {
    const chunks: Uint8Array[] = [];
    let length = 0;
    try {
      const reader = response.body!.getReader();
      for (let part = await reader.read(); !part.done; part = await reader.read()) {
        onData();
        chunks.push(part.value);
        length += part.value.length;
        received += part.value.length;
        onProgress(received);
      }
    } catch (err) {
      received -= length;
      throw err;
    }
    const bytes = new Uint8Array(length);
    let offset = 0;
    for (const chunk of chunks) {
      bytes.set(chunk, offset);
      offset += chunk.length;
    }
    return bytes;
  };
  const download = (path: string): Promise<Uint8Array> => fetchFile(path, readAll);
  const compile = (path: string): Promise<WebAssembly.Module> =>
    fetchFile(path, async (response, onData) => {
      if (response.headers.get('content-type') !== 'application/wasm') {
        return WebAssembly.compile((await readAll(response, onData)) as BufferSource);
      }
      // Compiles during the download, and lets browsers keep the result for the next visit.
      const copy = response.clone();
      const [module] = await Promise.all([
        WebAssembly.compileStreaming(response),
        readAll(copy, onData),
      ]);
      return module;
    });

  // Older TeX files come without some of the programs.
  const optional = (path: string): Promise<WebAssembly.Module | null> =>
    compile(path).catch((err: unknown) => {
      if (err instanceof MissingFileError) {
        return null;
      }
      throw err;
    });
  const downloadFormat = once((format: TexFormat) => download(`${format}.fmt.gz`).then(gunzip));
  const compileEngine = once((name: TexEngine) => compile(`${name}.wasm`));

  const openTree = async (): Promise<TexTree> => {
    const index = new TextDecoder().decode(await download('index.json'));
    const tree = new TexTree(JSON.parse(index) as TreeIndex, (blob) =>
      downloadNow(`${baseUrl}blobs/${blob}.gz`),
    );
    void prefetch(tree, source);
    return tree;
  };
  // Biber is large, so only documents that use it load it: early if their source says so, or else
  // when TeX is done.
  const compileNow = (path: string): WebAssembly.Module =>
    new WebAssembly.Module(downloadNow(baseUrl + path) as BufferSource);
  const biber = new LateProgram(
    () => compile(BIBER),
    () => compileNow(BIBER),
  );
  // The same applies to the highlighter for code.
  const pygments = new LateProgram<PygmentsProgram>(
    async () => {
      const [python, library] = await Promise.all([compile(PYTHON), download(PYTHON_LIBRARY)]);
      return { python, library };
    },
    () => ({ python: compileNow(PYTHON), library: downloadNow(baseUrl + PYTHON_LIBRARY) }),
  );
  const prefetch = async (tree: TexTree, text: string): Promise<void> => {
    if (needsBiber(text)) {
      biber.prefetch();
    }
    if (needsPygments(text)) {
      pygments.prefetch();
    }
    await tree.prefetch(text, (blob) => download(`blobs/${blob}.gz`));
  };

  const wanted = texFormatOf(source);
  for (const loading of [downloadFormat(wanted), compileEngine(engineOf(wanted))]) {
    loading.catch(() => undefined);
  }
  const [bibtex, makeindex, tree] = await Promise.all([
    compile('bibtex.wasm'),
    optional('makeindex.wasm'),
    openTree(),
  ]);
  return {
    tree,
    async load(format) {
      try {
        const [tex, contents] = await Promise.all([
          compileEngine(engineOf(format)),
          downloadFormat(format),
        ]);
        tree.add(`${TREE_ROOT}/web2c/${format}.fmt`, contents);
        return { tex, bibtex, makeindex, biber: () => biber.now(), pygments: () => pygments.now() };
      } catch (err) {
        if (err instanceof MissingFileError && engineOf(format) !== 'xetex') {
          return null;
        }
        throw err;
      }
    },
    prefetch: (text) => prefetch(tree, text),
  };
}

/** Keeps the results of `load`, but tries again after a failure. */
function once<K, V>(load: (key: K) => Promise<V>): (key: K) => Promise<V> {
  const known = new Map<K, Promise<V>>();
  return (key) => {
    let loading = known.get(key);
    if (!loading) {
      loading = load(key);
      loading.catch(() => known.delete(key));
      known.set(key, loading);
    }
    return loading;
  };
}

/** Blocks until the download is complete, because an engine waits for the file. */
function downloadNow(url: string): Uint8Array {
  for (let attempt = 0; ; attempt += 1) {
    const request = new XMLHttpRequest();
    request.open('GET', url, false);
    request.responseType = 'arraybuffer';
    request.timeout = 2 * STALL_MS;
    try {
      request.send();
    } catch (err) {
      if (attempt < RETRY_DELAYS_MS.length) {
        continue;
      }
      throw err;
    }
    const type = request.getResponseHeader('content-type');
    if (request.status === 404 || (request.status === 200 && type?.includes('html'))) {
      throw new MissingFileError(`${url} does not exist`);
    }
    if (request.status === 200) {
      return new Uint8Array(request.response as ArrayBuffer);
    }
    if (request.status < 500 || attempt >= RETRY_DELAYS_MS.length) {
      throw new Error(`cannot download ${url} (${request.status})`);
    }
  }
}

async function gunzip(bytes: Uint8Array): Promise<Uint8Array> {
  // Some servers and browsers have already undone the compression.
  if (bytes[0] !== 0x1f || bytes[1] !== 0x8b) {
    return bytes;
  }
  const stream = new Blob([bytes as BlobPart])
    .stream()
    .pipeThrough(new DecompressionStream('gzip'));
  return new Uint8Array(await new Response(stream).arrayBuffer());
}
