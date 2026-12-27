import { CompletionContext } from '@codemirror/autocomplete';
import { EditorState } from '@codemirror/state';
import { describe, expect, it } from 'vitest';

import { latexCompletionSource } from './autocomplete.ts';

/** Suggestions at the `|` in `source`. */
function suggest(source: string): string[] {
  const pos = source.indexOf('|');
  const doc = source.slice(0, pos) + source.slice(pos + 1);
  const state = EditorState.create({ doc });
  const result = latexCompletionSource(new CompletionContext(state, pos, false));
  return result?.options.map((option) => option.label) ?? [];
}

const inBody = (body: string): string =>
  `\\documentclass{article}\n\\begin{document}\n${body}\n\\end{document}`;

describe('command suggestions', () => {
  it('lists commands as soon as a backslash is typed', () => {
    expect(suggest(inBody('\\|')).length).toBeGreaterThan(200);
  });

  it('narrows to commands starting with the typed letters', () => {
    const labels = suggest(inBody('Hello \\n|'));
    expect(labels.slice(0, 2)).toEqual(['\\newline', '\\newpage']);
    expect(labels).toContain('\\nabla');
    expect(labels.every((label) => label.startsWith('\\n'))).toBe(true);
  });

  it('puts matching case first', () => {
    expect(suggest(inBody('$\\Del|$'))).toEqual(['\\Delta', '\\delta']);
  });

  it('puts math commands first in math and text commands first in text', () => {
    expect(suggest(inBody('$x + \\s|$'))[0]).toBe('\\sqrt');
    expect(suggest(inBody('\\begin{align}\n\\s|\n\\end{align}'))[0]).toBe('\\sqrt');
    expect(suggest(inBody('$x$ and \\s|'))[0]).toBe('\\section');
  });

  it('prefers a longer text command over a full math command in text', () => {
    expect(suggest(inBody('\\sec|'))).toEqual(['\\section', '\\sec']);
    expect(suggest(inBody('$\\sec|$'))).toEqual(['\\sec', '\\section']);
  });

  it('does not let an unbalanced dollar affect the next paragraph', () => {
    expect(suggest(inBody('costs $5\n\n\\s|'))[0]).toBe('\\section');
  });

  it('offers preamble commands first before the document starts', () => {
    expect(suggest('\\documentclass{article}\n\\u|')[0]).toBe('\\usepackage');
  });

  it('offers \\item first inside a list', () => {
    expect(suggest(inBody('\\begin{itemize}\n\\i|'))[0]).toBe('\\item');
  });

  it('includes commands the document defines', () => {
    const source = '\\newcommand{\\norm}[1]{x}\n' + inBody('\\nor|');
    expect(suggest(source)[0]).toBe('\\norm');
  });

  it.each([
    ['plain text', 'new|'],
    ['a line break', 'one\\\\n|'],
    ['a comment', '% \\n|'],
    ['verbatim text', '\\begin{verbatim}\n\\n|\n\\end{verbatim}'],
    ['a name being defined', '\\newcommand{\\n|'],
    ['a complete command', '$\\alpha|$'],
  ])('stays quiet in %s', (_name, body) => {
    expect(suggest(inBody(body))).toEqual([]);
  });

  it('still suggests after an escaped percent sign', () => {
    expect(suggest(inBody('5\\% \\newl|'))).toEqual(['\\newline']);
  });
});

describe('environment suggestions', () => {
  it('lists environments inside \\begin{', () => {
    expect(suggest(inBody('\\begin{it|'))).toEqual(['itemize']);
    expect(suggest(inBody('$\\begin{|$'))[0]).toBe('pmatrix');
  });

  it('closes the innermost open environment first', () => {
    expect(
      suggest('\\begin{document}\n\\begin{itemize}\n\\item a\n\\end{|'),
    ).toEqual(['itemize', 'document']);
  });
});
