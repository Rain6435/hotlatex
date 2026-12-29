/**
 * Tests with the real engines, for which `HLX_TEX_DIR` has to name the files made by
 * `tools/xetex-wasm` and `tools/pdftex-wasm`.
 */
import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import { gunzipSync } from 'node:zlib';
import { describe, expect, it } from 'vitest';

import { initSync, WasmHotLatexEngine } from '../wasm-pkg/hlx_wasm.js';
import type { VirtualAsset } from '../types/protocol.ts';
import type { TexInstallation } from './loadTex.ts';
import type { IndexPlan } from './indexes.ts';
import type { ConvertedFigure } from './projectFiles.ts';
import { TexDocument } from './texDocument.ts';
import { engineOf, type TexFormat } from './texFormat.ts';
import type { TexHelper } from './texSession.ts';
import { TexTree, TREE_ROOT } from './texTree.ts';

const site = process.env.HLX_TEX_DIR ?? '';
const read = (name: string): Uint8Array<ArrayBuffer> => new Uint8Array(readFileSync(join(site, name)));
const compile = (name: string): WebAssembly.Module => new WebAssembly.Module(read(name));

function install(missing: TexFormat[] = []): TexInstallation {
  const tree = new TexTree(JSON.parse(new TextDecoder().decode(read('index.json'))), (blob) =>
    read(`blobs/${blob}.gz`),
  );
  const bibtex = compile('bibtex.wasm');
  const makeindex = compile('makeindex.wasm');
  const biber = compile('biber.wasm');
  const pygments = { python: compile('python.wasm'), library: read('python.zip') };
  const engines = {
    pdftex: compile('pdftex.wasm'),
    luahbtex: compile('luahbtex.wasm'),
    xetex: compile('xetex.wasm'),
  };
  const added = new Set<TexFormat>();
  return {
    tree,
    load: async (format) => {
      if (missing.includes(format)) {
        return null;
      }
      if (!added.has(format)) {
        added.add(format);
        tree.add(`${TREE_ROOT}/web2c/${format}.fmt`, gunzipSync(read(`${format}.fmt.gz`)));
      }
      const tex = engines[engineOf(format)];
      return { tex, bibtex, makeindex, biber: () => biber, pygments: () => pygments };
    },
    prefetch: async () => undefined,
  };
}

let engine: TexHelper | null = null;

/** The engine that `npm run build:wasm` makes. */
function helper(): TexHelper {
  if (!engine) {
    const path = new URL('../wasm-pkg/hlx_wasm_bg.wasm', import.meta.url);
    initSync({ module: readFileSync(path) });
    engine = new WasmHotLatexEngine(undefined);
  }
  return engine;
}

/** Keeps the pages, each as the bytes of all pages up to it. */
class Receiver {
  pages: string[] = [];
  log = '';
  end = 0;
  checkpoints = 0;
  figures = 0;

  tex_page(xdv: Uint8Array): void {
    this.pages.push(Buffer.from(xdv).toString('latin1'));
  }

  tex_pdf_page(pdf: Uint8Array, info: string): void {
    expect(info).not.toBe('');
    this.pages.push(Buffer.from(pdf).toString('latin1'));
  }

  tex_pdf_end(pdf: Uint8Array): void {
    this.end = pdf.length;
  }

  tex_checkpoint(): void {
    this.checkpoints += 1;
  }

  tex_rewind(count: number): void {
    this.pages.length = count;
  }

  tex_finished(log: string): void {
    this.log = log;
  }

  convert_figure(): ConvertedFigure {
    this.figures += 1;
    return { pdf: new TextEncoder().encode(FIGURE), warnings: ['a font is missing'] };
  }

  plan_indexes(...pass: Parameters<TexHelper['plan_indexes']>): IndexPlan {
    return helper().plan_indexes(...pass);
  }

  index_warnings(...run: Parameters<TexHelper['index_warnings']>): string[] {
    return helper().index_warnings(...run);
  }

  without_index_clashes(glossary: Uint8Array): Uint8Array | undefined {
    return helper().without_index_clashes(glossary);
  }

  run_command(...command: Parameters<TexHelper['run_command']>): number | undefined {
    return helper().run_command(...command);
  }

  pygments_input(results: string[], jobs: string[]): string {
    return helper().pygments_input(results, jobs);
  }

  pygments_failure(reason: string): Uint8Array {
    return helper().pygments_failure(reason);
  }

  pygments_warning(result: Uint8Array): string | undefined {
    return helper().pygments_warning(result);
  }
}

const FIGURE = [
  '%PDF-1.4',
  '1 0 obj<</Type/Catalog/Pages 2 0 R>>endobj',
  '2 0 obj<</Type/Pages/Kids[3 0 R]/Count 1>>endobj',
  '3 0 obj<</Type/Page/Parent 2 0 R/MediaBox[0 0 9 9]/Resources<<>>>>endobj',
  'trailer<</Root 1 0 R/Size 4>>',
  '%%EOF',
].join('\n');

const ASSET: VirtualAsset = {
  path: 'figure.eps',
  bytes: new TextEncoder().encode('%!PS-Adobe-3.0 EPSF-3.0\n%%BoundingBox: 0 0 9 9\n'),
};

async function typeset(
  source: string,
  assets: VirtualAsset[] = [],
  missing: TexFormat[] = [],
): Promise<{ document: TexDocument; receiver: Receiver }> {
  const receiver = new Receiver();
  const document = new TexDocument(install(missing), receiver, 'main.tex', source, assets);
  await document.open();
  await finish(document);
  return { document, receiver };
}

async function finish(document: TexDocument): Promise<void> {
  while ((await document.proceed(() => false)) !== 'done');
}

const latex = (preamble: string, text: string): string =>
  `\\documentclass{article}${preamble}\n\\begin{document}\n${text}\n\\end{document}\n`;

describe.skipIf(site === '')('TexDocument', { timeout: 120_000 }, () => {
  it.each([
    ['pdftex-pdflatex', latex('', 'First\\newpage\nSecond\\newpage\nThird')],
    ['pdftex-plain', 'First\\vfill\\eject\nSecond\\vfill\\eject\nThird\n\\bye\n'],
    ['xelatex', latex('\\usepackage{fontspec}', 'First\\newpage\nSecond\\newpage\nThird')],
    [
      'luahbtex-lualatex',
      latex('\\usepackage{fontspec,luacode}', 'First\\newpage\nSecond\\newpage\nThird'),
    ],
  ])('continues with %s before an edit', async (format, source) => {
    const { document, receiver } = await typeset(source);
    expect(document.format).toBe(format);
    expect(receiver.pages).toHaveLength(3);
    expect(receiver.end > 0).toBe(format !== 'xelatex');

    expect(receiver.checkpoints).toBeGreaterThan(0);
    const startByte = source.indexOf('Third');
    await document.edit([{ startByte, endByte: startByte + 5, replacement: 'Last' }], 2);
    const fresh = await typeset(source.replace('Third', 'Last'));
    expect(withoutDates(receiver.pages)).toEqual(withoutDates(fresh.receiver.pages));
    await finish(document);
    expect(withoutDates(receiver.pages)).toEqual(withoutDates(fresh.receiver.pages));
  });

  it('notices plain TeX behind a comment about LaTeX', async () => {
    const source = '% no \\begin{document} here\nHello\n';
    const receiver = new Receiver();
    const document = new TexDocument(install(), receiver, 'main.tex', source, []);
    expect(document.format).toBe('pdftex-pdflatex');
    const startByte = source.length;
    await document.edit([{ startByte, endByte: startByte, replacement: '\\bye\n' }], 0);
    expect(document.format).toBe('pdftex-plain');
    expect(receiver.pages).toHaveLength(1);
  });

  it('waits for the visible page after an edit of the preamble', async () => {
    const source = latex('', 'Text');
    const { document, receiver } = await typeset(source);
    const before = receiver.pages[0];
    const startByte = source.indexOf('{article}');
    await document.edit([{ startByte, endByte: startByte, replacement: '[landscape,12pt]' }], 0);
    expect(receiver.pages).toHaveLength(1);
    expect(receiver.pages[0]).not.toBe(before);
  });

  it('gives pdfTeX PostScript figures as PDF, and reports what they lack', async () => {
    const source = latex('\\usepackage{graphicx}', '\\includegraphics{figure}\\label{a}\\ref{a}');
    const { document, receiver } = await typeset(source, [ASSET]);
    expect(document.format).toBe('pdftex-pdflatex');
    expect(receiver.pages[0]).toContain('/Subtype /Form');
    expect(receiver.log).toContain("Figure `figure.eps': a font is missing.");
    expect(receiver.figures).toBe(1);
  });

  it.each(['', '\\usepackage{fontspec}'])('sorts indexes and glossaries %s', async (fonts) => {
    const source = latex(
      `${fonts}\\usepackage{imakeidx}\\makeindex[options=-s own.ist]\\usepackage{glossaries}` +
        '\\makeglossaries\\newglossaryentry{b}{name=b,description={Text}}',
      'One\\index{b}\\gls{b}\\gls[format=textbf]{b}\\newpage\nTwo\\index{a}\n' +
        '\\printindex\\printglossaries',
    );
    const style = (text: string) => [{ path: 'own.ist', bytes: new TextEncoder().encode(text) }];
    const missing = await typeset(source);
    expect(missing.receiver.log).toContain("cannot make `main.ind': Index style file own.ist not");
    const plain = await typeset(source, style('delim_0 " "'));
    expect(plain.receiver.log).not.toContain('MakeIndex');
    expect(withoutDates(plain.receiver.pages)).not.toEqual(withoutDates(missing.receiver.pages));

    const dotted = await typeset(source, style('delim_0 "\\\\dotfill "'));
    expect(withoutDates(dotted.receiver.pages)).not.toEqual(withoutDates(plain.receiver.pages));
    const startByte = source.indexOf('Two');
    const replacement = '\\newpage Three';
    await dotted.document.edit([{ startByte, endByte: startByte + 3, replacement }], 2);
    await finish(dotted.document);
    const fresh = await typeset(source.replace('Two', replacement), style('delim_0 "\\\\dotfill "'));
    expect(withoutDates(dotted.receiver.pages)).toEqual(withoutDates(fresh.receiver.pages));
  });

  it('makes bibliographies with Biber', async () => {
    const database = (author: string) => {
      const text = `@book{key, author={${author}}, title={Title}, date={2020}}`;
      return [{ path: 'refs.bib', bytes: new TextEncoder().encode(text) }];
    };
    const source = latex(
      '\\usepackage{biblatex}\\addbibresource{refs.bib}',
      'One\\cite{key}.\n\\newpage\nTwo.\n\\printbibliography',
    );
    const missing = await typeset(source);
    expect(missing.receiver.log).toContain("Biber: Cannot find 'refs.bib'!");
    const first = await typeset(source, database('Knuth, Donald'));
    expect(first.receiver.log).not.toContain('Biber');
    expect(first.receiver.log).not.toContain('undefined');
    const second = await typeset(source, database('Lamport, Leslie'));
    expect(withoutDates(second.receiver.pages)).not.toEqual(withoutDates(first.receiver.pages));

    // The bibliography is not made again, and the document stays the same.
    const startByte = source.indexOf('Two');
    await second.document.edit([{ startByte, endByte: startByte + 3, replacement: 'Three' }], 1);
    await finish(second.document);
    const fresh = await typeset(source.replace('Two', 'Three'), database('Lamport, Leslie'));
    expect(withoutDates(second.receiver.pages)).toEqual(withoutDates(fresh.receiver.pages));
  });

  it('knows the local date and time', async () => {
    const minutes = () => new Date().getHours() * 60 + new Date().getMinutes();
    const before = minutes();
    const { receiver } = await typeset(latex('', '\\typeout{Time \\number\\time.}x'));
    const time = Number(/Time (\d+)\./.exec(receiver.log)![1]);
    expect([before, before + 1, minutes()]).toContain(time);
  });

  it.each([
    ['pdftex-pdflatex', ''],
    ['pdftex-latex', '\\usepackage{pstricks}'],
    ['xelatex', '\\usepackage{fontspec}'],
    ['luahbtex-lualatex', '\\usepackage{fontspec,luacode}'],
  ])('highlights code with %s, also after edits', async (format, preamble) => {
    let source = latex(
      `${preamble}\\usepackage{minted}`,
      '\\begin{minted}[autogobble]{python}\n  def first(): pass\n\\end{minted}\n' +
        '\\mintinline{c}{int a_b;}\n\\newpage\nLast',
    );
    const { document, receiver } = await typeset(source);
    expect(document.format).toBe(format);
    expect(receiver.log).toContain('Output written on');
    expect(receiver.log).not.toMatch(/Pygments:|without Pygments|^! /m);
    for (const [old, replacement] of [
      ['def first', 'class Second'],
      ['Last', 'The last'],
      ['{python}', '{unknown}'],
      ['{unknown}', '{ruby}'],
    ] as const) {
      const startByte = source.indexOf(old);
      await document.edit([{ startByte, endByte: startByte + old.length, replacement }], 0);
      await finish(document);
      source = source.replace(old, replacement);
      const fresh = await typeset(source);
      expect(withoutDates(receiver.pages)).toEqual(withoutDates(fresh.receiver.pages));
      const isUnknown = receiver.log.includes("Pygments: no lexer for alias 'unknown' found");
      expect(isUnknown).toBe(replacement === '{unknown}');
    }
  });

  it('goes from Biber to BibTeX and back', async () => {
    const text = '@book{key, author={Knuth, Donald}, title={Title}, year=2020, isbn={9783161484100}}';
    const bbl = '\\begin{thebibliography}{1}\\bibitem{key} Own.\\end{thebibliography}';
    const files = [
      { path: 'refs.bib', bytes: new TextEncoder().encode(text) },
      { path: 'main.bbl', bytes: new TextEncoder().encode(bbl) },
    ];
    const setups = {
      biber: ['\\usepackage{biblatex}\\addbibresource{refs.bib}', '\\printbibliography'],
      bibtex: ['\\bibliographystyle{plain}', '\\bibliography{refs}'],
      none: ['\\bibliographystyle{plain}', '\\bibliography{none}'],
    };
    const sourceOf = ([setup, list]: string[]) => latex(setup!, `One\\cite{key}.\n${list}`);
    let source = sourceOf(setups.biber);
    const { document, receiver } = await typeset(source, files);
    for (const setup of [setups.bibtex, setups.none, setups.biber, setups.none]) {
      const replacement = sourceOf(setup);
      await document.edit([{ startByte: 0, endByte: source.length, replacement }], 0);
      await finish(document);
      source = replacement;
      const fresh = await typeset(source, files);
      expect(withoutDates(receiver.pages)).toEqual(withoutDates(fresh.receiver.pages));
    }
  });

  it('typesets documents for dvips, also after edits', async () => {
    const picture =
      'One \\begin{pspicture}(4,2)\\psframe(0,0)(4,2)\\rput{30}(2,1){Turned}\\end{pspicture}';
    let source = latex('\\usepackage{pstricks}', `${picture}\n\\newpage\nLast`);
    const { document, receiver } = await typeset(source);
    expect(document.format).toBe('pdftex-latex');
    expect(receiver.log).toContain('Output written on main.dvi (2 pages');
    for (const [old, replacement] of [
      ['Turned', 'Changed'],
      ['Last', 'The last'],
    ] as const) {
      const startByte = source.indexOf(old);
      await document.edit([{ startByte, endByte: startByte + old.length, replacement }], 0);
      await finish(document);
      source = source.replace(old, replacement);
      const fresh = await typeset(source);
      expect(receiver.pages).toHaveLength(2);
      expect(withoutDates(receiver.pages)).toEqual(withoutDates(fresh.receiver.pages));
    }
  });

  it('leaves documents for dvips to XeTeX without a format for them', async () => {
    const source = latex('\\usepackage{epsfig}\n\\input{epsf}', 'Word\n\n\\epsffile{figure.eps}');
    const { document, receiver } = await typeset(source, [ASSET], ['pdftex-latex']);
    expect(document.format).toBe('pdflatex');
    expect(receiver.pages).toHaveLength(1);
    const startByte = source.indexOf('Word');
    await document.edit([{ startByte, endByte: startByte, replacement: 'Text ' }], 0);
    expect(document.format).toBe('pdflatex');
    const endByte = source.indexOf('{article}');
    await document.edit([{ startByte: endByte, endByte, replacement: '[12pt]' }], -1);
    expect(document.format).toBe('pdftex-pdflatex');
  });

  it('goes over to XeLaTeX if a package needs it', async () => {
    const style = { path: 'own.sty', bytes: new TextEncoder().encode('\\RequirePackage{fontspec}') };
    const { document, receiver } = await typeset(latex('\\usepackage{own}', 'Text'), [style]);
    expect(document.format).toBe('xelatex');
    expect(receiver.log).toContain('Output written on');
  });

  it('goes over to LuaLaTeX if only that will do', async () => {
    const source = latex('', '\\directlua{tex.print("Lua")}');
    const { document, receiver } = await typeset(source);
    expect(document.format).toBe('luahbtex-lualatex');
    expect(receiver.log).toContain('Output written on');
    const without = await typeset(source, [], ['luahbtex-lualatex']);
    expect(without.document.format).toBe('pdftex-pdflatex');
    expect(without.receiver.log).toContain('Undefined control sequence');
  });

  it('keeps what LuaLaTeX prepares for the fonts of a project', async () => {
    const font = install().tree.read(`${TREE_ROOT}/fonts/opentype/public/lm/lmroman10-bold.otf`)!;
    const cached = `${TREE_ROOT}/luatex-cache/generic/fonts/otl/own.luc`;
    const source = latex(
      `\\directlua{texio.write_nl("cached " .. tostring(lfs.isfile("${cached}")))}\n` +
        '\\usepackage{fontspec}\\setmainfont{own.otf}',
      '\\directlua{local f = io.open("a.txt", "w") f:write("a", "b") f:close()\n' +
        'texio.write_nl("read " .. io.open("a.txt"):read("*a"))}\n' +
        'Text\\label{a}\\ref{a}',
    );
    const { document, receiver } = await typeset(source, [{ path: 'own.otf', bytes: font }]);
    expect(document.format).toBe('luahbtex-lualatex');
    expect(receiver.log).toContain('read ab');
    expect(receiver.log).toContain('cached false');

    const startByte = source.indexOf('{article}');
    await document.edit([{ startByte, endByte: startByte, replacement: '[12pt]' }], 0);
    await finish(document);
    expect(receiver.log).toContain('cached true');
    expect(receiver.pages).toHaveLength(1);
  });

  it('takes back what Lua has changed in files', async () => {
    const setup =
      '\\usepackage{luacode}\n\\begin{luacode*}\nlocal f = io.open("count.txt", "w+")\nf:write("0    ")\n' +
      'function count() f:seek("set", 0) return f:read("n") end\n' +
      'function step() local n = count() f:seek("set", 0) f:write(n + 1) f:flush() end\n' +
      'function finish() texio.write_nl("total " .. count() .. " end") os.remove("own.txt")\n' +
      'texio.write_nl("own " .. tostring(io.open("none.txt", "r+")) .. io.open("own.txt", "r+"):read("a")) end\n' +
      '\\end{luacode*}';
    const steps = '\\directlua{step()}Some words for a paragraph.\n\n'.repeat(1500);
    const source = latex(setup, `${steps}\\label{a}\\ref{a}\\directlua{finish()}`);
    const files = [{ path: 'own.txt', bytes: new TextEncoder().encode('Text') }];
    const { document, receiver } = await typeset(source, files);
    expect(receiver.checkpoints).toBeGreaterThan(2);
    expect(receiver.log).toContain('total 1500 end');
    expect(receiver.log).toContain('own nilText');
    const startByte = source.indexOf('words', source.length / 2);
    await document.edit([{ startByte, endByte: startByte + 5, replacement: 'letters' }], 0);
    await finish(document);
    expect(receiver.log).toContain('total 1500 end');
  });

  it('puts LuaLaTeX documents into XeLaTeX if there is no LuaHBTeX', async () => {
    const source = latex('\\usepackage{fontspec,luacolor}', 'Text');
    const { document, receiver } = await typeset(source, [], ['luahbtex-lualatex']);
    expect(document.format).toBe('xelatex');
    expect(receiver.pages).toHaveLength(1);
  });

  it('works without pdfTeX', async () => {
    const missing: TexFormat[] = ['pdftex-pdflatex', 'pdftex-plain'];
    const { document, receiver } = await typeset(latex('', 'Text'), [], missing);
    expect(document.format).toBe('pdflatex');
    expect(receiver.pages).toHaveLength(1);
  });
});

function withoutDates(pages: string[]): string[] {
  return pages.map((page) => page.replace(/ \d{4}\.\d\d\.\d\d:\d{4}/, ''));
}
