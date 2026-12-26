const CRC_TABLE = (() => {
  const table = new Uint32Array(256);
  for (let n = 0; n < 256; n += 1) {
    let c = n;
    for (let k = 0; k < 8; k += 1) {
      c = (c & 1) !== 0 ? 0xedb88320 ^ (c >>> 1) : c >>> 1;
    }
    table[n] = c >>> 0;
  }
  return table;
})();

function crc32(bytes: Uint8Array): number {
  let c = 0xffffffff;
  for (let i = 0; i < bytes.byteLength; i += 1) {
    const idx = (c ^ (bytes[i] ?? 0)) & 0xff;
    c = (CRC_TABLE[idx] ?? 0) ^ (c >>> 8);
  }
  return (c ^ 0xffffffff) >>> 0;
}

function adler32(bytes: Uint8Array): number {
  let a = 1;
  let b = 0;
  const mod = 65521;
  for (let i = 0; i < bytes.byteLength; i += 1) {
    a = (a + (bytes[i] ?? 0)) % mod;
    b = (b + a) % mod;
  }
  return ((b << 16) | a) >>> 0;
}

function writeU32Be(target: Uint8Array, offset: number, value: number): void {
  target[offset] = (value >>> 24) & 0xff;
  target[offset + 1] = (value >>> 16) & 0xff;
  target[offset + 2] = (value >>> 8) & 0xff;
  target[offset + 3] = value & 0xff;
}

function buildPngChunk(type: string, data: Uint8Array): Uint8Array {
  const out = new Uint8Array(12 + data.byteLength);
  writeU32Be(out, 0, data.byteLength);
  for (let i = 0; i < 4; i += 1) {
    out[4 + i] = type.charCodeAt(i);
  }
  out.set(data, 8);
  const crc = crc32(out.subarray(4, 8 + data.byteLength));
  writeU32Be(out, 8 + data.byteLength, crc);
  return out;
}

function zlibStore(raw: Uint8Array): Uint8Array {
  const maxBlock = 65535;
  const numBlocks = Math.max(1, Math.ceil(raw.byteLength / maxBlock));
  const out = new Uint8Array(2 + raw.byteLength + numBlocks * 5 + 4);
  // zlib header: CMF=0x78 (deflate, 32K window), FLG=0x01 (FCHECK passes, no dict, fastest)
  out[0] = 0x78;
  out[1] = 0x01;

  let srcPos = 0;
  let dstPos = 2;
  for (let b = 0; b < numBlocks; b += 1) {
    const remaining = raw.byteLength - srcPos;
    const len = Math.min(maxBlock, remaining);
    const isFinal = b === numBlocks - 1 ? 1 : 0;
    const nlen = (~len) & 0xffff;

    out[dstPos] = isFinal;
    out[dstPos + 1] = len & 0xff;
    out[dstPos + 2] = (len >>> 8) & 0xff;
    out[dstPos + 3] = nlen & 0xff;
    out[dstPos + 4] = (nlen >>> 8) & 0xff;
    dstPos += 5;

    if (len > 0) {
      out.set(raw.subarray(srcPos, srcPos + len), dstPos);
      srcPos += len;
      dstPos += len;
    }
  }

  writeU32Be(out, dstPos, adler32(raw));
  return out;
}

function encodeRgbPng(width: number, height: number, rgb: Uint8Array): Uint8Array {
  const stride = width * 3;
  const raw = new Uint8Array((stride + 1) * height);
  for (let y = 0; y < height; y += 1) {
    const rowStart = y * (stride + 1);
    raw[rowStart] = 0; // filter type: None
    raw.set(rgb.subarray(y * stride, (y + 1) * stride), rowStart + 1);
  }

  const signature = new Uint8Array([137, 80, 78, 71, 13, 10, 26, 10]);

  const ihdr = new Uint8Array(13);
  writeU32Be(ihdr, 0, width);
  writeU32Be(ihdr, 4, height);
  ihdr[8] = 8; // bit depth
  ihdr[9] = 2; // color type: RGB (no alpha for strict PDF/A-4 compatibility)
  ihdr[10] = 0; // compression
  ihdr[11] = 0; // filter
  ihdr[12] = 0; // interlace

  const idat = zlibStore(raw);

  const chunks = [
    signature,
    buildPngChunk('IHDR', ihdr),
    buildPngChunk('IDAT', idat),
    buildPngChunk('IEND', new Uint8Array(0)),
  ];

  const totalLen = chunks.reduce((acc, c) => acc + c.byteLength, 0);
  const png = new Uint8Array(totalLen);
  let offset = 0;
  for (const chunk of chunks) {
    png.set(chunk, offset);
    offset += chunk.byteLength;
  }
  return png;
}

let cachedPng: Uint8Array | null = null;

/**
 * Generates a crisp, self-contained 320x120 8-bit RGB PNG depicting the
 * hotlatex incremental pipeline (`VFS -> Scene -> R*-Tree -> PDF Patch -> Canvas`).
 */
export function getArchitectureDiagramPng(): Uint8Array {
  if (cachedPng) {
    return cachedPng;
  }

  const width = 320;
  const height = 120;
  const rgb = new Uint8Array(width * height * 3);

  const setPixel = (x: number, y: number, r: number, g: number, b: number) => {
    if (x < 0 || x >= width || y < 0 || y >= height) {
      return;
    }
    const idx = (y * width + x) * 3;
    rgb[idx] = r;
    rgb[idx + 1] = g;
    rgb[idx + 2] = b;
  };

  const fillRect = (
    x0: number,
    y0: number,
    w: number,
    h: number,
    r: number,
    g: number,
    b: number,
  ) => {
    for (let y = y0; y < y0 + h; y += 1) {
      for (let x = x0; x < x0 + w; x += 1) {
        setPixel(x, y, r, g, b);
      }
    }
  };

  const strokeRect = (
    x0: number,
    y0: number,
    w: number,
    h: number,
    r: number,
    g: number,
    b: number,
  ) => {
    fillRect(x0, y0, w, 2, r, g, b);
    fillRect(x0, y0 + h - 2, w, 2, r, g, b);
    fillRect(x0, y0, 2, h, r, g, b);
    fillRect(x0 + w - 2, y0, 2, h, r, g, b);
  };

  // Subtle light slate background with border
  fillRect(0, 0, width, height, 246, 248, 252);
  strokeRect(0, 0, width, height, 203, 213, 225);

  // Subtle grid lines
  for (let gx = 20; gx < width; gx += 20) {
    for (let gy = 2; gy < height - 2; gy += 4) {
      setPixel(gx, gy, 226, 232, 240);
    }
  }
  for (let gy = 20; gy < height; gy += 20) {
    for (let gx = 2; gx < width - 2; gx += 4) {
      setPixel(gx, gy, 226, 232, 240);
    }
  }

  // Four pipeline stage blocks
  const blocks = [
    { x: 16, y: 34, w: 58, h: 52, fill: [14, 116, 144], accent: [34, 211, 238] },
    { x: 92, y: 34, w: 58, h: 52, fill: [30, 64, 175], accent: [96, 165, 250] },
    { x: 168, y: 34, w: 58, h: 52, fill: [180, 83, 9], accent: [251, 191, 36] },
    { x: 244, y: 34, w: 58, h: 52, fill: [6, 95, 70], accent: [52, 211, 153] },
  ] as const;

  for (const b of blocks) {
    // Drop shadow
    fillRect(b.x + 2, b.y + 3, b.w, b.h, 210, 218, 229);
    // Card body
    fillRect(b.x, b.y, b.w, b.h, 255, 255, 255);
    strokeRect(b.x, b.y, b.w, b.h, b.fill[0], b.fill[1], b.fill[2]);
    // Header stripe
    fillRect(b.x + 2, b.y + 2, b.w - 4, 12, b.fill[0], b.fill[1], b.fill[2]);
    // Accent bar inside card
    fillRect(b.x + 8, b.y + 24, b.w - 16, 5, b.accent[0], b.accent[1], b.accent[2]);
    fillRect(b.x + 8, b.y + 34, b.w - 26, 4, 148, 163, 184);
    fillRect(b.x + 8, b.y + 41, b.w - 18, 4, 203, 213, 225);
  }

  // Connecting arrows between blocks
  for (let i = 0; i < 3; i += 1) {
    const startX = (blocks[i]?.x ?? 0) + (blocks[i]?.w ?? 0) + 1;
    const endX = (blocks[i + 1]?.x ?? 0) - 2;
    const cy = 60;
    fillRect(startX, cy - 1, endX - startX, 3, 71, 85, 105);
    // Arrow head
    for (let dx = 0; dx < 5; dx += 1) {
      for (let dy = -dx; dy <= dx; dy += 1) {
        setPixel(endX - dx, cy + dy, 71, 85, 105);
      }
    }
  }

  // Top timeline bar symbolizing sub-20ms incremental patch
  fillRect(16, 14, 286, 6, 226, 232, 240);
  fillRect(16, 14, 62, 6, 14, 165, 233);
  fillRect(82, 14, 48, 6, 245, 158, 11);
  fillRect(134, 14, 26, 6, 16, 185, 129);

  // Bottom legend dots
  const dotColors = [
    [14, 116, 144],
    [30, 64, 175],
    [180, 83, 9],
    [6, 95, 70],
  ] as const;
  for (let i = 0; i < dotColors.length; i += 1) {
    const c = dotColors[i];
    if (!c) continue;
    const x = 40 + i * 76;
    fillRect(x, 100, 10, 6, c[0], c[1], c[2]);
    fillRect(x + 14, 102, 28, 3, 148, 163, 184);
  }

  cachedPng = encodeRgbPng(width, height, rgb);
  return cachedPng;
}
