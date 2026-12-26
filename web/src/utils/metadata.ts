import type { WasmExportMetadata, WasmPdfDate } from '../types/protocol.ts';

function extractBracedCommand(source: string, command: string): string | null {
  const needle = `\\${command}{`;
  const startIdx = source.indexOf(needle);
  if (startIdx === -1) {
    return null;
  }

  let cursor = startIdx + needle.length;
  let depth = 1;
  let out = '';

  while (cursor < source.length && depth > 0) {
    const ch = source[cursor];
    if (ch === '\\' && cursor + 1 < source.length) {
      const next = source[cursor + 1];
      if (next === '{' || next === '}' || next === '\\') {
        out += next === '\\' ? ' ' : next;
        cursor += 2;
        continue;
      }
      // Strip simple formatting macro names while keeping braced text.
      let cmdEnd = cursor + 1;
      while (cmdEnd < source.length && /[A-Za-z]/.test(source[cmdEnd] ?? '')) {
        cmdEnd += 1;
      }
      if (cmdEnd === cursor + 1) {
        out += next;
        cursor += 2;
      } else {
        cursor = cmdEnd;
      }
      continue;
    }

    if (ch === '{') {
      depth += 1;
    } else if (ch === '}') {
      depth -= 1;
      if (depth === 0) {
        break;
      }
    } else if (ch !== undefined) {
      out += ch;
    }
    cursor += 1;
  }

  const normalized = out.replace(/\s+/g, ' ').trim();
  return normalized.length > 0 ? normalized : null;
}

function nowAsPdfDate(date: Date = new Date()): WasmPdfDate {
  return {
    year: date.getUTCFullYear(),
    month: date.getUTCMonth() + 1,
    day: date.getUTCDate(),
    hour: date.getUTCHours(),
    minute: date.getUTCMinutes(),
    second: date.getUTCSeconds(),
    utcOffsetMinutes: 0,
  };
}

/**
 * Extracts title/author metadata from LaTeX source and fills PDF/A-4 + PDF/UA-2
 * required fields (`title`, `language`, `creator`, `creationDate`, `modDate`).
 */
export function extractDocumentMetadata(
  source: string,
  fallbackTitle: string,
  fallbackAuthor = 'hotlatex User',
  now: Date = new Date(),
): WasmExportMetadata {
  const title = extractBracedCommand(source, 'title') ?? fallbackTitle;
  const author = extractBracedCommand(source, 'author') ?? fallbackAuthor;
  const timestamp = nowAsPdfDate(now);

  return {
    title,
    author,
    subject: 'Generated incrementally with hotlatex in WebAssembly',
    keywords: ['latex', 'pdf-2.0', 'incremental', 'hotlatex', 'wasm'],
    language: 'en-US',
    creator: 'hotlatex web',
    creationDate: timestamp,
    modDate: timestamp,
  };
}
