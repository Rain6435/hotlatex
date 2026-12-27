import { describe, expect, it } from 'vitest';

import type { TexInstallation } from './loadTex.ts';
import { readTexFile, withoutPdfOutput } from './texDocument.ts';
import { needsXelatex, texFormatOf } from './texFormat.ts';
import { TexTree } from './texTree.ts';

const bytes = (text: string): Uint8Array => new TextEncoder().encode(text);
const text = (content: Uint8Array): string => new TextDecoder().decode(content);

it('takes the format from the preamble', () => {
  const body = '\\begin{document}\\usepackage{fontspec}\\end{document}';
  expect(texFormatOf(body)).toBe('pdflatex');
  expect(texFormatOf(`\\usepackage{fontspec}${body}`)).toBe('xelatex');
});

describe('needsXelatex', () => {
  it.each([
    '% !TEX program = xelatex\n\\documentclass{article}',
    '%!TeX TS-program = lualatex\n',
    '\\usepackage{fontspec}',
    '\\usepackage[math-style=ISO]{amsmath, unicode-math}',
    '\\documentclass[a4paper]{ctexart}',
    '\\setmainfont{TeX Gyre Pagella}',
  ])('finds a XeLaTeX document in %j', (source) => {
    expect(needsXelatex(source)).toBe(true);
  });

  it.each([
    '\\documentclass{article}\\usepackage{times}',
    '% \\usepackage{fontspec}\n\\usepackage[T1]{fontenc}',
    '% !TEX program = pdflatex\n',
  ])('takes %j for pdfLaTeX', (source) => {
    expect(needsXelatex(source)).toBe(false);
  });
});

describe('withoutPdfOutput', () => {
  it('blanks out the command and keeps all offsets', () => {
    const source = bytes('% é\n\\pdfoutput=1\n\\documentclass{article}');
    const result = withoutPdfOutput(source);
    expect(text(result)).toBe(`% é\n${' '.repeat(12)}\n\\documentclass{article}`);
    expect(text(source)).toContain('\\pdfoutput=1');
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
    expect(readTexFile(installation, assets, 'etc/passwd')).toBeNull();
  });
});
