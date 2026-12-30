import { describe, expect, it } from 'vitest';

import { previewLatex, signaturesOf } from './streamPreview.ts';

describe('previewLatex', () => {
  const signatures = signaturesOf('\\newcommand{\\cventry}[3]{#1 #2 #3}');
  const preview = (partial: string) => previewLatex(partial, signatures);

  it.each([
    ['A \\textbf{bo', 'A \\textbf{bo}'],
    ['A \\textb', 'A '],
    ['A \\', 'A '],
    ['\\begin{itemize}\n', '\\begin{itemize}\n\\item{}\\end{itemize}'],
    ['\\begin{itemize}\\item One \\begin{enu', '\\begin{itemize}\\item One \\end{itemize}'],
    ['\\begin{center}', '\\begin{center}\\mbox{}\\end{center}'],
    ['x $a^{2', 'x $a^{2}$'],
    ['x $', 'x '],
    ['$$x$', '$$x$$'],
    ['\\[\\left(x', '\\[\\left(x\\right.\\]'],
    ['\\cventry{Acme}{Eng', '\\cventry{Acme}{Eng}{}'],
    ['\\textcolor{bl', ''],
    ['\\textcolor{blue}{Hi', '\\textcolor{blue}{Hi}'],
    ['\\begin{tabular}{@{}l', ''],
    ['done % not y', 'done '],
    ['a \\\\[2p', 'a \\\\'],
    ['\\begin{verbatim}\n{ $\n\\end{ver', '\\begin{verbatim}\n{ $\n\n\\end{verbatim}'],
  ])('repairs %j', (partial, repaired) => {
    expect(preview(partial)).toBe(repaired);
  });

  it('leaves complete LaTeX as it is', () => {
    const complete = 'See \\href{https://e.org/a_b}{it}, $\\frac12$ and {\\em this}. % {\n';
    expect(preview(complete)).toBe(complete);
  });

  it('gives up on a piece that closes what it did not open', () => {
    expect(preview('one\\end{itemize}')).toBeNull();
    expect(preview('one} two')).toBeNull();
  });
});
