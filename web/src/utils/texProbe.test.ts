import { afterEach, describe, expect, it, vi } from 'vitest';

import { probeTexFiles } from './texProbe.ts';

const BASE = 'https://example.test/tex/';

function stubFetch(impl: (url: string, init: RequestInit) => Promise<Response>) {
  const fetchMock = vi.fn(impl);
  vi.stubGlobal('fetch', fetchMock);
  return fetchMock;
}

afterEach(() => {
  vi.unstubAllGlobals();
});

describe('probeTexFiles', () => {
  it('reports the files as available when the server has them', async () => {
    const fetchMock = stubFetch(async () =>
      new Response(null, { status: 200, headers: { 'content-type': 'application/wasm' } }),
    );
    await expect(probeTexFiles(BASE)).resolves.toBe('available');
    expect(fetchMock).toHaveBeenCalledWith(
      `${BASE}xetex.wasm`,
      expect.objectContaining({ method: 'HEAD' }),
    );
  });

  it.each([
    ['404', new Response(null, { status: 404 })],
    ['410', new Response(null, { status: 410 })],
    ['an HTML page for the missing file', new Response('<html></html>', { status: 200, headers: { 'content-type': 'text/html' } })],
  ])('reports missing files for %s', async (_, response) => {
    stubFetch(async () => response);
    await expect(probeTexFiles(BASE)).resolves.toBe('missing');
  });

  it.each([
    ['a 503', new Response(null, { status: 503 })],
    ['a 403', new Response(null, { status: 403 })],
  ])('reports unreachable for %s', async (_, response) => {
    stubFetch(async () => response);
    await expect(probeTexFiles(BASE)).resolves.toBe('unreachable');
  });

  it('reports unreachable when the network fails', async () => {
    stubFetch(async () => {
      throw new TypeError('Failed to fetch');
    });
    await expect(probeTexFiles(BASE)).resolves.toBe('unreachable');
  });

  it('gives up on a request that hangs', async () => {
    stubFetch(
      (_url, init) =>
        new Promise<Response>((_resolve, reject) => {
          init.signal?.addEventListener('abort', () => reject(new Error('aborted')));
        }),
    );
    await expect(probeTexFiles(BASE, 20)).resolves.toBe('unreachable');
  });
});
