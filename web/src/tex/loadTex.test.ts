import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { fetchWithRetries, MissingFileError } from './loadTex.ts';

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
