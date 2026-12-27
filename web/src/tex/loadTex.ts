import { TexTree, TREE_ROOT, type TreeIndex } from './texTree.ts';
import type { TexFormat, TexModules } from './texSession.ts';

/** Engines and TeX tree, ready to typeset. */
export interface TexInstallation {
  modules: TexModules;
  tree: TexTree;
  /** Downloads a format, unless that is done, and adds it to the tree. */
  loadFormat(format: TexFormat): Promise<void>;
  /** Downloads the packages that `source` loads. */
  prefetch(source: string): Promise<void>;
}

const START_FILES = ['index.json', 'xetex.wasm', 'bibtex.wasm'] as const;

/** Whether the files made by `tools/xetex-wasm` are hosted at `baseUrl`. */
export async function isTexAvailable(baseUrl: string): Promise<boolean> {
  try {
    const response = await fetch(`${baseUrl}xetex.wasm`, { method: 'HEAD' });
    // Servers of single-page apps answer with their HTML page for missing files.
    return response.ok && !response.headers.get('content-type')?.includes('html');
  } catch {
    return false;
  }
}

/** Downloads what every document needs. `onProgress` gets the number of bytes so far, also for later downloads. */
export async function loadTex(
  baseUrl: string,
  onProgress: (bytes: number) => void,
): Promise<TexInstallation> {
  let received = 0;
  const download = async (path: string): Promise<Uint8Array> => {
    const response = await fetch(baseUrl + path);
    if (!response.ok || !response.body) {
      throw new Error(`cannot download ${path} (${response.status})`);
    }
    const chunks: Uint8Array[] = [];
    let length = 0;
    const reader = response.body.getReader();
    for (let part = await reader.read(); !part.done; part = await reader.read()) {
      chunks.push(part.value);
      length += part.value.length;
      received += part.value.length;
      onProgress(received);
    }
    const bytes = new Uint8Array(length);
    let offset = 0;
    for (const chunk of chunks) {
      bytes.set(chunk, offset);
      offset += chunk.length;
    }
    return bytes;
  };
  const [index, xetex, bibtex] = await Promise.all(
    START_FILES.map(download),
  );
  const [xetexModule, bibtexModule] = await Promise.all([
    WebAssembly.compile(xetex as BufferSource),
    WebAssembly.compile(bibtex as BufferSource),
  ]);
  const tree = new TexTree(
    JSON.parse(new TextDecoder().decode(index)) as TreeIndex,
    (blob) => downloadNow(`${baseUrl}blobs/${blob}.gz`),
  );
  const formats = new Map<TexFormat, Promise<void>>();
  const loadFormat = (format: TexFormat): Promise<void> => {
    let loading = formats.get(format);
    if (!loading) {
      loading = download(`${format}.fmt.gz`)
        .then(gunzip)
        .then((bytes) => tree.add(`${TREE_ROOT}/web2c/${format}.fmt`, bytes));
      // The next document tries again after a failure.
      loading.catch(() => formats.delete(format));
      formats.set(format, loading);
    }
    return loading;
  };
  return {
    modules: { xetex: xetexModule, bibtex: bibtexModule },
    tree,
    loadFormat,
    prefetch: (source) => tree.prefetch(source, (blob) => download(`blobs/${blob}.gz`)),
  };
}

/** Blocks until the download is complete, because an engine waits for the file. */
function downloadNow(url: string): Uint8Array {
  const request = new XMLHttpRequest();
  request.open('GET', url, false);
  request.responseType = 'arraybuffer';
  request.send();
  if (request.status !== 200) {
    throw new Error(`cannot download ${url} (${request.status})`);
  }
  return new Uint8Array(request.response as ArrayBuffer);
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
