/**
 * What the server said about the full LaTeX files. `missing` is an answer: retrying gives the same
 * one. `unreachable` is no answer, so the question should be asked again later.
 */
export type TexFilesAnswer = 'available' | 'missing' | 'unreachable';

/** Asks whether the files made by `tools/xetex-wasm` are hosted at `baseUrl`. Never throws. */
export async function probeTexFiles(baseUrl: string, timeoutMs = 10_000): Promise<TexFilesAnswer> {
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), timeoutMs);
  try {
    const response = await fetch(`${baseUrl}xetex.wasm`, {
      method: 'HEAD',
      signal: controller.signal,
    });
    if (response.status === 404 || response.status === 410) {
      return 'missing';
    }
    if (!response.ok) {
      return 'unreachable';
    }
    // Servers of single-page apps answer with their HTML page for missing files.
    return response.headers.get('content-type')?.includes('html') ? 'missing' : 'available';
  } catch {
    return 'unreachable';
  } finally {
    clearTimeout(timer);
  }
}
