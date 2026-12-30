import { history, undo } from '@codemirror/commands';
import { EditorState, type Transaction, type TransactionSpec } from '@codemirror/state';
import type { EditorView } from '@codemirror/view';
import { describe, expect, it } from 'vitest';

import { compiledText, mapLine, startSuggestion, suggestions } from './suggestion.ts';

/** Enough of an editor view to run a suggestion without a page. */
function editor(doc: string) {
  const view = {
    state: EditorState.create({ doc, extensions: [history(), suggestions] }),
    dispatch(...specs: (TransactionSpec | Transaction)[]) {
      view.state = view.state.update(...(specs as TransactionSpec[])).state;
    },
  };
  return { view, editorView: view as unknown as EditorView };
}

const DOC = 'one\nold text\nlast';

describe('suggestion', () => {
  it('typesets the reply in place while the source stays', () => {
    const { view, editorView } = editor(DOC);
    const stream = startSuggestion(editorView, 4, 12);
    expect(compiledText(view.state)).toBe(DOC);
    stream.write('\\textbf{ne');
    expect(view.state.doc.toString()).toBe(DOC);
    expect(compiledText(view.state)).toBe('one\n\\textbf{ne}\nlast');
    stream.write('w}\n\\textb');
    stream.finish();
    // All has arrived, so it is typeset as it is, errors and all.
    expect(compiledText(view.state)).toBe('one\n\\textbf{new}\n\\textb\nlast');
  });

  it('accepts in one step of undo', () => {
    const { view, editorView } = editor(DOC);
    const stream = startSuggestion(editorView, 4, 12);
    stream.write('new ');
    stream.write('text');
    stream.accept();
    expect(view.state.doc.toString()).toBe('one\nnew text\nlast');
    expect(stream.signal.aborted).toBe(true);
    undo(view);
    expect(view.state.doc.toString()).toBe(DOC);
  });

  it('leaves the source alone when rejected, and ignores what comes later', () => {
    const { view, editorView } = editor(DOC);
    const stream = startSuggestion(editorView, 4);
    stream.write('new ');
    stream.reject();
    stream.write('more');
    expect(view.state.doc.toString()).toBe(DOC);
    expect(compiledText(view.state)).toBe(DOC);
    expect(stream.signal.aborted).toBe(true);
  });

  it('lets the rest of the document be edited meanwhile', () => {
    const { view, editorView } = editor(DOC);
    const stream = startSuggestion(editorView, 4, 12);
    stream.write('new');
    view.dispatch({ changes: { from: 0, insert: 'zero\n' } });
    view.dispatch({ changes: { from: view.state.doc.length, insert: '!' } });
    // The range itself is protected.
    view.dispatch({ changes: { from: 10, to: 12, insert: 'xx' } });
    expect(compiledText(view.state)).toBe('zero\none\nnew\nlast!');
    stream.accept();
    expect(view.state.doc.toString()).toBe('zero\none\nnew\nlast!');
  });

  it('keeps the original until a range that opens more than it closes can be replaced', () => {
    const { view, editorView } = editor('\\begin{center}\nx\n\\end{center}');
    const stream = startSuggestion(editorView, 0, 16);
    stream.write('\\begin{flushleft}\ny\n');
    expect(compiledText(view.state)).toBe('\\begin{center}\nx\n\\end{center}');
  });

  it('maps lines between the source and the typeset text', () => {
    const { view, editorView } = editor(DOC);
    const stream = startSuggestion(editorView, 4, 12);
    stream.write('a\nb\nc');
    expect(mapLine(view.state, 0)).toBe(0);
    expect(mapLine(view.state, 2)).toBe(4);
    expect(mapLine(view.state, 4, true)).toBe(2);
    expect(mapLine(view.state, 3, true)).toBe(1);
  });
});
