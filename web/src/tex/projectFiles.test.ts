import { expect, it, vi } from 'vitest';

import { convertedName, ProjectFiles } from './projectFiles.ts';

it('has a PDF file for each PostScript figure', () => {
  const eps = new Uint8Array([1]);
  const own = new Uint8Array([2]);
  const pdf = new Uint8Array([3]);
  const convert = vi.fn(() => ({ pdf, warnings: ['a font is missing'] }));
  const files = new ProjectFiles(
    [
      ['/work/a.eps', eps],
      ['/work/b.eps', eps],
      ['/work/b-eps-converted-to.pdf', own],
    ],
    convert,
  );
  expect(convertedName('/work/a.eps')).toBe('/work/a-eps-converted-to.pdf');
  expect(convertedName('/work/a.ps')).toBeNull();
  expect(files.get('/work/a.eps')).toBe(eps);
  expect(files.get('/work/b-eps-converted-to.pdf')).toBe(own);
  expect(files.warnings('/work/b-eps-converted-to.pdf')).toEqual([]);
  expect(convert).not.toHaveBeenCalled();
  expect(files.get('/work/a-eps-converted-to.pdf')).toBe(pdf);
  expect(files.warnings('/work/a-eps-converted-to.pdf')).toEqual(['a font is missing']);
  expect(files.get('/work/c-eps-converted-to.pdf')).toBeUndefined();
});

it('has no PDF file for a figure that is not PostScript', () => {
  const convert = () => ({ pdf: null, warnings: ['no PostScript'] });
  const files = new ProjectFiles([['/work/a.eps', new Uint8Array()]], convert);
  expect(files.get('/work/a-eps-converted-to.pdf')).toBeUndefined();
});
