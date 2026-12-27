import { CompletionContext } from '@codemirror/autocomplete';
import { EditorState } from '@codemirror/state';
import { describe, expect, it } from 'vitest';

import { latexCompletionSource } from './autocomplete.ts';
import { findLabels, parseBibSources } from './references.ts';

const SOURCES = parseBibSources(`
@string{cacm = "Communications"}
@article{knuth1981breaking,
  author = {Donald E. Knuth and Michael F. Plass},
  title = {Breaking Paragraphs into {Lines}},
  year = 1981
}
@inproceedings{hammer2014adapton,
  title = "Adapton",
  booktitle = {PLDI},
  author = {Hammer, Matthew and Phang, Khoo and Hicks, Michael},
  year = {2014}
}
@misc{iso32000, author = {{ISO Committee}}, title = {PDF}}
`);

/** Suggestions at the `|` in `source`. */
function suggest(source: string): string[] {
  const pos = source.indexOf('|');
  const doc = source.slice(0, pos) + source.slice(pos + 1);
  const state = EditorState.create({ doc });
  const result = latexCompletionSource(new CompletionContext(state, pos, false), SOURCES);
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

describe('label suggestions', () => {
  const labelled = (body: string): string =>
    inBody(
      '\\section{First \\emph{steps}}\\label{sec:first}\n' +
        '\\begin{align}a \\label{eq:a} \\\\ b \\label{eq:b}\\end{align}\n' +
        '\\begin{table}\\label{tab:t}\\caption{Costs}\\end{table}\n' +
        `% \\label{old}\n${body}`,
    );

  it('describes each label by what it names', () => {
    expect(findLabels(labelled('')).map(({ key, info }) => [key, info])).toEqual([
      ['sec:first', 'First steps'],
      ['eq:a', 'Equation'],
      ['eq:b', 'Equation'],
      ['tab:t', 'Table: Costs'],
    ]);
  });

  it('lists labels in document order, equations first for \\eqref', () => {
    expect(suggest(labelled('\\ref{|}'))).toEqual(['sec:first', 'eq:a', 'eq:b', 'tab:t']);
    expect(suggest(labelled('\\eqref{|'))[0]).toBe('eq:a');
  });

  it('finds labels by part of the key or by their description', () => {
    expect(suggest(labelled('\\ref{fir|'))).toEqual(['sec:first']);
    expect(suggest(labelled('\\ref{cost|'))).toEqual(['tab:t']);
  });
});

describe('source suggestions', () => {
  it('describes sources by author, year and title', () => {
    expect(SOURCES.map((source) => source.info)).toEqual([
      'Knuth & Plass 1981, Breaking Paragraphs into Lines',
      'Hammer et al. 2014, Adapton',
      'ISO Committee, PDF',
    ]);
  });

  it('matches keys, authors and titles', () => {
    expect(suggest(inBody('\\cite{|}'))).toHaveLength(3);
    expect(suggest(inBody('\\citep[see][p. 2]{plass|'))).toEqual(['knuth1981breaking']);
  });

  it('leaves out sources already cited in the same command', () => {
    expect(suggest(inBody('\\cite{iso32000, |}'))).toEqual([
      'knuth1981breaking',
      'hammer2014adapton',
    ]);
  });
});
