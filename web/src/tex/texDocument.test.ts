import { describe, expect, it } from 'vitest';

import type { TexInstallation } from './loadTex.ts';
import { readTexFile, withoutPdfOutput } from './texDocument.ts';
import { TexTree } from './texTree.ts';

const bytes = (text: string): Uint8Array => new TextEncoder().encode(text);
const text = (content: Uint8Array): string => new TextDecoder().decode(content);

describe('withoutPdfOutput', () => {
  it('blanks out the command and keeps all offsets', () => {
    const source = bytes('% é\n\\pdfoutput=1\n\\documentclass{article}');
    const result = withoutPdfOutput(source);
    expect(text(result)).toBe(`% é\n${' '.repeat(12)}\n\\documentclass{article}`);
    expect(text(source)).toContain('\\pdfoutput=1');
    const question = bytes('\\ifnum\\pdfoutput=1 a\\fi');
    expect(withoutPdfOutput(question)).toBe(question);
  });

  it('returns other sources unchanged', () => {
    const source = bytes('\\documentclass{article}');
    expect(withoutPdfOutput(source)).toBe(source);
  });
});

describe('readTexFile', () => {
  it('reads files of the project and of the tree', () => {
    const tree = new TexTree({ blobs: [], needs: {}, directories: {} }, () => new Uint8Array());
    tree.add('/texmf/fonts/cmr10.pfb', bytes('font'));
    const installation = { tree } as TexInstallation;
    const assets = [{ path: 'figs/a.png', bytes: bytes('picture') }];
    expect(text(readTexFile(installation, assets, 'texmf/fonts/cmr10.pfb')!)).toBe('font');
    expect(text(readTexFile(installation, assets, 'work/figs/a.png')!)).toBe('picture');
    expect(readTexFile(installation, assets, 'work/figs/b.png')).toBeNull();
    const written = { outputFile: (path: string) => (path === 'b.eps' ? new Uint8Array(3) : null) };
    expect(readTexFile(installation, assets, 'work/b.eps', written)).toHaveLength(3);
    expect(readTexFile(installation, assets, 'b.eps', written)).toHaveLength(3);
    expect(readTexFile(installation, assets, 'work/figs/a.png', written)).toHaveLength(7);
    expect(readTexFile(installation, assets, 'etc/passwd')).toBeNull();
  });
});
