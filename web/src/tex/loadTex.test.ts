import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { fetchWithRetries, loadTex, MissingFileError } from './loadTex.ts';

const answer = () => new Response('text');

describe('fetchWithRetries', () => {
  beforeEach(() => {
    vi.useFakeTimers();
  });

  afterEach(() => {
    vi.useRealTimers();
    vi.unstubAllGlobals();
  });

  const run = async (fetchMock: typeof fetch): Promise<string> => {
    vi.stubGlobal('fetch', fetchMock);
    const result = fetchWithRetries('tex/file', {}, (response) => {
      if (!response.ok) {
        throw new MissingFileError('missing');
      }
      return response.text();
    }).catch((err: Error) => err.message);
    await vi.runAllTimersAsync();
    return result;
  };

  it('tries again after a dropped connection', async () => {
    const fetchMock = vi.fn().mockRejectedValueOnce(new TypeError('failed')).mockResolvedValue(answer());
    expect(await run(fetchMock)).toBe('text');
    expect(fetchMock).toHaveBeenCalledTimes(2);
  });

  it('tries again after a stalled connection', async () => {
    const stalled = (_url: unknown, init?: RequestInit) =>
      new Promise<Response>((_resolve, reject) => {
        init?.signal?.addEventListener('abort', () => reject(init.signal?.reason));
      });
    const fetchMock = vi.fn(stalled).mockImplementationOnce(stalled).mockResolvedValue(answer());
    expect(await run(fetchMock)).toBe('text');
    expect(fetchMock).toHaveBeenCalledTimes(2);
  });

  it('accepts a missing file at once', async () => {
    const fetchMock = vi.fn().mockResolvedValue(new Response(null, { status: 404 }));
    expect(await run(fetchMock)).toBe('missing');
    expect(fetchMock).toHaveBeenCalledTimes(1);
  });

  it('gives up in the end', async () => {
    const fetchMock = vi.fn().mockRejectedValue(new TypeError('failed'));
    expect(await run(fetchMock)).toBe('failed');
    expect(fetchMock).toHaveBeenCalledTimes(3);
  });
});

describe('loadTex', () => {
  const index = JSON.stringify({ blobs: [], needs: {}, directories: {} });
  const page = { headers: { 'content-type': 'text/html' } };
  /** Smallest WebAssembly module. */
  const module = new Uint8Array([0, 0x61, 0x73, 0x6d, 1, 0, 0, 0]);

  afterEach(() => {
    vi.unstubAllGlobals();
  });

  const serve = (names: string[]) => {
    const fetchMock = vi.fn(async (url: string) => {
      const name = url.replace('tex/', '');
      if (name === 'index.json') {
        return new Response(index);
      }
      return names.includes(name) ? new Response(module) : new Response('<html>', page);
    });
    vi.stubGlobal('fetch', fetchMock);
    return fetchMock;
  };

  it('downloads only the engine that the document needs', async () => {
    const fetchMock = serve(['bibtex.wasm', 'pdftex.wasm', 'pdftex-pdflatex.fmt.gz']);
    const tex = await loadTex('tex/', '\\documentclass{article}', () => undefined);
    expect(await tex.load('pdftex-pdflatex')).not.toBeNull();
    expect(tex.tree.read('/texmf/web2c/pdftex-pdflatex.fmt')).toEqual(module);
    expect(fetchMock.mock.calls.map(([url]) => url).filter((url) => /xetex/.test(url))).toEqual([]);
  });

  it('downloads Biber when the source or a finished pass asks for it', async () => {
    const files = ['bibtex.wasm', 'pdftex.wasm', 'pdftex-pdflatex.fmt.gz', 'biber.wasm'];
    const fetchMock = serve(files);
    const requests: string[] = [];
    let status = 200;
    class Request {
      status = 0;
      response = module.buffer;
      open(_method: string, url: string) {
        requests.push(url);
      }
      send() {
        this.status = status;
      }
      getResponseHeader() {
        return 'application/wasm';
      }
    }
    vi.stubGlobal('XMLHttpRequest', Request);
    const load = async (source: string) => {
      const tex = await loadTex('tex/', source, () => undefined);
      return (await tex.load('pdftex-pdflatex'))!.biber;
    };
    const fetched = () => fetchMock.mock.calls.some(([url]) => url === 'tex/biber.wasm');

    const plain = await load('\\documentclass{article}');
    expect(fetched()).toBe(false);
    expect(plain()).toBeInstanceOf(WebAssembly.Module);
    expect(plain()).toBe(plain());
    expect(requests).toEqual(['tex/biber.wasm']);

    const early = await load('\\usepackage{biblatex}');
    await vi.waitFor(() => expect(fetched()).toBe(true));
    await new Promise((resolve) => setTimeout(resolve));
    expect(early()).toBeInstanceOf(WebAssembly.Module);
    expect(requests).toHaveLength(1);

    status = 404;
    expect((await load('\\documentclass{article}'))()).toBeNull();
  });

  it('says that pdfTeX is missing, but fails without XeTeX', async () => {
    serve(['bibtex.wasm']);
    const tex = await loadTex('tex/', '\\documentclass{article}', () => undefined);
    expect(await tex.load('pdftex-pdflatex')).toBeNull();
    await expect(tex.load('pdflatex')).rejects.toBeInstanceOf(MissingFileError);
  });
});
