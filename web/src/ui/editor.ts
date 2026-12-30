import { defaultKeymap, history, historyKeymap, indentWithTab } from '@codemirror/commands';
import {
  HighlightStyle,
  StreamLanguage,
  bracketMatching,
  syntaxHighlighting,
} from '@codemirror/language';
import {
  lintGutter,
  setDiagnostics,
  type Diagnostic as CmDiagnostic,
} from '@codemirror/lint';
import { highlightSelectionMatches, searchKeymap } from '@codemirror/search';
import {
  Annotation,
  Compartment,
  EditorSelection,
  EditorState,
} from '@codemirror/state';
import {
  EditorView,
  highlightActiveLine,
  highlightActiveLineGutter,
  keymap,
  lineNumbers,
} from '@codemirror/view';
import { tags } from '@lezer/highlight';

import { latexAutocomplete } from '../latex/autocomplete.ts';
import { parseBibSources, type ReferenceTarget } from '../latex/references.ts';
import type { Utf8EditDelta, WasmDiagnostic } from '../types/protocol.ts';
import { lineColUtf16ToUtf8Col, utf16RangeToUtf8Range } from '../utils/utf8.ts';
import {
  compiledText,
  endSuggestion,
  mapLine,
  startSuggestion,
  suggestionField,
  suggestions,
  type SuggestionStream,
} from './suggestion.ts';

const externalReloadAnnotation = Annotation.define<boolean>();

interface LatexStreamState {
  mathDepth: number;
}

const latexLanguage = StreamLanguage.define<LatexStreamState>({
  startState: () => ({ mathDepth: 0 }),
  token(stream, state) {
    if (stream.sol() && stream.peek() === '%') {
      stream.skipToEnd();
      return 'comment';
    }
    if (stream.peek() === '%') {
      stream.skipToEnd();
      return 'comment';
    }

    if (stream.match('$$')) {
      state.mathDepth = state.mathDepth === 0 ? 2 : 0;
      return 'keyword';
    }
    if (stream.match('$')) {
      state.mathDepth = state.mathDepth === 0 ? 1 : 0;
      return 'keyword';
    }

    if (stream.match('\\[') || stream.match('\\]')) {
      state.mathDepth = stream.current() === '\\[' ? 2 : 0;
      return 'keyword';
    }

    if (stream.match(/\\[A-Za-z@]+\*?/)) {
      const cmd = stream.current();
      if (
        cmd === '\\begin' ||
        cmd === '\\end' ||
        cmd === '\\documentclass' ||
        cmd === '\\usepackage' ||
        cmd === '\\section' ||
        cmd === '\\subsection' ||
        cmd === '\\subsubsection' ||
        cmd === '\\title' ||
        cmd === '\\author' ||
        cmd === '\\date' ||
        cmd === '\\maketitle' ||
        cmd === '\\newpage'
      ) {
        return 'keyword';
      }
      return state.mathDepth > 0 ? 'atom' : 'variableName';
    }

    if (stream.match(/\\./)) {
      return 'escape';
    }

    if (stream.match(/[{}[\]]/)) {
      return 'bracket';
    }

    if (stream.match(/[&^_~]/)) {
      return 'operator';
    }

    if (stream.match(/\d+(\.\d+)?/)) {
      return 'number';
    }

    stream.next();
    return state.mathDepth > 0 ? 'string' : null;
  },
});

const darkHighlight = HighlightStyle.define([
  { tag: tags.keyword, color: '#60a5fa', fontWeight: '600' },
  { tag: tags.variableName, color: '#38bdf8' },
  { tag: tags.atom, color: '#c084fc' },
  { tag: tags.comment, color: '#64748b', fontStyle: 'italic' },
  { tag: tags.string, color: '#fbbf24' },
  { tag: tags.number, color: '#34d399' },
  { tag: tags.bracket, color: '#cbd5e1' },
  { tag: tags.operator, color: '#f472b6' },
  { tag: tags.escape, color: '#a78bfa' },
]);

const lightHighlight = HighlightStyle.define([
  { tag: tags.keyword, color: '#1d4ed8', fontWeight: '600' },
  { tag: tags.variableName, color: '#0369a1' },
  { tag: tags.atom, color: '#7e22ce' },
  { tag: tags.comment, color: '#64748b', fontStyle: 'italic' },
  { tag: tags.string, color: '#b45309' },
  { tag: tags.number, color: '#047857' },
  { tag: tags.bracket, color: '#334155' },
  { tag: tags.operator, color: '#be185d' },
  { tag: tags.escape, color: '#6d28d9' },
]);

const darkTheme = EditorView.theme(
  {
    '&': {
      height: '100%',
      backgroundColor: '#0b1120',
      color: '#e2e8f0',
      fontSize: '13.5px',
      fontFamily:
        '"JetBrains Mono", "Fira Code", "Cascadia Code", ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, monospace',
    },
    '.cm-scroller': {
      overflow: 'auto',
      lineHeight: '1.6',
      paddingBottom: '48px',
    },
    '.cm-content': {
      padding: '12px 0',
      caretColor: '#38bdf8',
    },
    '.cm-gutters': {
      backgroundColor: '#0f172a',
      color: '#64748b',
      borderRight: '1px solid #1e293b',
      userSelect: 'none',
    },
    '.cm-activeLine': {
      backgroundColor: 'rgba(56, 189, 248, 0.08)',
    },
    '.cm-activeLineGutter': {
      backgroundColor: 'rgba(56, 189, 248, 0.14)',
      color: '#e2e8f0',
    },
    '.cm-selectionBackground, &.cm-focused .cm-selectionBackground': {
      backgroundColor: 'rgba(56, 189, 248, 0.25)',
    },
    '.cm-cursor': {
      borderLeftColor: '#38bdf8',
      borderLeftWidth: '2px',
    },
    '.cm-matchingBracket': {
      backgroundColor: 'rgba(251, 191, 36, 0.22)',
      outline: '1px solid rgba(251, 191, 36, 0.5)',
    },
    '.cm-tooltip': {
      backgroundColor: '#1e293b',
      border: '1px solid #334155',
      color: '#f1f5f9',
      borderRadius: '6px',
    },
  },
  { dark: true },
);

const lightTheme = EditorView.theme(
  {
    '&': {
      height: '100%',
      backgroundColor: '#ffffff',
      color: '#0f172a',
      fontSize: '13.5px',
      fontFamily:
        '"JetBrains Mono", "Fira Code", "Cascadia Code", ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, monospace',
    },
    '.cm-scroller': {
      overflow: 'auto',
      lineHeight: '1.6',
      paddingBottom: '48px',
    },
    '.cm-content': {
      padding: '12px 0',
      caretColor: '#0284c7',
    },
    '.cm-gutters': {
      backgroundColor: '#f8fafc',
      color: '#64748b',
      borderRight: '1px solid #e2e8f0',
      userSelect: 'none',
    },
    '.cm-activeLine': {
      backgroundColor: 'rgba(14, 165, 233, 0.08)',
    },
    '.cm-activeLineGutter': {
      backgroundColor: 'rgba(14, 165, 233, 0.14)',
      color: '#0f172a',
    },
    '.cm-selectionBackground, &.cm-focused .cm-selectionBackground': {
      backgroundColor: 'rgba(14, 165, 233, 0.2)',
    },
    '.cm-cursor': {
      borderLeftColor: '#0284c7',
      borderLeftWidth: '2px',
    },
    '.cm-matchingBracket': {
      backgroundColor: 'rgba(245, 158, 11, 0.2)',
      outline: '1px solid rgba(245, 158, 11, 0.5)',
    },
    '.cm-tooltip': {
      backgroundColor: '#ffffff',
      border: '1px solid #cbd5e1',
      color: '#0f172a',
      borderRadius: '6px',
    },
  },
  { dark: false },
);

export interface LatexEditorOptions {
  parent: HTMLElement;
  initialDoc: string;
  theme: 'dark' | 'light';
  onEdit: (edits: Utf8EditDelta[], nextDoc: string) => void;
  onCursorMove: (line0: number, colUtf8: number) => void;
}

/**
 * CodeMirror 6 LaTeX editor emitting exact minimal UTF-8 byte deltas on every edit
 * and debounced UTF-8 cursor coordinates for forward sync.
 */
export class LatexEditor {
  private readonly view: EditorView;
  private readonly themeCompartment = new Compartment();
  private readonly highlightCompartment = new Compartment();
  private cursorTimer: number | null = null;
  private citationSources: ReferenceTarget[] = [];
  private readonly onCursorMove: (line0: number, colUtf8: number) => void;

  constructor(options: LatexEditorOptions) {
    this.onCursorMove = options.onCursorMove;

    const updateListener = EditorView.updateListener.of((update) => {
      const isReload = update.transactions.some((tr) =>
        tr.annotation(externalReloadAnnotation),
      );

      if (update.docChanged && !isReload) {
        const oldDoc = update.startState.doc.toString();
        const rawChanges: Array<{
          fromA: number;
          toA: number;
          replacement: string;
        }> = [];

        update.changes.iterChanges((fromA, toA, _fromB, _toB, inserted) => {
          rawChanges.push({
            fromA,
            toA,
            replacement: inserted.toString(),
          });
        });

        // Apply reverse offset order so multi-cursor hunks never shift earlier UTF-8 offsets.
        rawChanges.sort((a, b) => b.fromA - a.fromA);
        const deltas: Utf8EditDelta[] = rawChanges.map((change) => {
          const { startByte, endByte } = utf16RangeToUtf8Range(
            oldDoc,
            change.fromA,
            change.toA,
          );
          return {
            startByte,
            endByte,
            replacement: change.replacement,
          };
        });

        if (deltas.length > 0) {
          options.onEdit(deltas, update.state.doc.toString());
        }
      }

      // A suggestion changes what is typeset without changing the document.
      if (
        !update.docChanged &&
        update.startState.field(suggestionField) !== update.state.field(suggestionField)
      ) {
        options.onEdit([], update.state.doc.toString());
      }

      if (update.selectionSet && !isReload) {
        this.scheduleCursorSync(update.state);
      }
    });

    const isDark = options.theme === 'dark';
    this.view = new EditorView({
      parent: options.parent,
      state: EditorState.create({
        doc: options.initialDoc,
        extensions: [
          lineNumbers(),
          highlightActiveLineGutter(),
          highlightActiveLine(),
          history(),
          bracketMatching(),
          // Marking every other `x` would hide the one symbol a click on the page selected.
          highlightSelectionMatches({ minSelectionLength: 3 }),
          lintGutter(),
          latexLanguage,
          suggestions,
          latexAutocomplete(() => this.citationSources),
          EditorView.lineWrapping,
          this.themeCompartment.of(isDark ? darkTheme : lightTheme),
          this.highlightCompartment.of(
            syntaxHighlighting(isDark ? darkHighlight : lightHighlight),
          ),
          keymap.of([
            indentWithTab,
            ...defaultKeymap,
            ...historyKeymap,
            ...searchKeymap,
          ]),
          updateListener,
        ],
      }),
    });
  }

  getValue(): string {
    return this.view.state.doc.toString();
  }

  /** The text to typeset: that of the editor, with a pending suggestion in its place. */
  getCompileValue(): string {
    return compiledText(this.view.state);
  }

  /**
   * Starts a suggestion that replaces the selection, or inserts at the cursor. For an empty
   * selection outside of the document body, it goes to the end of the body.
   */
  suggestAtSelection(): SuggestionStream {
    const { from, to } = this.view.state.selection.main;
    let at = { from, to };
    if (from === to) {
      const text = this.view.state.doc.toString();
      const begin = text.indexOf('\\begin{document}');
      const end = text.lastIndexOf('\\end{document}');
      const line = this.view.state.doc.lineAt(from);
      const inBody = begin < 0 || (from > begin && (end < 0 || from <= end));
      const pos = inBody ? (from === line.from ? from : line.to) : end >= 0 ? end : text.length;
      at = { from: pos, to: pos };
    }
    const stream = startSuggestion(this.view, at.from, at.to);
    this.view.dispatch({ effects: EditorView.scrollIntoView(at.from, { y: 'center' }) });
    return stream;
  }

  /** As `suggestAtSelection`, for a range of the document. */
  suggest(from: number, to = from): SuggestionStream {
    return startSuggestion(this.view, from, to);
  }

  setDocument(text: string): void {
    endSuggestion(this.view, false);
    this.view.dispatch({
      changes: { from: 0, to: this.view.state.doc.length, insert: text },
      selection: EditorSelection.cursor(0),
      annotations: externalReloadAnnotation.of(true),
      filter: false,
    });
  }

  /** Sets the BibTeX files whose entries are suggested inside `\cite{`. */
  setBibliography(bibFiles: string[]): void {
    this.citationSources = bibFiles.flatMap(parseBibSources);
  }

  setTheme(theme: 'dark' | 'light'): void {
    const isDark = theme === 'dark';
    this.view.dispatch({
      effects: [
        this.themeCompartment.reconfigure(isDark ? darkTheme : lightTheme),
        this.highlightCompartment.reconfigure(
          syntaxHighlighting(isDark ? darkHighlight : lightHighlight),
        ),
      ],
    });
  }

  setDiagnostics(diagnostics: WasmDiagnostic[]): void {
    const doc = this.view.state.doc;
    const cmDiagnostics: CmDiagnostic[] = [];

    for (const d of diagnostics) {
      if (!d.location) {
        continue;
      }
      const source = mapLine(this.view.state, d.location.line, true);
      const lineNum = Math.max(1, Math.min(doc.lines, source + 1));
      const line = doc.line(lineNum);
      const from = Math.min(
        line.to,
        line.from + Math.max(0, d.location.colUtf16),
      );
      const to =
        from < line.to ? Math.min(line.to, from + Math.max(1, findTokenLen(line.text, from - line.from))) : from;

      const message = d.suggestion ? `${d.message}\nHint: ${d.suggestion}` : d.message;
      cmDiagnostics.push({
        from,
        to: Math.max(from, to),
        severity: d.severity,
        message,
        source: 'hlx',
      });
    }

    this.view.dispatch(setDiagnostics(this.view.state, cmDiagnostics));
  }

  /** Positions given to `jumpTo` and `selectRange` are those of the typeset text. */
  jumpTo(line0: number, colUtf16: number): void {
    this.selectRange(line0, colUtf16, line0, colUtf16);
  }

  /**
   * Selects the source between two positions and scrolls it into view. An empty range only moves
   * the cursor.
   */
  selectRange(
    startLine0: number,
    startColUtf16: number,
    endLine0: number,
    endColUtf16: number,
  ): void {
    // A cursor move still waiting to sync would replace the highlight of the clicked word.
    if (this.cursorTimer !== null) {
      window.clearTimeout(this.cursorTimer);
      this.cursorTimer = null;
    }
    const source = (line: number): number => mapLine(this.view.state, line, true);
    const from = this.positionAt(source(startLine0), startColUtf16);
    const to = Math.max(from, this.positionAt(source(endLine0), endColUtf16));

    this.view.dispatch({
      selection: EditorSelection.range(from, to),
      effects: EditorView.scrollIntoView(from, { y: 'center' }),
      annotations: externalReloadAnnotation.of(true),
    });
    // On a touch screen, this would open the keyboard over the source.
    if (!window.matchMedia('(pointer: coarse)').matches) {
      this.view.focus();
    }
  }

  private positionAt(line0: number, colUtf16: number): number {
    const doc = this.view.state.doc;
    const line = doc.line(Math.max(1, Math.min(doc.lines, line0 + 1)));
    return Math.min(line.to, line.from + Math.max(0, colUtf16));
  }

  dispose(): void {
    if (this.cursorTimer !== null) {
      window.clearTimeout(this.cursorTimer);
      this.cursorTimer = null;
    }
    this.view.destroy();
  }

  private scheduleCursorSync(state: EditorState): void {
    if (this.cursorTimer !== null) {
      window.clearTimeout(this.cursorTimer);
    }
    this.cursorTimer = window.setTimeout(() => {
      this.cursorTimer = null;
      const head = state.selection.main.head;
      const line = state.doc.lineAt(head);
      const colUtf16 = head - line.from;
      const colUtf8 = lineColUtf16ToUtf8Col(line.text, colUtf16);
      this.onCursorMove(mapLine(state, line.number - 1), colUtf8);
    }, 60);
  }
}

function findTokenLen(lineText: string, col: number): number {
  if (col >= lineText.length) {
    return 1;
  }
  const rest = lineText.slice(col);
  const match = rest.match(/^\\[A-Za-z@]+\*?|^[^\s{}]+/);
  return match ? match[0].length : 1;
}
