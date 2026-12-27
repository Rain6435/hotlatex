import type { Utf8EditDelta } from '../types/protocol.ts';

const textEncoder = new TextEncoder();

function isHighSurrogate(codeUnit: number): boolean {
  return codeUnit >= 0xd800 && codeUnit <= 0xdbff;
}

function isLowSurrogate(codeUnit: number): boolean {
  return codeUnit >= 0xdc00 && codeUnit <= 0xdfff;
}

/**
 * Returns the exact UTF-8 byte length of a JavaScript UTF-16 string.
 */
export function utf8ByteLength(text: string): number {
  return textEncoder.encode(text).byteLength;
}

/**
 * Clamps a UTF-16 code-unit offset to `[0, text.length]`, snapping backwards if
 * it lands in the middle of a valid surrogate pair.
 */
export function clampUtf16OffsetToBoundary(
  text: string,
  utf16Offset: number,
): number {
  const clamped = Math.max(0, Math.min(text.length, Math.trunc(utf16Offset)));
  if (
    clamped > 0 &&
    clamped < text.length &&
    isLowSurrogate(text.charCodeAt(clamped)) &&
    isHighSurrogate(text.charCodeAt(clamped - 1))
  ) {
    return clamped - 1;
  }
  return clamped;
}

/**
 * Converts a UTF-16 code-unit offset in `text` to the corresponding UTF-8 byte offset.
 *
 * Handles ASCII (1 byte), Latin/Greek/Cyrillic (2 bytes), BMP symbols/CJK (3 bytes),
 * astral-plane surrogate pairs such as emoji & math bold letters (4 bytes), and CRLF.
 * Lone surrogates map to the 3-byte UTF-8 replacement character U+FFFD, matching `TextEncoder`.
 * If `utf16Offset` lands between a valid high and low surrogate pair, it snaps to the start
 * of that code point so a UTF-8 offset never splits a scalar value.
 */
export function utf16OffsetToUtf8ByteOffset(
  text: string,
  utf16Offset: number,
): number {
  const limit = clampUtf16OffsetToBoundary(text, utf16Offset);
  let bytes = 0;

  for (let i = 0; i < limit; ) {
    const code = text.charCodeAt(i);
    if (code <= 0x7f) {
      bytes += 1;
      i += 1;
    } else if (code <= 0x7ff) {
      bytes += 2;
      i += 1;
    } else if (
      isHighSurrogate(code) &&
      i + 1 < text.length &&
      isLowSurrogate(text.charCodeAt(i + 1))
    ) {
      // Valid surrogate pair encodes one 4-byte UTF-8 scalar value.
      bytes += 4;
      i += 2;
    } else {
      // BMP character or lone surrogate (encoded as U+FFFD by TextEncoder).
      bytes += 3;
      i += 1;
    }
  }

  return bytes;
}

/**
 * Converts a UTF-8 byte offset in `text` back to a UTF-16 code-unit offset.
 *
 * Clamps cleanly to `[0, text.length]`. If `utf8ByteOffset` falls inside a multi-byte
 * UTF-8 sequence, returns the start of that Unicode scalar value.
 */
export function utf8ByteOffsetToUtf16Offset(
  text: string,
  utf8ByteOffset: number,
): number {
  if (utf8ByteOffset <= 0) {
    return 0;
  }

  let bytes = 0;
  let i = 0;

  while (i < text.length) {
    const code = text.charCodeAt(i);
    let charBytes: number;
    let charUnits: number;

    if (code <= 0x7f) {
      charBytes = 1;
      charUnits = 1;
    } else if (code <= 0x7ff) {
      charBytes = 2;
      charUnits = 1;
    } else if (
      isHighSurrogate(code) &&
      i + 1 < text.length &&
      isLowSurrogate(text.charCodeAt(i + 1))
    ) {
      charBytes = 4;
      charUnits = 2;
    } else {
      charBytes = 3;
      charUnits = 1;
    }

    if (bytes + charBytes > utf8ByteOffset) {
      return i;
    }
    bytes += charBytes;
    i += charUnits;
  }

  return text.length;
}

/**
 * Converts a UTF-16 `[fromUtf16, toUtf16)` range in `text` to a UTF-8 `[startByte, endByte)` range.
 */
export function utf16RangeToUtf8Range(
  text: string,
  fromUtf16: number,
  toUtf16: number,
): { startByte: number; endByte: number } {
  const safeFrom = Math.min(fromUtf16, toUtf16);
  const safeTo = Math.max(fromUtf16, toUtf16);
  const startByte = utf16OffsetToUtf8ByteOffset(text, safeFrom);
  const endByte = utf16OffsetToUtf8ByteOffset(text, safeTo);
  return { startByte, endByte };
}

/**
 * Converts a 0-based UTF-16 column inside a single line to a 0-based UTF-8 byte column.
 */
export function lineColUtf16ToUtf8Col(
  lineText: string,
  colUtf16: number,
): number {
  return utf16OffsetToUtf8ByteOffset(lineText, colUtf16);
}

/**
 * Computes the minimal single-span UTF-8 byte edit transforming `oldText` into `newText`.
 *
 * Returns `null` when both strings are identical. Guarantees that neither the prefix
 * nor the suffix splits a valid UTF-16 surrogate pair (e.g. replacing `😀` with `😁`,
 * which share the high surrogate `0xD83D`).
 */
export function computeMinimalUtf8Edit(
  oldText: string,
  newText: string,
): Utf8EditDelta | null {
  if (oldText === newText) {
    return null;
  }

  const oldLen = oldText.length;
  const newLen = newText.length;

  let prefix = 0;
  const maxPrefix = Math.min(oldLen, newLen);
  while (
    prefix < maxPrefix &&
    oldText.charCodeAt(prefix) === newText.charCodeAt(prefix)
  ) {
    prefix += 1;
  }

  // Never split a valid surrogate pair at the end of the shared prefix.
  if (
    prefix > 0 &&
    ((prefix < oldLen &&
      isLowSurrogate(oldText.charCodeAt(prefix)) &&
      isHighSurrogate(oldText.charCodeAt(prefix - 1))) ||
      (prefix < newLen &&
        isLowSurrogate(newText.charCodeAt(prefix)) &&
        isHighSurrogate(newText.charCodeAt(prefix - 1))))
  ) {
    prefix -= 1;
  }

  let oldEnd = oldLen;
  let newEnd = newLen;
  while (
    oldEnd > prefix &&
    newEnd > prefix &&
    oldText.charCodeAt(oldEnd - 1) === newText.charCodeAt(newEnd - 1)
  ) {
    oldEnd -= 1;
    newEnd -= 1;
  }

  // Never split a valid surrogate pair at the start of the shared suffix.
  if (
    (oldEnd > prefix &&
      oldEnd < oldLen &&
      isHighSurrogate(oldText.charCodeAt(oldEnd - 1)) &&
      isLowSurrogate(oldText.charCodeAt(oldEnd))) ||
    (newEnd > prefix &&
      newEnd < newLen &&
      isHighSurrogate(newText.charCodeAt(newEnd - 1)) &&
      isLowSurrogate(newText.charCodeAt(newEnd)))
  ) {
    oldEnd += 1;
    newEnd += 1;
  }

  const startByte = utf16OffsetToUtf8ByteOffset(oldText, prefix);
  const endByte = utf16OffsetToUtf8ByteOffset(oldText, oldEnd);
  const replacement = newText.slice(prefix, newEnd);

  return { startByte, endByte, replacement };
}

/** Returns the edit that turns `before` into `after`, or `null` if they are the same. */
export function editBetween(before: string, after: string): Utf8EditDelta | null {
  if (before === after) {
    return null;
  }
  const limit = Math.min(before.length, after.length);
  let start = 0;
  while (start < limit && before[start] === after[start]) {
    start += 1;
  }
  start = clampUtf16OffsetToBoundary(before, start);
  let end = 0;
  while (end < limit - start && before.at(-1 - end) === after.at(-1 - end)) {
    end += 1;
  }
  // A surrogate pair must not be split at the end either.
  if (end > 0 && isLowSurrogate(before.charCodeAt(before.length - end))) {
    end -= 1;
  }
  return {
    startByte: utf8ByteLength(before.slice(0, start)),
    endByte: utf8ByteLength(before.slice(0, before.length - end)),
    replacement: after.slice(start, after.length - end),
  };
}
