import { zipSync } from 'fflate';
import { describe, expect, it } from 'vitest';

import { readProject } from './projectFiles.ts';

const bytes = (text: string): Uint8Array => new TextEncoder().encode(text);

describe('readProject', () => {
  it('opens a zip file from Overleaf', () => {
    const zip = zipSync({
      'chapters/one.tex': bytes('One'),
      'main.tex': bytes('\\documentclass{article}\r\n\\input{chapters/one}'),
      'figs/a.png': bytes('picture'),
      '__MACOSX/main.tex': bytes('junk'),
    });
    const project = readProject([{ path: 'paper.zip', bytes: zip }]);
    expect(project.rootPath).toBe('main.tex');
    expect(project.source).toBe('\\documentclass{article}\n\\input{chapters/one}');
    expect(project.assets.map(({ path }) => path).sort()).toEqual([
      'chapters/one.tex',
      'figs/a.png',
    ]);
  });

  it('makes paths relative to the folder of the main file', () => {
    const project = readProject([
      { path: 'paper/ms.tex', bytes: bytes('\\documentclass{article}') },
      { path: 'paper/refs.bib', bytes: bytes('') },
      { path: 'paper/response.tex', bytes: bytes('\\documentclass{letter}') },
      { path: 'notes.txt', bytes: bytes('') },
    ]);
    expect(project.rootPath).toBe('ms.tex');
    expect(project.assets.map(({ path }) => path)).toEqual(['refs.bib', 'response.tex']);
  });

  it('refuses files without LaTeX', () => {
    expect(() => readProject([{ path: 'a.png', bytes: bytes('') }])).toThrow(/no \.tex file/);
  });
});
