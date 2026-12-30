/**
 * Makes half-written LaTeX, as it arrives from a language model token by token, fit to typeset.
 * Only the copy that the engine sees is repaired; the text in the editor stays as it was written.
 */

/** The mandatory arguments of a command or environment. */
export interface Signature {
  args: number;
  /**
   * How many of the first arguments are names, lengths or column types. Half of one is an error,
   * so the command is left out until they are complete.
   */
  whole?: number;
}

export type Signatures = ReadonlyMap<string, Signature>;

const sig = (args: number, whole = 0): Signature => ({ args, whole });

const COMMANDS: Signatures = new Map([
  ...[
    'textbf', 'textit', 'texttt', 'textsc', 'textsf', 'textrm', 'textsl', 'emph', 'underline',
    'section', 'section*', 'subsection', 'subsection*', 'subsubsection', 'subsubsection*',
    'paragraph', 'paragraph*', 'caption', 'footnote', 'mbox', 'text', 'title', 'author', 'date',
    'mathbf', 'mathrm', 'mathit', 'mathcal', 'mathbb', 'mathsf', 'mathtt', 'boldsymbol',
    'hat', 'bar', 'tilde', 'vec', 'overline', 'sqrt',
  ].map((name): [string, Signature] => [name, sig(1)]),
  ...['cite', 'citep', 'citet', 'ref', 'eqref', 'pageref', 'label', 'url', 'input', 'include',
    'includegraphics', 'usepackage', 'bibliography', 'bibliographystyle', 'color', 'vspace',
    'vspace*', 'hspace', 'hspace*',
  ].map((name): [string, Signature] => [name, sig(1, 1)]),
  ['frac', sig(2)],
  ['dfrac', sig(2)],
  ['tfrac', sig(2)],
  ['binom', sig(2)],
  ['href', sig(2)],
  ['textcolor', sig(2, 1)],
  ['colorbox', sig(2, 1)],
  ['setlength', sig(2, 2)],
  ['addtolength', sig(2, 2)],
  ['rule', sig(2, 2)],
  ['multicolumn', sig(3, 2)],
  ['multirow', sig(3, 2)],
  ['newcommand', sig(2, 2)],
  ['renewcommand', sig(2, 2)],
]);

const ENVIRONMENTS: Signatures = new Map([
  ['tabular', sig(1, 1)],
  ['array', sig(1, 1)],
  ['longtable', sig(1, 1)],
  ['tabular*', sig(2, 2)],
  ['tabularx', sig(2, 2)],
  ['minipage', sig(1, 1)],
  ['multicols', sig(1, 1)],
  ['thebibliography', sig(1, 1)],
]);

const LISTS = new Set(['itemize', 'enumerate', 'description']);
const VERBATIM = new Set(['verbatim', 'verbatim*', 'lstlisting', 'minted', 'comment', 'alltt']);
const MATH = /^(equation|align|gather|multline|flalign|displaymath|math)\*?$/;
const TABLES = /^(tabular.?|array|longtable)$/;

/** The commands that a preamble defines, so that half a `\cventry{…}{…}{…}` is completed too. */
export function signaturesOf(preamble: string): Signatures {
  const signatures = new Map(COMMANDS);
  const definition =
    /\\(?:re|provide)?newcommand\*?\s*\{?\s*\\([A-Za-z]+)\s*\}?\s*(?:\[(\d)\]\s*(\[[^\]]*\])?)?/g;
  for (const [, name, count, optional] of preamble.matchAll(definition)) {
    const args = Number(count ?? 0) - (optional ? 1 : 0);
    if (args > 0) {
      signatures.set(name!, sig(args));
    } else {
      signatures.delete(name!);
    }
  }
  return signatures;
}

type Frame =
  | { kind: 'brace' }
  | { kind: 'math'; closer: '$' | '$$' | '\\)' | '\\]'; start: number; contentStart: number }
  | { kind: 'left' }
  | { kind: 'env'; name: string; contentStart: number; hasItem: boolean };

/** A command whose arguments are still to come. */
interface Pending extends Signature {
  start: number;
  seen: number;
  /** The nesting at which its arguments are expected. */
  depth: number;
}

const TOKEN = /\\[A-Za-z@]+\*?|\\[^]|\\|%[^\n]*\n?|\$\$|[{}[\]$^_]|\s+|[^\\%${}[\]^_\s]+/y;

interface Scan {
  stack: Frame[];
  pending: Pending[];
}

/** The text to cut to, or the state at the end of it. */
function scan(text: string, signatures: Signatures): Scan | { cut: number } | { text: string } | null {
  const stack: Frame[] = [];
  const pending: Pending[] = [];
  let pos = 0;

  const read = (): string | null => {
    TOKEN.lastIndex = pos;
    const match = TOKEN.exec(text);
    if (!match) return null;
    pos = TOKEN.lastIndex;
    return match[0];
  };
  const waiting = (): Pending | undefined => {
    const last = pending.at(-1);
    return last && last.depth === stack.length ? last : undefined;
  };
  const argumentDone = (): void => {
    const command = waiting();
    if (command && ++command.seen === command.args) pending.pop();
  };
  /** Reads `{name}` after `\begin` or `\end`. */
  const environmentName = (): string | null => {
    const match = /^\s*\{([^{}\\]*)\}/.exec(text.slice(pos, pos + 80));
    if (!match) return null;
    pos += match[0].length;
    return match[1]!;
  };
  /** Skips `[…]`, or says where it starts if it has no end yet. */
  const skipOptional = (): number | null => {
    const open = /^[ \t]*\[/.exec(text.slice(pos, pos + 40));
    if (!open) return null;
    let braces = 0;
    for (let i = pos + open[0].length; i < text.length; i += 1) {
      const c = text[i];
      if (c === '\\') i += 1;
      else if (c === '{') braces += 1;
      else if (c === '}') braces -= 1;
      else if (c === ']' && braces === 0) {
        pos = i + 1;
        return null;
      }
    }
    return pos + open[0].length - 1;
  };

  while (pos < text.length) {
    const start = pos;
    const token = read();
    if (token === null) break;
    const atEnd = pos === text.length;

    if (token.startsWith('%')) {
      // An unfinished comment would take the closing braces with it.
      if (!token.endsWith('\n')) return { cut: start };
    } else if (/^\s+$/.test(token)) {
      continue;
    } else if (token === '\\') {
      return { cut: start };
    } else if (/^\\[A-Za-z@]/.test(token)) {
      // A command at the very end may only be the start of a longer name.
      if (atEnd) return { cut: start };
      const name = token.slice(1);
      if (name === 'begin' || name === 'end') {
        const environment = environmentName();
        if (environment === null) return { cut: start };
        if (name === 'end') {
          const top = stack.at(-1);
          if (top?.kind !== 'env' || top.name !== environment) return null;
          stack.pop();
          continue;
        }
        if (VERBATIM.has(environment)) {
          const end = `\\end{${environment}}`;
          const at = text.indexOf(end, pos);
          if (at >= 0) {
            pos = at + end.length;
            continue;
          }
          let body = text;
          for (let i = end.length - 1; i > 0; i -= 1) {
            if (body.endsWith(end.slice(0, i))) {
              body = body.slice(0, -i);
              break;
            }
          }
          return { text: `${body}\n${end}` };
        }
        const optional = skipOptional();
        if (optional !== null) return { cut: optional };
        stack.push({ kind: 'env', name: environment, contentStart: pos, hasItem: false });
        const signature = ENVIRONMENTS.get(environment);
        if (signature) pending.push({ ...signature, start, seen: 0, depth: stack.length });
      } else if (name === 'verb' || name === 'verb*') {
        const end = text[pos] === undefined ? -1 : text.indexOf(text[pos]!, pos + 1);
        if (end < 0) return { cut: start };
        pos = end + 1;
      } else if (name === 'left' || name === 'right') {
        const delimiter = /^\s*(\\[A-Za-z]+(?![A-Za-z])|\\[^A-Za-z]|[^\\\s])/.exec(text.slice(pos, pos + 40));
        // `\l` may still become `\langle`.
        if (!delimiter || (/^\\[A-Za-z]/.test(delimiter[1]!) && pos + delimiter[0].length === text.length)) {
          return { cut: start };
        }
        pos += delimiter[0].length;
        if (name === 'left') stack.push({ kind: 'left' });
        else if (stack.pop()?.kind !== 'left') return null;
      } else {
        if (name === 'item') {
          const list = [...stack].reverse().find((f) => f.kind === 'env');
          if (list?.kind === 'env') list.hasItem = true;
        }
        const signature = signatures.get(name);
        const optional = skipOptional();
        if (optional !== null) return { cut: optional };
        if (waiting()) argumentDone();
        if (signature) pending.push({ ...signature, start, seen: 0, depth: stack.length });
      }
    } else if (token === '\\\\') {
      // `\\[2pt]` takes a length.
      const optional = skipOptional();
      if (optional !== null) return { cut: optional };
    } else if (token === '\\[' || token === '\\(') {
      stack.push({ kind: 'math', closer: token === '\\[' ? '\\]' : '\\)', start, contentStart: pos });
    } else if (token === '\\]' || token === '\\)') {
      const top = stack.at(-1);
      if (top?.kind !== 'math' || top.closer !== token) return null;
      stack.pop();
    } else if (token === '$' || token === '$$') {
      const top = stack.at(-1);
      if (top?.kind === 'math' && top.closer === '$') {
        stack.pop();
        if (token === '$$') pos -= 1;
      } else if (top?.kind === 'math' && top.closer === '$$') {
        // One of the two closing dollars may be all there is so far.
        if (token === '$') return atEnd ? { cut: start } : null;
        stack.pop();
      } else {
        stack.push({ kind: 'math', closer: token, start, contentStart: pos });
      }
    } else if (token === '{') {
      stack.push({ kind: 'brace' });
    } else if (token === '}') {
      if (stack.pop()?.kind !== 'brace') return null;
      argumentDone();
    } else if (token === '^' || token === '_') {
      if (atEnd && stack.some((f) => f.kind === 'math' || (f.kind === 'env' && MATH.test(f.name)))) {
        return { cut: start };
      }
    } else if (waiting()) {
      // An argument without braces is one character, as in `\frac12`.
      for (let i = 0; i < token.length && waiting(); i += 1) argumentDone();
    }
  }
  return { stack, pending };
}

/**
 * Returns `partial`, the beginning of a longer piece of LaTeX, with whatever it leaves open closed
 * and its unfinished tail left out. Returns `null` if it closes something that it did not open,
 * which no repair of the piece by itself can fix.
 */
export function previewLatex(partial: string, signatures: Signatures = COMMANDS): string | null {
  let text = partial;
  for (;;) {
    const result = scan(text, signatures);
    if (result === null) return null;
    if ('cut' in result) {
      text = text.slice(0, result.cut);
      continue;
    }
    if ('text' in result) return result.text;

    const { stack, pending } = result;
    // Half a name, or a table without its columns, cannot be typeset.
    const incomplete = pending.find((c) => c.seen < (c.whole ?? 0));
    if (incomplete) {
      text = text.slice(0, incomplete.start);
      continue;
    }
    // Math with nothing in it yet: closing `$` right away would even open display math.
    const last = stack.at(-1);
    if (last?.kind === 'math' && text.slice(last.contentStart).trim() === '') {
      text = text.slice(0, last.start);
      continue;
    }

    let closed = text;
    for (let depth = stack.length; depth >= 0; depth -= 1) {
      // Arguments that did not start yet at this depth are left empty.
      for (const command of pending.filter((c) => c.depth === depth).reverse()) {
        const open = stack[depth]?.kind === 'brace' ? 1 : 0;
        closed += '{}'.repeat(Math.max(0, command.args - command.seen - open));
      }
      const frame = stack[depth - 1];
      if (!frame) continue;
      if (frame.kind === 'brace') closed += '}';
      else if (frame.kind === 'math') closed += frame.closer;
      else if (frame.kind === 'left') closed += '\\right.';
      else {
        const empty = text.slice(frame.contentStart).trim() === '';
        if (LISTS.has(frame.name) && !frame.hasItem) closed += '\\item{}';
        else if (MATH.test(frame.name)) closed += empty ? '{}' : '';
        else if (empty && !TABLES.test(frame.name)) closed += '\\mbox{}';
        closed += `\\end{${frame.name}}`;
      }
    }
    return closed;
  }
}
