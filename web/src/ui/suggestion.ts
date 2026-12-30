/**
 * A replacement for one place of the document that arrives piece by piece, as from a language
 * model. The source stays untouched until the suggestion is accepted, so that rejecting it costs
 * nothing and accepting it is one step of undo, while the engine typesets it as it arrives.
 */
import { isolateHistory } from '@codemirror/commands';
import { EditorState, Prec, StateEffect, StateField } from '@codemirror/state';
import { Decoration, EditorView, WidgetType, keymap, type DecorationSet } from '@codemirror/view';

import { previewLatex, signaturesOf, type Signatures } from '../latex/streamPreview.ts';

export interface Suggestion {
  /** The range of the source that would be replaced. */
  from: number;
  to: number;
  /** What has arrived so far. */
  text: string;
  /** Whether all of it has arrived. */
  finished: boolean;
  /** What the engine typesets in place of the range until then. */
  preview: string;
  signatures: Signatures;
  /** Whether the range can be replaced piece by piece: not if it opens what it does not close. */
  repairable: boolean;
  /** Aborted when the suggestion goes away, so that the request behind it can be stopped. */
  abort: AbortController;
}

const start = StateEffect.define<{ from: number; to: number; abort: AbortController }>();
const append = StateEffect.define<string>();
const finish = StateEffect.define<null>();
const end = StateEffect.define<null>();

export const suggestionField = StateField.define<Suggestion | null>({
  create: () => null,
  update(value, tr) {
    let next = value;
    if (next && tr.docChanged) {
      // What is typed next to the range stays outside of it.
      const empty = next.from === next.to;
      const from = tr.changes.mapPos(next.from, empty ? -1 : 1);
      const to = empty ? from : Math.max(from, tr.changes.mapPos(next.to, -1));
      next = { ...next, from, to };
    }
    for (const effect of tr.effects) {
      if (effect.is(start)) {
        const { from, to, abort } = effect.value;
        const original = tr.state.sliceDoc(from, to);
        const signatures = signaturesOf(tr.state.sliceDoc(0, from));
        next = {
          from,
          to,
          text: '',
          finished: false,
          preview: original,
          signatures,
          repairable: previewLatex(`${original}\n`, signatures) === `${original}\n`,
          abort,
        };
      } else if (effect.is(append) && next && !next.finished) {
        const text = next.text + effect.value;
        const repaired = next.repairable ? previewLatex(text, next.signatures) : null;
        // Until there is something to show, the last preview stays.
        next = { ...next, text, preview: repaired?.trim() ? repaired : next.preview };
      } else if (effect.is(finish) && next) {
        next = { ...next, finished: true };
      } else if (effect.is(end)) {
        next = null;
      }
    }
    return next;
  },
  provide: (field) => EditorView.decorations.from(field, decorate),
});

/** The source as the engine is to typeset it. */
export function compiledText(state: EditorState): string {
  const s = state.field(suggestionField, false);
  if (!s) return state.doc.toString();
  const shown = s.finished ? s.text : s.preview;
  return state.sliceDoc(0, s.from) + shown + state.sliceDoc(s.to);
}

/**
 * The line of the typeset text that holds line `line` of the editor, or the other way round with
 * `back`. Both count from 0. All lines of the replaced range map to its first one.
 */
export function mapLine(state: EditorState, line: number, back = false): number {
  const s = state.field(suggestionField, false);
  if (!s) return line;
  const first = state.doc.lineAt(s.from).number - 1;
  if (line <= first) return line;
  const count = (text: string): number => text.split('\n').length - 1;
  const inSource = count(state.sliceDoc(s.from, s.to));
  const inPreview = count(s.finished ? s.text : s.preview);
  const [here, there] = back ? [inPreview, inSource] : [inSource, inPreview];
  return line >= first + here ? line - here + there : first;
}

/** Ends the suggestion, with what has arrived in the source if `accept` is set. */
export function endSuggestion(view: EditorView, accept: boolean): boolean {
  const s = view.state.field(suggestionField, false);
  if (!s) return false;
  s.abort.abort();
  view.dispatch(
    accept && s.text !== ''
      ? {
          changes: { from: s.from, to: s.to, insert: s.text },
          effects: end.of(null),
          annotations: isolateHistory.of('full'),
          userEvent: 'input.suggestion',
          filter: false,
        }
      : { effects: end.of(null) },
  );
  return true;
}

export interface SuggestionStream {
  /** Adds the next piece, such as a token. Ignored once the suggestion is finished or gone. */
  write(piece: string): void;
  /** Says that all has arrived. The user can accept or reject before and after that. */
  finish(): void;
  accept(): void;
  reject(): void;
  /** Aborted when the suggestion goes away; pass it to the request to the model. */
  readonly signal: AbortSignal;
}

/**
 * Starts a suggestion that replaces `from` to `to`, or inserts there if they are equal. A
 * suggestion that is still pending is rejected.
 */
export function startSuggestion(view: EditorView, from: number, to = from): SuggestionStream {
  endSuggestion(view, false);
  const abort = new AbortController();
  view.dispatch({ effects: start.of({ from, to, abort }) });
  const active = (): boolean => view.state.field(suggestionField, false)?.abort === abort;
  return {
    write: (piece) => {
      if (active()) view.dispatch({ effects: append.of(piece) });
    },
    finish: () => {
      if (active()) view.dispatch({ effects: finish.of(null) });
    },
    accept: () => {
      if (active()) endSuggestion(view, true);
    },
    reject: () => {
      if (active()) endSuggestion(view, false);
    },
    signal: abort.signal,
  };
}

class SuggestionWidget extends WidgetType {
  private readonly text: string;
  private readonly finished: boolean;

  constructor(text: string, finished: boolean) {
    super();
    this.text = text;
    this.finished = finished;
  }

  override eq(other: SuggestionWidget): boolean {
    return other.text === this.text && other.finished === this.finished;
  }

  override toDOM(view: EditorView): HTMLElement {
    const box = document.createElement('div');
    box.className = 'cm-suggestion';
    const bar = document.createElement('div');
    bar.className = 'cm-suggestion-bar';
    const status = document.createElement('span');
    status.className = 'cm-suggestion-status';
    bar.append(status);
    for (const [label, accept] of [
      ['Accept', true],
      ['Reject', false],
    ] as const) {
      const button = document.createElement('button');
      button.type = 'button';
      button.textContent = label;
      button.title = accept ? 'Accept (Ctrl or ⌘ + Enter)' : 'Reject (Esc)';
      button.addEventListener('click', () => {
        endSuggestion(view, accept);
        view.focus();
      });
      bar.append(button);
    }
    const text = document.createElement('pre');
    box.append(bar, text);
    this.updateDOM(box);
    return box;
  }

  // The buttons stay the same elements while text arrives, so that a click is not lost.
  override updateDOM(box: HTMLElement): boolean {
    box.querySelector('.cm-suggestion-status')!.textContent = this.finished
      ? 'AI suggestion'
      : 'AI is writing…';
    box.querySelector('pre')!.textContent = this.text;
    return true;
  }

  override ignoreEvent(): boolean {
    return true;
  }
}

function decorate(s: Suggestion | null): DecorationSet {
  if (!s) return Decoration.none;
  const widget = Decoration.widget({
    widget: new SuggestionWidget(s.text, s.finished),
    side: 1,
  }).range(s.to);
  const replaced =
    s.from < s.to
      ? [Decoration.mark({ class: 'cm-suggestion-old' }).range(s.from, s.to)]
      : [];
  return Decoration.set([...replaced, widget], true);
}

export const suggestions = [
  suggestionField,
  // The range that is being replaced cannot be edited meanwhile.
  EditorState.changeFilter.of((tr) => {
    const s = tr.startState.field(suggestionField, false);
    return s && s.from < s.to ? [s.from, s.to] : true;
  }),
  Prec.high(
    keymap.of([
      { key: 'Mod-Enter', run: (view) => endSuggestion(view, true) },
      { key: 'Escape', run: (view) => endSuggestion(view, false) },
    ]),
  ),
];
