import { describe, expect, it } from 'vitest';

import type { ReadRecord } from './engineHost.ts';
import {
  asksForXelatex,
  isForDvips,
  isPlain,
  needsXelatex,
  setupLines,
  texFormatOf,
} from './texFormat.ts';

const bytes = (text: string): Uint8Array => new TextEncoder().encode(text);

it('takes the format from the preamble', () => {
  const body = '\\begin{document}\\usepackage{fontspec}\\end{document}';
  expect(texFormatOf(body)).toBe('pdftex-pdflatex');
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
    '\\verb|\\%| \\\\% \\usepackage{fontspec}',
  ])('takes %j for pdfLaTeX', (source) => {
    expect(needsXelatex(source)).toBe(false);
  });
});

describe('isPlain', () => {
  it.each([
    '\\input amstex\n\\documentstyle{amsppt}\n\\begin{x}',
    'Hello\n\\bye\n',
    '% no \\begin{document} here\nHello\n\\bye\n',
    '\\magnification=\\magstep1\nText\n\\end',
    '\\def\\section#1{{\\bf #1}}\n\\section{A}\n\\bye',
    '\\def\\begin#1{}\\begin{abstract}\n\\end % done',
  ])('finds plain TeX in %j', (source) => {
    expect(isPlain(source)).toBe(true);
    expect(texFormatOf(source)).toBe('pdftex-plain');
  });

  it.each([
    'Hello',
    '% \\bye\nHello',
    '\\input preamble\n\\begin{document}\\bye\\end{document}',
    '\\hsize=3in\\documentstyle[12pt]{article}',
    '\\endinput',
    '\\input{preamble}\n\\input{body}\n\\end{document}',
    '\\input{preamble}\n\\hsize=4in\n\\begin {document}\n\\end {document}',
    '\\input{a}\\\\end\\let\\bye\\relax',
  ])('takes %j for LaTeX', (source) => {
    expect(isPlain(source)).toBe(false);
  });
});

describe('isForDvips', () => {
  const check = (log: string, reads: Record<string, string | null>, files: string[] = []) => {
    const records = Object.entries(reads).map(([path, text]): [string, ReadRecord] => [
      `/work/${path}`,
      { contents: text === null ? null : bytes(text), end: 0, closed: true },
    ]);
    const project = new Map(files.map((path) => [`/work/${path}`, bytes('')]));
    return isForDvips(log, new Map(records), project);
  };
  const special = 'Non-PDF special ignored';

  it('finds figures and options that pdfTeX has no use for', () => {
    expect(check('Package hyperref Error: Wrong DVI mode driver option `dvips\'', {})).toBe(true);
    expect(check('', { 'a.eps': 'x' })).toBe(true);
    expect(check('', { 'a.ps': 'x' })).toBe(true);
    expect(check('', { 'a.eps': null }, ['a.ps'])).toBe(true);
    expect(check(special, { 'main.tex': '\\special{psfile=a.eps}' })).toBe(true);
  });

  it('leaves other documents to pdfTeX', () => {
    expect(check('', { 'main.tex': '\\special{psfile=a.eps}', 'b.eps': null })).toBe(false);
    expect(check('', { 'a.eps': 'x', 'a-eps-converted-to.pdf': 'x' })).toBe(false);
    expect(check(special, { 'main.tex': 'x' })).toBe(false);
  });
});

it('notices in the log that XeLaTeX is needed', () => {
  expect(asksForXelatex('hlx: this document needs xelatex')).toBe(true);
  expect(asksForXelatex('! Fatal Package fontspec Error: The fontspec package requires either XeTeX or')).toBe(true);
  expect(asksForXelatex('')).toBe(false);
});

it('compares only the setup of a document', () => {
  const source = '\\documentclass{article}\n\\begin{document}\nText\n\\end{document}';
  expect(setupLines(source.replace('Text', 'Other'))).toBe(setupLines(source));
  expect(setupLines(source.replace('article', 'book'))).not.toBe(setupLines(source));
});
