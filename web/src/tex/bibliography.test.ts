import { describe, expect, it } from 'vitest';
import { lacksSources } from './bibliography.ts';

describe('lacksSources', () => {
  it('notices a missing database', () => {
    const log = "The style file: plain.bst\nI couldn't open database file refs.bib\n---line 3 of file main.aux\n";
    expect(lacksSources(log)).toBe(true);
  });

  it('notices a missing style', () => {
    expect(lacksSources("I couldn't open style file mine.bst\n")).toBe(true);
  });

  it('ignores problems with single entries', () => {
    const log = 'Database file #1: refs.bib\nWarning--I didn\'t find a database entry for "a"\n';
    expect(lacksSources(log)).toBe(false);
  });
});
