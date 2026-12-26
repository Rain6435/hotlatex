const EOF_MARKER = [0x25, 0x25, 0x45, 0x4f, 0x46] as const; // "%%EOF"

/**
 * Counts occurrences of the ISO 32000-2 `%%EOF` marker in raw PDF bytes.
 */
export function countEofMarkers(bytes: Uint8Array): number {
  if (bytes.byteLength < EOF_MARKER.length) {
    return 0;
  }

  let count = 0;
  const limit = bytes.byteLength - EOF_MARKER.length;
  for (let i = 0; i <= limit; i += 1) {
    if (
      bytes[i] === EOF_MARKER[0] &&
      bytes[i + 1] === EOF_MARKER[1] &&
      bytes[i + 2] === EOF_MARKER[2] &&
      bytes[i + 3] === EOF_MARKER[3] &&
      bytes[i + 4] === EOF_MARKER[4]
    ) {
      count += 1;
      i += EOF_MARKER.length - 1;
    }
  }
  return count;
}

/**
 * Append-only growable in-memory PDF buffer proving zero-rewrite incremental updates
 * in the Web Worker. Each incoming ISO 32000-2 §7.5.6 patch is copied directly at
 * `baseOffset` without reallocating/rewriting prior revisions on every edit.
 */
export class LivePdfBuffer {
  private backing: Uint8Array;
  private length = 0;
  private revisionsEofCount = 0;

  constructor(initialCapacity = 64 * 1024) {
    this.backing = new Uint8Array(Math.max(1024, initialCapacity));
  }

  get byteLength(): number {
    return this.length;
  }

  get capacity(): number {
    return this.backing.byteLength;
  }

  get eofCount(): number {
    return this.revisionsEofCount;
  }

  /**
   * Replaces the session PDF with Revision 0 (or a compacted PDF).
   */
  reset(initialBytes: Uint8Array): void {
    this.ensureCapacity(initialBytes.byteLength);
    this.backing.set(initialBytes, 0);
    this.length = initialBytes.byteLength;
    this.revisionsEofCount = countEofMarkers(initialBytes);
  }

  /**
   * Appends an incremental patch at `baseOffset`, or replaces the buffer if `compacted` is true.
   */
  applyPatch(
    baseOffset: number,
    patchBytes: Uint8Array,
    compacted: boolean,
  ): void {
    if (compacted) {
      this.reset(patchBytes);
      return;
    }

    if (patchBytes.byteLength === 0) {
      return;
    }

    if (baseOffset !== this.length) {
      throw new Error(
        `Incremental patch baseOffset mismatch: expected ${this.length}, got ${baseOffset}`,
      );
    }

    const nextLength = this.length + patchBytes.byteLength;
    this.ensureCapacity(nextLength);
    this.backing.set(patchBytes, baseOffset);
    this.length = nextLength;
    this.revisionsEofCount += countEofMarkers(patchBytes);
  }

  /**
   * Returns a standalone tightly-sized copy safe for zero-copy `postMessage` transfer.
   */
  snapshot(): Uint8Array {
    return this.backing.slice(0, this.length);
  }

  private ensureCapacity(required: number): void {
    if (required <= this.backing.byteLength) {
      return;
    }
    let nextCap = Math.max(1024, this.backing.byteLength);
    while (nextCap < required) {
      nextCap *= 2;
    }
    const grown = new Uint8Array(nextCap);
    if (this.length > 0) {
      grown.set(this.backing.subarray(0, this.length), 0);
    }
    this.backing = grown;
  }
}
