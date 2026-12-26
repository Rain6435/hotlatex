import type { VirtualAsset } from '../types/protocol.ts';
import { getArchitectureDiagramPng } from './diagramPng.ts';

export interface SampleTemplate {
  id: 'academic-paper' | 'stress-50-pages' | 'accessible-report';
  name: string;
  description: string;
  rootPath: string;
  source: string;
  assets: VirtualAsset[];
}

const ACADEMIC_PAPER_SOURCE = `\\documentclass[10pt]{article}
\\usepackage{amsmath,geometry}
\\geometry{letterpaper,margin=1in}
\\title{Incremental LaTeX Typesetting via Spatial Scene Trees}
\\author{HotLaTeX Research Group}
\\date{December 2026}

\\begin{document}
\\maketitle

\\section{Introduction}\\label{sec:intro}
Traditional TeX engines treat every keystroke as a batch compilation from byte zero, forcing full font subsetting and complete PDF regeneration. In contrast, \\textbf{hotlatex} compiles into a canonical \\textit{PageScene} intermediate representation, tracks per-page spatial bounds inside an R-tree, and appends minimal ISO 32000-2 incremental updates.

Try editing this sentence right here and watch the \\underline{Dirty-Rect Inspector} flash only the changed strip! You can also click anywhere on the PDF page to jump your editor cursor straight back to the source line.

\\subsection{Core Design Principles}\\label{sec:principles}
Three invariants govern reactive compilation:
\\begin{enumerate}
  \\item \\textbf{Stable Span Identity:} Syntax nodes retain cache keys across shifted byte offsets.
  \\item \\textbf{Balanced Page Tree:} Modifying page $p$ in an $N$-page PDF updates only $O(\\log N)$ internal dictionaries.
  \\item \\textbf{Pure XRef Streams:} Every revision appends a compact cross-reference stream chained via \\texttt{/Prev}.
\\end{enumerate}

\\section{Mathematical Model}\\label{sec:math}
Given a dirty edit affecting content hash $h_k$, the incremental update cost is bounded by the changed subtree and the logarithmic page tree path as shown in Equation \\eqref{eq:latency}:

\\begin{equation}\\label{eq:latency}
T(N, \\Delta) = T_{\\text{parse}}(\\Delta) + \\sum_{i \\in \\text{dirty}} T_{\\text{shape}}(i) + c \\cdot \\log_{16}(N)
\\end{equation}

For continuous distributions over viewport visibility $p(x) \\ge 0$, expected first-paint latency satisfies:

\\begin{equation}\\label{eq:expected}
\\mathbb{E}[T] = \\int_{0}^{1} p(x) \\cdot \\frac{\\sqrt{1 + \\alpha x}}{\\beta} \\, dx
\\end{equation}

\\subsection{Benchmark Summary}\\label{sec:bench}
Table in Section \\ref{sec:bench} compares monolithic regeneration against incremental updates on multi-page documents.

\\begin{tabular}{|l|c|r|}
\\hline
Pipeline Stage & Strategy & Typical Cost \\\\
\\hline
Parse & Incremental Delta & 0.4 ms \\\\
Layout & Comemo Memoized & 1.8 ms \\\\
PDF Patch & ISO 32000-2 Append & 2.1 KB \\\\
Rasterize & Dirty-Rect Tile & 3.2 ms \\\\
\\hline
\\end{tabular}

\\newpage
\\section{Bidirectional Synchronization}\\label{sec:sync}
As established in Section \\ref{sec:intro} and Equation \\eqref{eq:latency}, the spatial index maps source coordinates to page-space bounding boxes without generating an external sidecar file.

\\begin{itemize}
  \\item \\textbf{Forward Sync:} Moving the editor cursor queries the active file and highlights the matching visual rect on the canvas.
  \\item \\textbf{Backward Sync:} Clicking any pixel on the PDF canvas queries the R-tree and returns exact \\texttt{line:col} offsets.
  \\item \\textbf{Standards Compliance:} Compaction exports clean single-xref PDF 2.0, PDF/A-4, and PDF/UA-2 files.
\\end{itemize}

\\subsection{Unicode and Multi-Byte Safety}
Every JavaScript editor edit converts UTF-16 code-unit indices to exact UTF-8 byte deltas before calling the WebAssembly engine. Greek symbols such as $\\alpha + \\beta = \\gamma$, $\\Sigma$, $\\Omega$, and $\\lambda$ remain aligned at every offset.

\\section{Conclusion}\\label{sec:conclusion}
Combining a pure-Rust incremental layout core, balanced PDF 2.0 page trees, and dirty-rect Canvas2D compositing brings sub-20 ms hot-reloading directly into the browser with zero backend servers.
\\end{document}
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
      description: 'Multi-page sections, math equations, table, lists, and cross-references',
      rootPath: 'main.tex',
      source: ACADEMIC_PAPER_SOURCE,
      assets: [],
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
  ];
}
