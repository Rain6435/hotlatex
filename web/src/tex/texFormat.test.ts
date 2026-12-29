import { describe, expect, it } from 'vitest';

import type { ReadRecord } from './engineHost.ts';
import {
  asksForLualatex,
  asksForXelatex,
  hasFiguresForPdf,
  isForDvips,
  isPlain,
  asksForHypertex,
  hasOtherOutput,
  rejectsFigures,
  setupLines,
  texFormatOf,
} from './texFormat.ts';

const bytes = (text: string): Uint8Array => new TextEncoder().encode(text);

it('takes the format from the preamble', () => {
  const body = '\\begin{document}\\usepackage{fontspec}\\end{document}';
  expect(texFormatOf(body)).toBe('pdftex-pdflatex');
  expect(texFormatOf(`\\usepackage{fontspec}${body}`)).toBe('xelatex');
});

describe('texFormatOf', () => {
  it.each([
    '% !TEX program = xelatex\n\\documentclass{article}',
    '\\usepackage{fontspec}',
    '\\usepackage[math-style=ISO]{amsmath, unicode-math}',
    '\\documentclass[a4paper]{ctexart}',
    '\\setmainfont{TeX Gyre Pagella}',
    '% !TeX program = xelatex\n\\usepackage{luacode}',
    '\\ifluatex\\usepackage{luatexja}\\else\\usepackage{xeCJK}\\fi',
  ])('finds a XeLaTeX document in %j', (source) => {
    expect(texFormatOf(source)).toBe('xelatex');
  });

  it.each([
    '%!TeX TS-program = lualatex\n',
    '%!TEX program = LuaHBLaTeX\n\\usepackage{fontspec}',
    '\\usepackage{fontspec}\\usepackage{amsmath, luacode}',
    '\\documentclass{ltjsarticle}',
    '\\newcommand\\x{\\directlua{tex.print(1)}}',
  ])('finds a LuaLaTeX document in %j', (source) => {
    expect(texFormatOf(source)).toBe('luahbtex-lualatex');
  });

  it.each([
    '\\documentclass{article}\\usepackage{times}',
    '% \\usepackage{fontspec}\n\\usepackage[T1]{fontenc}',
    '% !TEX program = pdflatex\n',
    '\\verb|\\%| \\\\% \\usepackage{fontspec}',
    '\\usepackage{iftex}\\ifLuaTeX\\directlua{x()}\\fi',
    '% !TEX program = latexmk\n',
    '\\pdfoutput=1\n\\documentclass{article}',
    '%\\pdfoutput=0\n\\documentclass{article}',
  ])('takes %j for pdfLaTeX', (source) => {
    expect(texFormatOf(source)).toBe('pdftex-pdflatex');
  });
});

it.each(['% !TeX program = latex\n\\documentclass{article}', '\\pdfoutput=0\\documentclass{x}'])(
  'finds a document for dvips in %j',
  (source) => {
    expect(texFormatOf(source)).toBe('pdftex-latex');
  },
);

describe('asksForLualatex', () => {
  it.each([
    'x\n! Package luacode Error: LuaTeX is required for this package. Aborting.\n\nSee',
    '\n! Package luaquotes Error: This package only works\n(luaquotes)   with LuaTeX.\n',
    '\n! Package a Error: It requires LuaLaTeX.\n\nInstead of XeLaTeX.',
    '\n! Undefined control sequence.\nl.4 \\directlua\n              {x}',
    'x\n./a b.tex:4: Undefined control sequence.\nl.4 \\directlua\n    {x}',
    '\n! Undefined control sequence.\nl.3 \\foo\n\n! It requires LuaLaTeX.\n',
  ])('finds the error in %j', (log) => {
    expect(asksForLualatex(log)).toBe(true);
  });

  it.each([
    'LuaTeX is required',
    '\n! The fontspec package requires either XeTeX or\n(fontspec) LuaTeX.\n',
    '\n! Undefined control sequence.\nl.4 \\foo\n  \\directlua',
    "\n! Package hyperref Error: Wrong DVI mode driver option `ps2pdf',\n" +
      '(hyperref)                because pdfTeX or LuaTeX is running in PDF mode.\n',
    '\n! Missing $ inserted.\nl.4 LuaTeX',
    '\n./a.tex:4: Missing $ inserted.\nl.4 LuaTeX',
    '\nPackage: a 1.0 (x:3): LuaTeX',
  ])('finds none in %j', (log) => {
    expect(asksForLualatex(log)).toBe(false);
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

  it('finds packages that draw with PostScript', () => {
    const tree = '(/texmf/tex/generic/pst';
    expect(check(`${tree}ricks/pstricks.tex`, {})).toBe(true);
    expect(check(`${tree}ricks/pstr\nicks.tex`, {})).toBe(true);
    expect(check('(/texmf/tex/latex/powerdot/powerdot.cls', {})).toBe(true);
    expect(check('File: /a/pstricks.tex', {})).toBe(false);
    expect(check('(/texmf/tex/latex/x/my-psfrag.sty', {})).toBe(false);
  });

  it('leaves other documents to pdfTeX', () => {
    expect(check('', { 'main.tex': '\\special{psfile=a.eps}', 'b.eps': null })).toBe(false);
    expect(check('', { 'a.eps': 'x', 'a-eps-converted-to.pdf': 'x' })).toBe(false);
    expect(check(special, { 'main.tex': 'x' })).toBe(false);
  });
});

it('notices figures that only pdfTeX takes', () => {
  const check = (contents: string | null, name: string, files: string[]) => {
    const read = { contents: contents === null ? null : bytes(contents), end: 0, closed: true };
    const project = new Map(files.map((path) => [`/work/${path}`, bytes('')]));
    return hasFiguresForPdf(new Map([[`/work/${name}`, read]]), project);
  };
  expect(check('x', 'a.pdf', ['a.pdf'])).toBe(true);
  expect(check(null, 'a.eps', ['a.png'])).toBe(true);
  expect(check('x', 'a.pdf', ['a.pdf', 'a.eps'])).toBe(false);
  expect(check('x', 'a-eps-converted-to.pdf', ['a.eps'])).toBe(false);
  expect(check('x', 'a-eps-converted-to.pdf', ['a.eps', 'a-eps-converted-to.pdf'])).toBe(false);
  expect(hasOtherOutput('Output written on a.d\nvi (1 page).', 'pdftex-pdflatex')).toBe(true);
  expect(hasOtherOutput('Output written on a.dvi (1 page).', 'pdftex-latex')).toBe(false);
  expect(check(null, 'a.eps', [])).toBe(false);
  expect(rejectsFigures('! LaTeX Error: Cannot determine size of graphic')).toBe(true);
  expect(rejectsFigures('')).toBe(false);
  const hypertex = "hyperref Error: Wrong DVI mode driver option `hypertex'";
  expect(asksForHypertex(hypertex)).toBe(true);
  expect(asksForHypertex(`${hypertex} (/a/pstricks.tex`)).toBe(false);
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
