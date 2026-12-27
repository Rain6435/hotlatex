import { TexTree, TREE_ROOT, type TreeIndex } from './texTree.ts';
import { texFormatOf } from './texFormat.ts';
import type { TexFormat, TexModules } from './texSession.ts';

/** Engines and TeX tree, ready to typeset. */
export interface TexInstallation {
  modules: TexModules;
  tree: TexTree;
  /** Downloads a format, unless that is done, and adds it to the tree. */
  loadFormat(format: TexFormat): Promise<void>;
  /** Downloads the packages that `source` loads. Failures show when the engine needs them. */
  prefetch(source: string): Promise<void>;
}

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

  const formats = new Map<TexFormat, Promise<Uint8Array>>();
  const downloadFormat = (format: TexFormat): Promise<Uint8Array> => {
    let loading = formats.get(format);
    if (!loading) {
      loading = download(`${format}.fmt.gz`).then(gunzip);
      // The next document tries again after a failure.
      loading.catch(() => formats.delete(format));
      formats.set(format, loading);
    }
    return loading;
  };

  const openTree = async (): Promise<TexTree> => {
    const index = new TextDecoder().decode(await download('index.json'));
    const tree = new TexTree(JSON.parse(index) as TreeIndex, (blob) =>
      downloadNow(`${baseUrl}blobs/${blob}.gz`),
    );
    void prefetch(tree, source);
    return tree;
  };
  const prefetch = (tree: TexTree, text: string): Promise<void> =>
    tree.prefetch(text, (blob) => download(`blobs/${blob}.gz`));

  void downloadFormat(texFormatOf(source)).catch(() => undefined);
  const [xetex, bibtex, tree] = await Promise.all([
    compile('xetex.wasm'),
    compile('bibtex.wasm'),
    openTree(),
  ]);
  const added = new Set<TexFormat>();
  return {
    modules: { xetex, bibtex },
    tree,
    async loadFormat(format) {
      if (!added.has(format)) {
        tree.add(`${TREE_ROOT}/web2c/${format}.fmt`, await downloadFormat(format));
        added.add(format);
      }
    },
    prefetch: (text) => prefetch(tree, text),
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
