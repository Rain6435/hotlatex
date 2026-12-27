import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { isTexAvailable } from './loadTex.ts';

const wasm = () => new Response(null, { headers: { 'content-type': 'application/wasm' } });

describe('isTexAvailable', () => {
  beforeEach(() => {
    vi.useFakeTimers();
  });

  afterEach(() => {
    vi.useRealTimers();
    vi.unstubAllGlobals();
  });

  const run = async (fetchMock: typeof fetch): Promise<boolean> => {
    vi.stubGlobal('fetch', fetchMock);
    const result = isTexAvailable('tex/');
    await vi.runAllTimersAsync();
    return result;
  };

  it('tries again after a dropped connection', async () => {
    const fetchMock = vi.fn().mockRejectedValueOnce(new TypeError('failed')).mockResolvedValue(wasm());
    expect(await run(fetchMock)).toBe(true);
    expect(fetchMock).toHaveBeenCalledTimes(2);
  });

  it('tries again after a stalled connection', async () => {
    const stalled = (_url: unknown, init?: RequestInit) =>
      new Promise<Response>((_resolve, reject) => {
        init?.signal?.addEventListener('abort', () => reject(init.signal?.reason));
      });
    const fetchMock = vi.fn(stalled).mockImplementationOnce(stalled).mockResolvedValue(wasm());
    expect(await run(fetchMock)).toBe(true);
    expect(fetchMock).toHaveBeenCalledTimes(2);
  });

  it('accepts a missing file at once', async () => {
    const fetchMock = vi.fn().mockResolvedValue(new Response(null, { status: 404 }));
    expect(await run(fetchMock)).toBe(false);
    expect(fetchMock).toHaveBeenCalledTimes(1);
  });

  it('gives up in the end', async () => {
    const fetchMock = vi.fn().mockRejectedValue(new TypeError('failed'));
    expect(await run(fetchMock)).toBe(false);
    expect(fetchMock).toHaveBeenCalledTimes(3);
  });
});
