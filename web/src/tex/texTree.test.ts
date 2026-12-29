import { gzipSync } from 'fflate';
import { describe, expect, it } from 'vitest';

import { loadedPackages, TexTree, type TreeIndex } from './texTree.ts';

const encoder = new TextEncoder();
const decoder = new TextDecoder();

function blob(files: Record<string, string>): Uint8Array {
  const contents = Object.values(files).map((content) => encoder.encode(content));
  const sizes = Object.keys(files).map((path, i) => [path, contents[i]!.length]);
  const header = encoder.encode(JSON.stringify(sizes));
  const raw = new Uint8Array(4 + header.length + contents.reduce((sum, c) => sum + c.length, 0));
  new DataView(raw.buffer).setUint32(0, header.length, true);
  raw.set(header, 4);
  let offset = 4 + header.length;
  for (const content of contents) {
    raw.set(content, offset);
    offset += content.length;
  }
  return gzipSync(raw);
}

const BLOBS: Record<string, Uint8Array> = {
  first: blob({ 'tex/a/a.sty': 'package é', 'tex/a/a.def': 'definitions' }),
  second: blob({ 'tex/b/b.sty': 'other' }),
  third: blob({ 'fonts/x.tfm': 'metrics' }),
};
const INDEX: TreeIndex = {
  blobs: ['first', 'second', 'third'],
  needs: { 0: [1] },
  directories: {
    'tex/a': { files: ['a.sty', 'a.def'], blob: 0 },
    'tex/b': { files: ['b.sty'], blob: [1] },
    fonts: { files: ['x.tfm'], blob: 2 },
  },
};

function newTree(): { tree: TexTree; fetched: string[] } {
  const fetched: string[] = [];
  const tree = new TexTree(INDEX, (name) => {
    fetched.push(name);
    return BLOBS[name]!;
  });
  return { tree, fetched };
}

describe('TexTree', () => {
  it('prefetches what LuaLaTeX always reads', async () => {
    const files = { files: ['luaotfload.lua'], blob: 2 };
    const tree = new TexTree({ ...INDEX, directories: { lua: files } }, () => new Uint8Array());
    const fetched: string[] = [];
    const download = async (name: string) => {
      fetched.push(name);
      return BLOBS[name]!;
    };
    await tree.prefetch('\\usepackage{fontspec}', download);
    expect(fetched).toEqual([]);
    await tree.prefetch('\\usepackage{luacode}', download);
    expect(fetched).toEqual(['third']);
  });

  it('fetches a blob once, when one of its files is first read', () => {
    const { tree, fetched } = newTree();
    expect(tree.stat('/texmf/tex/a/a.sty')).toBe('file');
    expect(tree.stat('/texmf/tex')).toBe('directory');
    expect(tree.stat('/texmf/tex/c')).toBeNull();
    expect(fetched).toEqual([]);
    expect(decoder.decode(tree.read('/texmf/tex/a/a.sty')!)).toBe('package é');
    expect(decoder.decode(tree.read('/texmf/tex/a/a.def')!)).toBe('definitions');
    expect(fetched).toEqual(['first']);
    expect(tree.read('/texmf/tex/c.sty')).toBeNull();
  });

  it('finds files by their name', () => {
    const { tree } = newTree();
    expect(decoder.decode(tree.readByName('x.tfm')!)).toBe('metrics');
    expect(tree.readByName('y.tfm')).toBeNull();
  });

  it('lists all files for kpathsea', () => {
    const listing = decoder.decode(newTree().tree.read('/texmf/ls-R')!);
    expect(listing).toContain('\n./tex/a:\na.sty\na.def\n');
  });

  it('downloads packages with what they load, and survives a failed download', async () => {
    const { tree, fetched } = newTree();
    const downloaded: string[] = [];
    await tree.prefetch('\\usepackage{a}', async (name) => {
      downloaded.push(name);
      if (name === 'second') {
        throw new Error('offline');
      }
      return BLOBS[name]!;
    });
    expect(downloaded).toEqual(['first', 'second']);
    tree.read('/texmf/tex/a/a.sty');
    expect(fetched).toEqual([]);
    tree.read('/texmf/tex/b/b.sty');
    expect(fetched).toEqual(['second']);
  });
});

describe('loadedPackages', () => {
  it('names the files behind classes, packages, themes and TikZ libraries', () => {
    const names = loadedPackages(
      '\\documentclass[12pt]{beamer}\\usetheme{Madrid}\n\\usepackage{amsmath,\n  tikz}\\usetikzlibrary{calc}',
    );
    for (const name of [
      'beamer.cls',
      'beamerthemeMadrid.sty',
      'amsmath.sty',
      'tikz.sty',
      'tikzlibrarycalc.code.tex',
    ]) {
      expect(names).toContain(name);
    }
  });
});
