import {
  acceptCompletion,
  autocompletion,
  closeCompletion,
  insertCompletionText,
  pickedCompletion,
  selectedCompletion,
  snippet,
  type Completion,
  type CompletionContext,
  type CompletionResult,
} from '@codemirror/autocomplete';
import { EditorSelection, Prec, type Extension } from '@codemirror/state';
import { EditorView, keymap } from '@codemirror/view';

import catalog from './catalog.json';
import { findUserMacros, scanLatex, type LatexContext } from './context.ts';
import { findLabels, type ReferenceTarget } from './references.ts';

/**
 * `catalog.json` lists only what the engine renders; a test in `hlx-backend` checks every entry.
 * Entries are ordered by how often they are used, and suggestions keep that order.
 */
interface CatalogEntry {
  name: string;
  context: string;
  info: string;
  /** Argument template in CodeMirror snippet syntax. */
  args?: string;
}

interface EnvironmentEntry extends CatalogEntry {
  /** Snippet for the lines between `\begin` and `\end`. */
  body?: string;
}

interface LatexCompletion extends Completion {
  takesArgs: boolean;
}

const COMMANDS: CatalogEntry[] = catalog.commands;
const ENVIRONMENTS: EnvironmentEntry[] = catalog.environments;

/** Contexts that only make sense inside these environments. */
const CONTEXT_ENVIRONMENTS: Record<string, string[]> = {
  list: ['itemize', 'enumerate'],
  table: ['tabular', 'table', 'table*'],
  figure: ['figure', 'figure*'],
};

/** Lower ranks are listed first. Nothing is hidden, since the context is only a best guess. */
function contextRank(entryContext: string, context: LatexContext): number {
  if (context.inMath) {
    return entryContext === 'math' || entryContext === 'any' ? 0 : 1;
  }
  const environments = CONTEXT_ENVIRONMENTS[entryContext];
  if (environments) {
    const innermost = context.openEnvironments.at(-1) ?? '';
    return environments.includes(innermost) ? -1 : 1;
  }
  if (entryContext === 'math') {
    return 2;
  }
  return (entryContext === 'preamble') === context.inPreamble ? 0 : 1;
}

/** Keeps entries starting with `typed`: matching case first, then best context, then a full match. */
function matchAndRank<T extends CatalogEntry>(
  entries: T[],
  typed: string,
  context: LatexContext,
): T[] {
  const lower = typed.toLowerCase();
  return entries
    .filter((entry) => entry.name.toLowerCase().startsWith(lower))
    .map((entry) => ({
      entry,
      wrongCase: entry.name.startsWith(typed) ? 0 : 1,
      rank: contextRank(entry.context, context),
      exact: entry.name === typed ? 0 : 1,
    }))
    .sort(
      (a, b) =>
        a.wrongCase - b.wrongCase || a.rank - b.rank || a.exact - b.exact,
    )
    .map(({ entry }) => entry);
}

function applyCommand(name: string, args: string | undefined) {
  return (view: EditorView, completion: Completion, from: number, to: number) => {
    const { doc } = view.state;
    // Completing in the middle of a word, as in `\sec|tion`, replaces the rest of that word.
    const tail = /^[A-Za-z]*/.exec(doc.sliceString(to, to + 40))![0];
    const end = name.endsWith(tail) ? to + tail.length : to;
    // Keep arguments that are already there.
    const hasArgs = /[{[]/.test(doc.sliceString(end, end + 1));

    if (args && !hasArgs) {
      snippet(`\\${name}${args}\${}`)(view, completion, from, end);
    } else {
      view.dispatch({
        ...insertCompletionText(view.state, `\\${name}`, from, end),
        annotations: pickedCompletion.of(completion),
      });
    }
  };
}

function completeCommand(
  context: CompletionContext,
  typed: string,
  text: string,
  latex: LatexContext,
  sources: readonly ReferenceTarget[],
): CompletionResult | null {
  const macros: CatalogEntry[] = findUserMacros(text).map((macro) => ({
    name: macro.name,
    context: 'any',
    info: 'Your command',
    args: '{${}}'.repeat(macro.argCount),
  }));
  const ownNames = new Set(macros.map((macro) => macro.name));
  const entries = [
    ...macros,
    ...COMMANDS.filter((command) => !ownNames.has(command.name)),
  ];

  const matches = matchAndRank(entries, typed, latex);
  if (matches.length === 1 && matches[0]!.name === typed && !matches[0]!.args) {
    return null; // Already typed in full.
  }
  return toResult(
    context.pos - typed.length - 1,
    typed.length + 1,
    matches.map((entry) => ({
      label: `\\${entry.name}`,
      detail: entry.info,
      takesArgs: Boolean(entry.args),
      apply: applyCommand(entry.name, entry.args),
    })),
    sources,
  );
}

function applyEnvironment(entry: EnvironmentEntry, isEnd: boolean) {
  return (view: EditorView, completion: Completion, from: number, to: number) => {
    const { doc } = view.state;
    const end = doc.sliceString(to, to + 1) === '}' ? to + 1 : to;

    let closed = isEnd;
    if (!closed) {
      const before = doc.sliceString(0, from).replace(/\\begin[ \t]*\{$/, '');
      const opened = scanLatex(before).openEnvironments.length;
      closed = scanLatex(doc.sliceString(end)).unmatchedEnds.length > opened;
    }

    if (closed) {
      view.dispatch({
        ...insertCompletionText(view.state, `${entry.name}}`, from, end),
        annotations: pickedCompletion.of(completion),
      });
      return;
    }
    const body = entry.body ?? '\t${}';
    snippet(
      `${entry.name}}${entry.args ?? ''}\n${body}\n\\end{${entry.name}}\${}`,
    )(view, completion, from, end);
  };
}

function completeEnvironment(
  context: CompletionContext,
  typed: string,
  isEnd: boolean,
  latex: LatexContext,
  sources: readonly ReferenceTarget[],
): CompletionResult | null {
  let entries = matchAndRank(ENVIRONMENTS, typed, latex);
  if (isEnd && latex.openEnvironments.length > 0) {
    // Only an open environment can be closed, the innermost one first.
    entries = [...new Set([...latex.openEnvironments].reverse())]
      .filter((name) => name.startsWith(typed))
      .map((name) => ({ name, context: 'any', info: 'Close environment' }));
  }
  return toResult(
    context.pos - typed.length,
    typed.length,
    entries.map((entry) => ({
      label: entry.name,
      detail: entry.info,
      takesArgs: true,
      apply: applyEnvironment(entry, isEnd),
    })),
    sources,
  );
}

/** Inserts a key in place of the one being typed, and closes the braces if needed. */
function applyKey(key: string, isCitation: boolean) {
  return (view: EditorView, completion: Completion, from: number, to: number) => {
    const { doc } = view.state;
    const rest = /^([^\s,{}\\]*)([,}]?)/.exec(doc.sliceString(to, doc.lineAt(to).to))!;
    const isClosed = rest[2] !== '';
    const end = isClosed ? to + rest[1]!.length : to;
    // `\cite` takes several keys, so the cursor stays inside its braces.
    const leaveBraces = !isCitation && rest[2] !== ',';
    view.dispatch({
      changes: { from, to: end, insert: isClosed ? key : `${key}}` },
      selection: EditorSelection.cursor(from + key.length + (leaveBraces ? 1 : 0)),
      scrollIntoView: true,
      userEvent: 'input.complete',
      annotations: pickedCompletion.of(completion),
    });
  };
}

/** Suggests labels or sources whose key starts with, or whose key or description contains, `typed`. */
function completeKey(
  context: CompletionContext,
  command: string,
  keys: string,
  text: string,
  sources: readonly ReferenceTarget[],
): CompletionResult | null {
  const isCitation = command.includes('cite');
  const typed = /[^,\s]*$/.exec(keys)![0];
  const lower = typed.toLowerCase();
  const alreadyCited = new Set(keys.split(',').slice(0, -1).map((key) => key.trim()));

  const matches = (isCitation ? sources : findLabels(text))
    .filter((target) => !alreadyCited.has(target.key))
    .map((target) => {
      const index = target.key.toLowerCase().indexOf(lower);
      const inInfo = target.info.toLowerCase().includes(lower);
      return {
        target,
        index,
        wrongKind: command === 'eqref' && !target.isEquation ? 1 : 0,
        rank: index === 0 ? 0 : index > 0 ? 1 : inInfo ? 2 : 3,
      };
    })
    .filter((match) => match.rank < 3)
    .sort((a, b) => a.wrongKind - b.wrongKind || a.rank - b.rank);

  const highlights = new Map(matches.map(({ target, index }) => [target.key, index]));
  const result = toResult(
    context.pos - typed.length,
    typed.length,
    matches.map(({ target }) => ({
      label: target.key,
      detail: target.info,
      takesArgs: true,
      apply: applyKey(target.key, isCitation),
    })),
    sources,
  );
  return (
    result && {
      ...result,
      getMatch: ({ label }) => {
        const index = highlights.get(label) ?? -1;
        return index < 0 ? [] : [index, index + typed.length];
      },
    }
  );
}

function toResult(
  from: number,
  matchLength: number,
  options: LatexCompletion[],
  sources: readonly ReferenceTarget[],
): CompletionResult | null {
  if (options.length === 0) {
    return null;
  }
  return {
    from,
    options,
    // Fuzzy matching would offer `\infty` for `\n`, so filtering and order are done here.
    filter: false,
    getMatch: () => [0, matchLength],
    update: (_current, _from, _to, context) => latexCompletionSource(context, sources),
  };
}

/**
 * Suggests commands after a backslash, environment names inside `\begin{` and `\end{`, labels
 * inside `\ref{` and the given bibliography `sources` inside `\cite{`.
 */
export function latexCompletionSource(
  context: CompletionContext,
  sources: readonly ReferenceTarget[] = [],
): CompletionResult | null {
  const { state, pos } = context;
  const line = state.doc.lineAt(pos);
  const linePrefix = line.text.slice(0, pos - line.from);

  const environment = /\\(begin|end)[ \t]*\{([A-Za-z]*\*?)$/.exec(linePrefix);
  const reference =
    /\\((?:eq|page)?ref|(?:no)?cite|cite[pt])\*?[ \t]*(?:\[[^\]]*\][ \t]*){0,2}\{([^{}\\]*)$/.exec(linePrefix);
  const command = /(\\+)([A-Za-z]*)$/.exec(linePrefix);
  // In an even run of backslashes the last one ends a `\\` line break.
  const isCommand = command !== null && command[1]!.length % 2 === 1;
  if (!environment && !reference && !isCommand) {
    return null;
  }
  // The name being defined by `\newcommand{\name}` is the author's to choose.
  if (/\\(?:new|provide)command\*?\s*\{?\s*\\[A-Za-z]*$/.test(linePrefix)) {
    return null;
  }

  const text = state.doc.toString();
  const latex = scanLatex(text.slice(0, pos));
  if (latex.isLiteral && environment?.[1] !== 'end') {
    return null;
  }
  if (reference) {
    return completeKey(context, reference[1]!, reference[2]!, text, sources);
  }
  return environment
    ? completeEnvironment(context, environment[2]!, environment[1] === 'end', latex, sources)
    : completeCommand(context, command![2]!, text, latex, sources);
}

/** Lets Enter start a new line when the selected command is already typed in full. */
function enterAfterFullCommand(view: EditorView): boolean {
  const selected = selectedCompletion(view.state) as LatexCompletion | null;
  if (!selected || selected.takesArgs) {
    return false;
  }
  const { head } = view.state.selection.main;
  const typed = view.state.doc.sliceString(head - selected.label.length, head);
  if (typed === selected.label) {
    closeCompletion(view);
  }
  return false; // The next Enter binding accepts the suggestion or breaks the line.
}

/** Moves out of `{...}`, and into the next argument if one follows directly. */
function tabOutOfArgument(view: EditorView): boolean {
  const { main, ranges } = view.state.selection;
  if (!main.empty || ranges.length > 1) {
    return false;
  }
  const next = view.state.doc.sliceString(main.head, main.head + 2);
  if (!/^[}\]]/.test(next)) {
    return false;
  }
  const step = /^[}\]][{[]/.test(next) ? 2 : 1;
  view.dispatch({
    selection: EditorSelection.cursor(main.head + step),
    scrollIntoView: true,
    userEvent: 'select',
  });
  return true;
}

const completionTheme = EditorView.baseTheme({
  '.cm-tooltip.cm-tooltip-autocomplete': {
    overflow: 'hidden',
    boxShadow: '0 8px 24px rgba(0, 0, 0, 0.25)',
  },
  '.cm-tooltip.cm-tooltip-autocomplete > ul': {
    fontFamily: 'inherit',
    maxHeight: '16em',
    minWidth: '280px',
    maxWidth: 'min(560px, 95vw)',
  },
  '.cm-tooltip.cm-tooltip-autocomplete > ul > li': {
    display: 'flex',
    justifyContent: 'space-between',
    gap: '20px',
    padding: '3px 10px',
  },
  '.cm-tooltip-autocomplete .cm-completionMatchedText': {
    textDecoration: 'none',
    fontWeight: '700',
  },
  '.cm-tooltip-autocomplete .cm-completionDetail': {
    overflow: 'hidden',
    textOverflow: 'ellipsis',
    margin: '0',
    fontStyle: 'normal',
    opacity: '0.7',
  },
  '&dark .cm-tooltip-autocomplete > ul > li[aria-selected]': {
    backgroundColor: '#0369a1',
    color: '#ffffff',
  },
  '&light .cm-tooltip-autocomplete > ul > li[aria-selected]': {
    backgroundColor: '#0369a1',
    color: '#ffffff',
  },
});

/** Commands whose empty braces go straight on to suggestions for the argument. */
const COMPLETED_ARGUMENTS =
  /^\\(?:begin|end|ref|eqref|pageref|cite|citep|citet|nocite)$/;

/**
 * Must come before the editor's own keymaps, so that Tab and Enter reach the open list first.
 * `getSources` returns the bibliography entries to offer inside `\cite{`.
 */
export function latexAutocomplete(
  getSources: () => readonly ReferenceTarget[],
): Extension {
  return [
    Prec.highest(
      keymap.of([
        { key: 'Enter', run: enterAfterFullCommand },
        { key: 'Tab', run: acceptCompletion },
      ]),
    ),
    keymap.of([{ key: 'Tab', run: tabOutOfArgument }]),
    autocompletion({
      override: [(context) => latexCompletionSource(context, getSources())],
      activateOnTypingDelay: 0,
      activateOnCompletion: (completion) => COMPLETED_ARGUMENTS.test(completion.label),
      icons: false,
      maxRenderedOptions: 400,
    }),
    completionTheme,
  ];
}
