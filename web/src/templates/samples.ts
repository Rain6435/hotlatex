import type { VirtualAsset } from '../types/protocol.ts';
import { getArchitectureDiagramPng } from './diagramPng.ts';

export interface SampleTemplate {
  id: string;
  name: string;
  description: string;
  rootPath: string;
  source: string;
  assets: VirtualAsset[];
}

const BLANK_SOURCE = `% Replace everything here with your own LaTeX.
\\documentclass{article}
\\usepackage{amsmath,graphicx,hyperref}

\\begin{document}
Paste your LaTeX into the editor, or press Open to load files or a .zip from Overleaf.
\\end{document}
`;

const ACADEMIC_PAPER_SOURCE = `\\documentclass[10pt,twocolumn]{article}
\\usepackage{amsmath,booktabs,geometry}
\\geometry{letterpaper,margin=0.75in}
\\title{Incremental LaTeX Typesetting via Spatial Scene Trees}
\\author{HotLaTeX Research Group}
\\date{December 2026}

\\begin{document}
\\maketitle

\\begin{abstract}
Batch typesetting recomputes a whole document for every keystroke. This paper compiles in your browser instead: layout is memoised, pages are compared as scene trees, and each edit appends a small revision to the same PDF file.
\\end{abstract}

\\section{Introduction}\\label{sec:intro}
Traditional TeX engines treat every keystroke as a batch job that starts from byte zero. The line-breaking algorithm of Knuth and Plass \\cite{knuth1981breaking} works on one paragraph at a time, so most of that work is repeated for nothing. In contrast, \\textbf{hotlatex} records what each result depends on \\cite{acar2006adaptive,hammer2014adapton} and recomputes only what an edit can reach.

Try editing this sentence right here and watch the \\underline{Dirty-Rect Inspector} flash only the changed strip! You can also click anywhere on the PDF page to jump your editor cursor straight back to the source line.

\\subsection{Design Principles}\\label{sec:principles}
Three invariants govern reactive compilation:
\\begin{enumerate}
  \\item \\textbf{Stable span identity:} syntax nodes keep their cache keys when byte offsets shift.
  \\item \\textbf{Balanced page tree:} changing one page of $N$ updates only $O(\\log N)$ dictionaries \\cite{bayer1972organization}.
  \\item \\textbf{Pure xref streams:} every revision appends one compact stream chained via \\texttt{/Prev}.
\\end{enumerate}

\\section{Mathematical Model}\\label{sec:math}
Let $D$ be the set of blocks that an edit makes dirty. The time and the size of an update are bounded by
\\begin{align}
T(D, N) &= \\sum_{b \\in D} \\left( \\alpha \\, |b| + \\beta \\right) + \\gamma \\log_{16} N \\label{eq:time} \\\\
S(D, N) &\\le \\kappa \\, |P(D)| + \\lambda \\left( 1 + \\log_{16} N \\right) \\label{eq:size}
\\end{align}
where $P(D)$ is the set of pages that contain a dirty block. Equation \\eqref{eq:size} does not depend on the length of the file.

Every scene item carries an affine placement. Clicking the page applies the inverse of the matrix in Equation \\eqref{eq:affine}:
\\begin{equation}\\label{eq:affine}
\\begin{pmatrix} x' \\\\ y' \\\\ 1 \\end{pmatrix} =
\\begin{pmatrix} a & c & e \\\\ b & d & f \\\\ 0 & 0 & 1 \\end{pmatrix}
\\begin{pmatrix} x \\\\ y \\\\ 1 \\end{pmatrix}
\\end{equation}

\\section{Measured Cost}\\label{sec:bench}
Table \\ref{tab:cost} compares a warm edit with a complete rebuild. The bound in Equation \\eqref{eq:time} explains why the left column barely grows with the page count.

\\begin{table}[t]
\\centering
\\caption{Illustrative cost per pipeline stage.}
\\label{tab:cost}
\\begin{tabular}{p{1.1in}rr}
\\toprule
 & \\multicolumn{2}{c}{Time (ms)} \\\\
\\cmidrule{2-3}
Stage & Edit & Rebuild \\\\
\\midrule
Parse & 0.4 & 6.1 \\\\
Layout & 1.9 & 84.0 \\\\
Compare & 0.8 & 0.0 \\\\
Append & 0.6 & 19.5 \\\\
\\bottomrule
\\end{tabular}
\\end{table}

\\section{Bidirectional Synchronization}\\label{sec:sync}
As established in Section \\ref{sec:intro}, the spatial index maps source coordinates to page boxes without a sidecar file.
\\begin{itemize}
  \\item \\textbf{Forward sync:} moving the editor cursor highlights the matching box on the canvas.
  \\item \\textbf{Backward sync:} clicking any point on the page returns the exact source line.
\\end{itemize}

\\subsection{Unicode Safety}\\label{sec:unicode}
Every editor change converts UTF-16 indices to exact UTF-8 byte offsets before it reaches the WebAssembly engine, so Greek symbols such as $\\alpha + \\beta = \\gamma$ stay aligned.

\\section{Conclusion}\\label{sec:conclusion}
Add another key from the mounted \\texttt{refs.bib} to any citation and the numbers below are sorted again at once.

\\bibliographystyle{plain}
\\bibliography{refs}
\\end{document}
`;

const ACADEMIC_PAPER_BIB = `@article{knuth1981breaking,
  author  = {Donald E. Knuth and Michael F. Plass},
  title   = {Breaking paragraphs into lines},
  journal = {Software: Practice and Experience},
  volume  = {11},
  number  = {11},
  pages   = {1119--1184},
  year    = {1981}
}

@article{acar2006adaptive,
  author  = {Umut A. Acar and Guy E. Blelloch and Robert Harper},
  title   = {Adaptive functional programming},
  journal = {ACM Transactions on Programming Languages and Systems},
  volume  = {28},
  number  = {6},
  pages   = {990--1034},
  year    = {2006}
}

@inproceedings{hammer2014adapton,
  author    = {Matthew A. Hammer and Khoo Yit Phang and Michael Hicks and Jeffrey S. Foster},
  title     = {Adapton: Composable, demand-driven incremental computation},
  booktitle = {Proceedings of the 35th ACM SIGPLAN Conference on Programming Language Design and Implementation},
  pages     = {156--166},
  year      = {2014}
}

@article{wagner1998efficient,
  author  = {Tim A. Wagner and Susan L. Graham},
  title   = {Efficient and flexible incremental parsing},
  journal = {ACM Transactions on Programming Languages and Systems},
  volume  = {20},
  number  = {5},
  pages   = {980--1013},
  year    = {1998}
}

@article{bayer1972organization,
  author  = {Rudolf Bayer and Edward M. McCreight},
  title   = {Organization and maintenance of large ordered indexes},
  journal = {Acta Informatica},
  volume  = {1},
  number  = {3},
  pages   = {173--189},
  year    = {1972}
}

@misc{iso32000,
  author       = {{ISO}},
  title        = {{ISO} 32000-2:2020 Document management: Portable document format, Part 2},
  howpublished = {International Organization for Standardization},
  year         = {2020}
}
`;

function buildStress50PagesSource(): string {
  const lines: string[] = [
    '\\documentclass[10pt]{article}',
    '\\usepackage{amsmath,geometry}',
    '\\geometry{letterpaper,margin=1in}',
    '\\title{50-Page Incremental Hot-Reload Stress Test}',
    '\\author{HotLaTeX Benchmark Suite}',
    '\\date{December 2026}',
    '\\begin{document}',
    '\\maketitle',
    '',
  ];

  for (let page = 1; page <= 50; page += 1) {
    if (page > 1) {
      lines.push('\\newpage');
    }
    lines.push(`\\section{Page ${page} Analysis}\\label{sec:p${page}}`);
    if (page === 1) {
      lines.push(
        'Edit this marker \\underline{LIVE_STRESS_MARKER_01} and verify in the top HUD that hot-reload latency stays tiny and the appended PDF patch is far smaller than a full 50-page rewrite.',
      );
      lines.push('');
    }
    lines.push(
      `This is page ${page} of 50, referencing Section \\ref{sec:p1} and illustrating balanced B-tree page updates where modifying a single page rewrites only $O(\\log N)$ dictionaries.`,
    );
    lines.push('');
    lines.push(
      'Deterministic scene hashing guarantees unchanged pages keep identical content hashes and never emit redundant PDF content streams or tile re-renders.',
    );
    lines.push('');
    lines.push(
      `\\begin{equation} E_{${page}} = \\sum_{k=1}^{${(page % 7) + 3}} \\frac{\\alpha_k}{\\sqrt{k + ${page}}} \\end{equation}`,
    );
    lines.push('');
  }

  lines.push('\\end{document}');
  return lines.join('\n') + '\n';
}

const ACCESSIBLE_REPORT_SOURCE = `\\documentclass[10pt]{article}
\\usepackage{amsmath,geometry}
\\geometry{letterpaper,margin=1in}
\\title{Accessible Archival Engineering Report}
\\author{HotLaTeX Compliance Team}
\\date{December 2026}

\\begin{document}
\\maketitle

\\section{Executive Summary}\\label{sec:exec}
This report is structured for one-click dual conformance export to \\textbf{PDF/A-4 (ISO 19005-4)} and \\textbf{PDF/UA-2 (ISO 14289-2)}. Headings, paragraphs, mathematical formulas, and figures carry semantic structure tags and document-level language metadata.

\\section{Incremental Architecture Overview}\\label{sec:arch}
Figure \\ref{fig:pipeline} illustrates the four-stage hot-reload pipeline running entirely locally inside a dedicated Web Worker.

\\begin{figure}[htbp]
\\centering
\\includegraphics[width=0.72\\textwidth]{architecture-diagram.png}
\\caption{Four-stage hotlatex pipeline: VFS delta, Scene IR, R-tree dirty rects, and Canvas2D patch compositing.}
\\label{fig:pipeline}
\\end{figure}

\\subsection{Key Accessibility Features}
\\begin{itemize}
  \\item Explicit document title and BCP 47 language tag (\\texttt{en-US}) in catalog and XMP metadata.
  \\item Tagged structure tree (\\texttt{/StructTreeRoot} and \\texttt{/MarkInfo}) mapping headings, paragraphs, and lists.
  \\item Embedded RGB figure image free of transparency or non-compliant color spaces.
  \\item Semantic formula tagging with math content preservation for assistive technologies.
\\end{itemize}

\\section{Verification Formula}\\label{sec:formula}
Total archival reliability over $n$ independent storage nodes is modeled by Equation \\eqref{eq:rel}:

\\begin{equation}\\label{eq:rel}
R(n) = 1 - \\prod_{i=1}^{n} (1 - r_i) \\approx 1 - \\epsilon^n
\\end{equation}

Use the \\textbf{Export} menu above to download this report as a clean single-xref \\textbf{PDF/A-4 + PDF/UA-2} document.
\\end{document}
`;

export function getSampleTemplates(): SampleTemplate[] {
  return [
    {
      id: 'academic-paper',
      name: 'Academic Paper',
      description: 'Two-column paper with matrices, aligned equations, a booktabs table, and live citations',
      rootPath: 'main.tex',
      source: ACADEMIC_PAPER_SOURCE,
      assets: [{ path: 'refs.bib', bytes: new TextEncoder().encode(ACADEMIC_PAPER_BIB) }],
    },
    {
      id: 'stress-50-pages',
      name: '50-Page Stress Test',
      description: '50-page document demonstrating fast incremental edits and small PDF patches',
      rootPath: 'stress50.tex',
      source: buildStress50PagesSource(),
      assets: [],
    },
    {
      id: 'accessible-report',
      name: 'Accessible Report',
      description: 'Tagged headings, figure with caption/alt text, and formulas for PDF/A-4 + PDF/UA-2',
      rootPath: 'report.tex',
      source: ACCESSIBLE_REPORT_SOURCE,
      assets: [
        {
          path: 'architecture-diagram.png',
          bytes: getArchitectureDiagramPng(),
        },
      ],
    },
    {
      id: 'blank',
      name: 'Your Own LaTeX',
      description: 'Empty document to paste into',
      rootPath: 'main.tex',
      source: BLANK_SOURCE,
      assets: [],
    },
  ];
}
