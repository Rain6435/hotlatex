/** Where a position sits in a LaTeX document, as far as completion needs to know. */
export interface LatexContext {
  /** Names of the environments still open at the position, outermost first. */
  openEnvironments: string[];
  /** `\end{...}` names that close an environment opened before the scanned text. */
  unmatchedEnds: string[];
  inPreamble: boolean;
  inMath: boolean;
  /** Inside a comment or an environment whose body is not parsed as LaTeX. */
  isLiteral: boolean;
}

const LITERAL_ENVIRONMENTS = new Set(['verbatim', 'lstlisting', 'comment']);

const MATH_ENVIRONMENTS = new Set([
  'equation', 'align', 'gather', 'multline', 'eqnarray', 'flalign', 'alignat',
  'displaymath', 'math', 'matrix', 'pmatrix', 'bmatrix', 'Bmatrix', 'vmatrix',
  'Vmatrix', 'smallmatrix', 'cases', 'array', 'aligned', 'gathered', 'split',
]);

function isMathEnvironment(name: string): boolean {
  return MATH_ENVIRONMENTS.has(name.replace(/\*$/, ''));
}

/** Scans `text` from its start and describes its end position. */
export function scanLatex(text: string): LatexContext {
  const token =
    /\\(begin|end)[ \t]*\{([^{}\n]*)\}|\\[^]|%[^\n]*|\$\$?|\n[ \t]*(?=\n)/g;
  const openEnvironments: string[] = [];
  const unmatchedEnds: string[] = [];
  let sawDocument = false;
  let inInlineMath = false;
  let inComment = false;

  for (let m = token.exec(text); m; m = token.exec(text)) {
    const tok = m[0];
    const name = m[2];
    if (m[1] === 'begin' && name !== undefined) {
      if (LITERAL_ENVIRONMENTS.has(name)) {
        const close = `\\end{${name}}`;
        const end = text.indexOf(close, token.lastIndex);
        if (end < 0) {
          openEnvironments.push(name);
          break;
        }
        token.lastIndex = end + close.length;
        continue;
      }
      openEnvironments.push(name);
      sawDocument ||= name === 'document';
    } else if (m[1] === 'end' && name !== undefined) {
      const open = openEnvironments.lastIndexOf(name);
      if (open >= 0) {
        openEnvironments.length = open;
      } else {
        unmatchedEnds.push(name);
      }
    } else if (tok.startsWith('%')) {
      inComment = token.lastIndex === text.length;
    } else if (tok.startsWith('$')) {
      inInlineMath = !inInlineMath;
    } else if (tok === '\\(' || tok === '\\[') {
      inInlineMath = true;
    } else if (tok === '\\)' || tok === '\\]' || tok.startsWith('\n')) {
      // A blank line ends math, so one unbalanced `$` cannot affect later paragraphs.
      inInlineMath = false;
    }
  }

  const innermost = openEnvironments[openEnvironments.length - 1] ?? '';
  return {
    openEnvironments,
    unmatchedEnds,
    inPreamble: !sawDocument,
    inMath: inInlineMath || openEnvironments.some(isMathEnvironment),
    isLiteral: inComment || LITERAL_ENVIRONMENTS.has(innermost),
  };
}

export interface UserMacro {
  name: string;
  argCount: number;
}

/** Commands the document itself defines, in order of first definition. */
export function findUserMacros(text: string): UserMacro[] {
  const definition =
    /^[^%\n]*?\\(?:new|renew|provide)command\*?\s*\{?\s*\\([A-Za-z]+)\s*\}?\s*(?:\[(\d)\])?/gm;
  const macros = new Map<string, UserMacro>();
  for (const m of text.matchAll(definition)) {
    const name = m[1]!;
    macros.set(name, { name, argCount: Number(m[2] ?? 0) });
  }
  return [...macros.values()];
}
