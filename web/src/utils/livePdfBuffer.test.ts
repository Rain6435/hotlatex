import { describe, expect, it } from 'vitest';

import { getSampleTemplates } from '../templates/samples.ts';
import { LivePdfBuffer, countEofMarkers } from './livePdfBuffer.ts';
import { extractDocumentMetadata } from './metadata.ts';

const enc = new TextEncoder();
const dec = new TextDecoder();

describe('LivePdfBuffer', () => {
  it('counts %%EOF markers accurately', () => {
    expect(countEofMarkers(new Uint8Array(0))).toBe(0);
    expect(countEofMarkers(enc.encode('%PDF-2.0\n%%EOF\n'))).toBe(1);
    expect(
      countEofMarkers(enc.encode('%PDF-2.0\n%%EOF\nrev1\n%%EOF\nrev2\n%%EOF\n')),
    ).toBe(3);
  });

  it('appends incremental patches at baseOffset across capacity growth', () => {
    const buf = new LivePdfBuffer(1024);
    const rev0 = enc.encode('%PDF-2.0\n0 0 obj\n%%EOF\n');
    buf.reset(rev0);
    expect(buf.byteLength).toBe(rev0.byteLength);
    expect(buf.eofCount).toBe(1);

    let expected = dec.decode(rev0);
    for (let i = 1; i <= 5; i += 1) {
      const patch = enc.encode(`patch-${i}-${'x'.repeat(400)}\n%%EOF\n`);
      const baseOffset = buf.byteLength;
      buf.applyPatch(baseOffset, patch, false);
      expected += dec.decode(patch);
      expect(buf.eofCount).toBe(i + 1);
    }

    expect(dec.decode(buf.snapshot())).toBe(expected);
  });

  it('throws on mismatched baseOffset and resets cleanly on compaction', () => {
    const buf = new LivePdfBuffer();
    const rev0 = enc.encode('%PDF-2.0\n%%EOF\n');
    buf.reset(rev0);

    expect(() =>
      buf.applyPatch(rev0.byteLength + 5, enc.encode('bad\n%%EOF\n'), false),
    ).toThrow(/baseOffset mismatch/);

    const compacted = enc.encode('%PDF-2.0\ncompact\n%%EOF\n');
    buf.applyPatch(0, compacted, true);
    expect(buf.eofCount).toBe(1);
    expect(dec.decode(buf.snapshot())).toBe(dec.decode(compacted));
  });
});

describe('extractDocumentMetadata', () => {
  it('extracts title/author and supplies required PDF/A-4 & PDF/UA-2 fields', () => {
    const fixedDate = new Date('2026-12-26T12:34:56Z');
    const meta = extractDocumentMetadata(
      '\\title{Incremental \\textbf{LaTeX} Report}\n\\author{Jane Doe}\n',
      'Fallback Title',
      'Fallback Author',
      fixedDate,
    );

    expect(meta.title).toBe('Incremental LaTeX Report');
    expect(meta.author).toBe('Jane Doe');
    expect(meta.language).toBe('en-US');
    expect(meta.creationDate).toEqual({
      year: 2026,
      month: 12,
      day: 26,
      hour: 12,
      minute: 34,
      second: 56,
      utcOffsetMinutes: 0,
    });
  });

  it('falls back when title/author are absent', () => {
    const meta = extractDocumentMetadata('\\begin{document}\\end{document}', 'My Fallback');
    expect(meta.title).toBe('My Fallback');
    expect(meta.language).toBe('en-US');
  });
});

describe('SAMPLE_TEMPLATES', () => {
  it('provides all required templates, with a valid embedded RGB PNG for Accessible Report', () => {
    const templates = getSampleTemplates();
    expect(templates.map((t) => t.id)).toEqual([
      'academic-paper',
      'stress-50-pages',
      'accessible-report',
      'blank',
    ]);

    const stress = templates.find((t) => t.id === 'stress-50-pages')!;
    const newpageCount = (stress.source.match(/\\newpage/g) ?? []).length;
    expect(newpageCount).toBe(49);

    const accessible = templates.find((t) => t.id === 'accessible-report')!;
    expect(accessible.assets).toHaveLength(1);
    const png = accessible.assets[0]!.bytes;
    // PNG signature + IHDR + bit depth 8 + color type 2 (RGB, no alpha)
    expect(Array.from(png.subarray(0, 8))).toEqual([
      137, 80, 78, 71, 13, 10, 26, 10,
    ]);
    expect(dec.decode(png.subarray(12, 16))).toBe('IHDR');
    expect(png[24]).toBe(8);
    expect(png[25]).toBe(2);
  });

  it('resolves every citation and reference in the Academic Paper from its own files', () => {
    const paper = getSampleTemplates().find((t) => t.id === 'academic-paper')!;
    const keys = (source: string, pattern: RegExp) =>
      [...source.matchAll(pattern)].flatMap((m) => m[1]!.split(',').map((k) => k.trim()));

    expect(paper.assets.map((a) => a.path)).toEqual(['refs.bib']);
    const entries = keys(dec.decode(paper.assets[0]!.bytes), /^@\w+\{([^,]+),/gm);
    const cited = keys(paper.source, /\\cite\{([^}]+)\}/g);
    expect(cited.length).toBeGreaterThan(0);
    expect(cited.filter((key) => !entries.includes(key))).toEqual([]);

    const labels = keys(paper.source, /\\label\{([^}]+)\}/g);
    const used = keys(paper.source, /\\(?:eq)?ref\{([^}]+)\}/g);
    expect(used.filter((key) => !labels.includes(key))).toEqual([]);
  });
});
