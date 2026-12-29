import { describe, expect, it } from 'vitest';
import { Biber, biberWarnings } from './biber.ts';
import { WORK, type FileState } from './engineHost.ts';
import { ProjectFiles } from './projectFiles.ts';
import { needsBiber, TexTree } from './texTree.ts';

function open(files: [string, Uint8Array][], program: () => WebAssembly.Module | null) {
  const work = new ProjectFiles(files, () => ({ pdf: null, warnings: [] }));
  const tree = new TexTree({ blobs: [], needs: {}, directories: {} }, () => new Uint8Array());
  return { work, biber: new Biber(program, tree, work, 'main') };
}

function pass(...written: string[]): FileState {
  const outputs = written.map((name): [string, never] => [`${WORK}/${name}`, null as never]);
  return { descriptors: new Map(), outputs: new Map(outputs), reads: new Map() };
}

describe('Biber', () => {
  it('is only looked for if a document needs it', () => {
    const { biber } = open([], () => {
      throw new Error('no connection');
    });
    expect(biber.update(pass('main.aux'))).toEqual([]);
    expect(biber.update(pass('main.bcf'))).toEqual(['Biber: Error: no connection']);
  });

  it('is tried again after a failed download', () => {
    let attempts = 0;
    const { biber } = open([], () => {
      attempts += 1;
      if (attempts === 1) {
        throw new Error('no connection');
      }
      return null;
    });
    biber.update(pass('main.bcf'));
    expect(biber.update(pass('main.bcf'))[0]).toContain('without Biber');
    biber.update(pass('main.bcf'));
    expect(attempts).toBe(2);
  });

  it('may be missing if the project has the finished bibliography', () => {
    expect(open([], () => null).biber.update(pass('main.bcf'))).toEqual([
      "`main.bbl' cannot be made, because the TeX files are without Biber",
    ]);
    const supplied = new Uint8Array([1]);
    const { biber, work } = open([[`${WORK}/main.bbl`, supplied]], () => null);
    expect(biber.update(pass('main.bcf'))).toEqual([]);
    expect(work.get(`${WORK}/main.bbl`)).toBe(supplied);
  });
});

describe('biberWarnings', () => {
  it('reports each problem once', () => {
    const terminal =
      "INFO - This is Biber 2.19\nWARN - No entry for 'a'.\nWARN - No entry for 'a'.\n" +
      "ERROR - Cannot find 'refs.bib'!\n" +
      'ERROR - BibTeX subsystem: /work/biber_tmp_a/b_4.utf8, line 2, syntax error: found "x"\n';
    expect(biberWarnings(terminal, false)).toEqual([
      "Biber: No entry for 'a'",
      "Biber: Cannot find 'refs.bib'!",
      'Biber: in a database, line 2, syntax error: found "x"',
    ]);
    expect(biberWarnings('INFO - Output to main.bbl\n', true)).toEqual([]);
  });

  it('is never silent without a bibliography', () => {
    expect(biberWarnings('INFO - Reading\nOut of memory!\n', false)).toEqual([
      'Biber made no bibliography: Out of memory!',
    ]);
    expect(biberWarnings('', false)).toEqual(['Biber made no bibliography: it gave no reason']);
  });

  it('says that patterns do not work', () => {
    expect(biberWarnings("INFO - Globbed data source '*.bib' to ''\n", false)).toEqual([
      "Biber: cannot look for the databases `*.bib'; name each one",
    ]);
  });

  it('cuts long lists', () => {
    const terminal = Array.from({ length: 30 }, (_, n) => `WARN - ${n}\n`).join('');
    const messages = biberWarnings(terminal, true);
    expect(messages).toHaveLength(21);
    expect(messages.at(-1)).toBe('Biber: 10 more messages');
  });
});

describe('needsBiber', () => {
  it('goes by the options of biblatex', () => {
    expect(needsBiber('\\usepackage{biblatex}')).toBe(true);
    expect(needsBiber('\\usepackage[style=apa,backend=biber]{csquotes, biblatex}')).toBe(true);
    expect(needsBiber('\\usepackage[backend = bibtex]{biblatex}')).toBe(false);
    expect(needsBiber('\\usepackage[backend=bibtex8]{biblatex}')).toBe(false);
    expect(needsBiber('\\usepackage{natbib}')).toBe(false);
  });
});
