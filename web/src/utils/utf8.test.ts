import { describe, expect, it } from 'vitest';

import {
  computeMinimalUtf8Edit,
  lineColUtf16ToUtf8Col,
  utf16OffsetToUtf8ByteOffset,
  utf16RangeToUtf8Range,
  utf8ByteLength,
  utf8ByteOffsetToUtf16Offset,
} from './utf8.ts';

const encoder = new TextEncoder();
const decoder = new TextDecoder();

function applyUtf8Edit(
  source: string,
  startByte: number,
  endByte: number,
  replacement: string,
): string {
  const bytes = encoder.encode(source);
  const replBytes = encoder.encode(replacement);
  const out = new Uint8Array(
    startByte + replBytes.byteLength + (bytes.byteLength - endByte),
  );
  out.set(bytes.subarray(0, startByte), 0);
  out.set(replBytes, startByte);
  out.set(bytes.subarray(endByte), startByte + replBytes.byteLength);
  return decoder.decode(out);
}

describe('utf16OffsetToUtf8ByteOffset', () => {
  it('handles empty string and pure ASCII', () => {
    expect(utf16OffsetToUtf8ByteOffset('', 0)).toBe(0);
    expect(utf16OffsetToUtf8ByteOffset('', 5)).toBe(0);
    expect(utf16OffsetToUtf8ByteOffset('hello world', -3)).toBe(0);
    expect(utf16OffsetToUtf8ByteOffset('hello world', 5)).toBe(5);
    expect(utf16OffsetToUtf8ByteOffset('hello world', 99)).toBe(11);
  });

  it('matches TextEncoder across Greek, math symbols, CJK, emoji, and CRLF', () => {
    const samples = [
      '\\section{Intro} α + β = γ, ΣΩλ',
      '∑_{i=1}^n ∫_0^1 f(x) dx ≤ ∞ ≠ 0 → π',
      '中文排版测试 — 日本語テスト',
      'Emoji 🚀🧪 math 𝔸 and family 👨‍👩‍👧‍👦 end',
      'Line1\r\nαβγ\r\n中文\r\n🚀\r\nEnd',
    ];

    for (const sample of samples) {
      for (let i = 0; i <= sample.length; i += 1) {
        const expected = utf16OffsetToUtf8ByteOffset(sample, i);
        // If i lands between a valid surrogate pair, it must snap backward to i - 1.
        const isMidPair =
          i > 0 &&
          i < sample.length &&
          sample.charCodeAt(i - 1) >= 0xd800 &&
          sample.charCodeAt(i - 1) <= 0xdbff &&
          sample.charCodeAt(i) >= 0xdc00 &&
          sample.charCodeAt(i) <= 0xdfff;

        const safeIndex = isMidPair ? i - 1 : i;
        const reference = encoder.encode(sample.slice(0, safeIndex)).byteLength;
        expect(expected).toBe(reference);

        if (!isMidPair) {
          expect(utf8ByteOffsetToUtf16Offset(sample, expected)).toBe(i);
        }
      }
    }
  });

  it('snaps safely when landing inside a multi-byte UTF-8 sequence', () => {
    const text = 'A🚀B';
    // 'A' = byte 0, '🚀' = bytes 1..5, 'B' = byte 5
    expect(utf8ByteOffsetToUtf16Offset(text, 0)).toBe(0);
    expect(utf8ByteOffsetToUtf16Offset(text, 1)).toBe(1);
    expect(utf8ByteOffsetToUtf16Offset(text, 2)).toBe(1);
    expect(utf8ByteOffsetToUtf16Offset(text, 4)).toBe(1);
    expect(utf8ByteOffsetToUtf16Offset(text, 5)).toBe(3);
    expect(utf8ByteOffsetToUtf16Offset(text, 99)).toBe(4);
  });

  it('computes utf16RangeToUtf8Range and lineColUtf16ToUtf8Col accurately', () => {
    const line = '🚀 αβ 中文 end';
    // '🚀' (2 utf16, 4 utf8), ' ' (1,1), 'αβ' (2,4), ' ' (1,1), '中文' (2,6)
    expect(lineColUtf16ToUtf8Col(line, 0)).toBe(0);
    expect(lineColUtf16ToUtf8Col(line, 2)).toBe(4);
    expect(lineColUtf16ToUtf8Col(line, 5)).toBe(9);
    expect(lineColUtf16ToUtf8Col(line, 8)).toBe(16);

    const range = utf16RangeToUtf8Range(line, 3, 5);
    expect(range).toEqual({ startByte: 5, endByte: 9 });
    expect(applyUtf8Edit(line, range.startByte, range.endByte, 'γ')).toBe(
      '🚀 γ 中文 end',
    );
  });

  it('handles CRLF byte offsets accurately', () => {
    const text = 'a\r\nb\r\nc';
    expect(utf8ByteLength(text)).toBe(7);
    expect(utf16OffsetToUtf8ByteOffset(text, 1)).toBe(1);
    expect(utf16OffsetToUtf8ByteOffset(text, 2)).toBe(2);
    expect(utf16OffsetToUtf8ByteOffset(text, 3)).toBe(3);
    expect(utf16OffsetToUtf8ByteOffset(text, 6)).toBe(6);
  });
});

describe('computeMinimalUtf8Edit', () => {
  it('returns null when strings are equal', () => {
    expect(computeMinimalUtf8Edit('same 🚀 αβ 中文', 'same 🚀 αβ 中文')).toBeNull();
  });

  it('handles insert, delete, and replace across multi-byte Unicode & CRLF', () => {
    const cases: Array<[string, string]> = [
      ['', 'hello'],
      ['hello', ''],
      ['hello world', 'hello hotlatex world'],
      ['prefix αβγ suffix', 'prefix δεζ suffix'],
      ['中文排版测试', '中文增量排版测试'],
      ['line1\r\nline2\r\n', 'line1\r\nUPDATED\r\n'],
      ['before 🚀 after', 'before 🧪 after'],
      // Shared high surrogate 0xD83D — MUST NOT split surrogate pair!
      ['test 😀 done', 'test 😁 done'],
      ['😀😁', '😀😂'],
      ['👨‍👩‍👧‍👦 ok', '👩‍💻 ok'],
    ];

    for (const [oldText, newText] of cases) {
      const delta = computeMinimalUtf8Edit(oldText, newText);
      expect(delta).not.toBeNull();
      const rebuilt = applyUtf8Edit(
        oldText,
        delta!.startByte,
        delta!.endByte,
        delta!.replacement,
      );
      expect(rebuilt).toBe(newText);
      // Verify replacement never starts or ends with a lone surrogate.
      if (delta!.replacement.length > 0) {
        const first = delta!.replacement.charCodeAt(0);
        const last = delta!.replacement.charCodeAt(
          delta!.replacement.length - 1,
        );
        expect(first >= 0xdc00 && first <= 0xdfff).toBe(false);
        expect(last >= 0xd800 && last <= 0xdbff).toBe(false);
      }
    }
  });
});

describe('computeMinimalUtf8Edit with random edits', () => {
  // Seeded so that a failure can be reproduced.
  let seed = 12345;
  const random = (n: number): number => {
    seed = (seed * 1103515245 + 12345) & 0x7fffffff;
    return seed % n;
  };
  const pieces = ['a', ' ', '\n', '\\', 'é', 'α', '中', '😀', '👨‍👩‍👧', '🚀', '\r\n'];
  const randomText = (len: number): string =>
    Array.from({ length: len }, () => pieces[random(pieces.length)]).join('');

  it('turns the old text into the new text, on code point boundaries', () => {
    for (let round = 0; round < 2000; round += 1) {
      const before = randomText(random(12));
      // Several edits in a row, as typing does before the worker catches up.
      let after = before;
      for (let k = 1 + random(4); k > 0; k -= 1) {
        // Edit by code points, so that the text never gets a lone surrogate.
        const chars = Array.from(after);
        const at = random(chars.length + 1);
        const cut = random(4);
        const insert = randomText(random(4));
        after = chars.slice(0, at).join('') + insert + chars.slice(at + cut).join('');
      }
      const delta = computeMinimalUtf8Edit(before, after);
      if (before === after) {
        expect(delta).toBeNull();
        continue;
      }
      const edit = delta!;
      expect(applyUtf8Edit(before, edit.startByte, edit.endByte, edit.replacement), `${JSON.stringify([before, after])}`).toBe(after);
      // Offsets must not fall inside a UTF-8 sequence.
      const bytes = encoder.encode(before);
      for (const offset of [edit.startByte, edit.endByte]) {
        if (offset < bytes.byteLength) {
          expect((bytes[offset]! & 0xc0) === 0x80, JSON.stringify([before, after])).toBe(false);
        }
      }
    }
  });
});
