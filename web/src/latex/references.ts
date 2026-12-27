/** Something `\ref{...}` or `\cite{...}` can point to. */
export interface ReferenceTarget {
  key: string;
  /** What the key stands for, such as a section title or the authors of a source. */
  info: string;
  isEquation?: boolean;
}

/** One `{...}` argument with up to two levels of braces inside it. */
const ARGUMENT = String.raw`\{((?:[^{}]|\{(?:[^{}]|\{[^{}]*\})*\})*)\}`;

/** Drops commands, accents and braces, leaving readable text. */
function plainText(latex: string): string {
  return latex
    .replace(/\\(?:label|cite[pt]?|ref)\s*\{[^{}]*\}/g, '')
    .replace(/\\[A-Za-z]+\s*|\\[^A-Za-z]|[{}$]/g, '')
    .replace(/[\s~]+/g, ' ')
    .trim();
}

/** Every `\label{...}` in the document with what it names, in document order. */
export function findLabels(text: string): ReferenceTarget[] {
  const token = new RegExp(
    String.raw`\\\\|\\%|%[^\n]*` +
      String.raw`|\\(begin|end)\s*\{([^{}\n]*)\}` +
      String.raw`|\\(label)\s*\{([^{}\n]+)\}` +
      String.raw`|\\(chapter|(?:sub){0,2}section|caption)\*?\s*(?:\[[^\]]*\])?\s*${ARGUMENT}`,
    'g',
  );
  const labels = new Map<string, ReferenceTarget>();
  let heading = '';
  // The caption can come after the label, so labels in a float wait for its end.
  let float: { kind: string; caption: string; labels: ReferenceTarget[] } | null = null;
  let equationDepth = 0;

  const addLabel = (key: string): void => {
    if (labels.has(key)) {
      return;
    }
    const target: ReferenceTarget = { key, info: heading };
    if (equationDepth > 0) {
      target.info = 'Equation';
      target.isEquation = true;
    } else if (float) {
      target.info = float.kind;
      float.labels.push(target);
    }
    labels.set(key, target);
  };

  for (const m of text.matchAll(token)) {
    const [, boundary, environment = '', label, labelKey = '', titled, title = ''] = m;
    if (boundary) {
      const name = environment.replace(/\*$/, '');
      if (/^(?:equation|align|gather|multline|eqnarray|flalign|alignat)$/.test(name)) {
        equationDepth = Math.max(0, equationDepth + (boundary === 'begin' ? 1 : -1));
      } else if (name === 'figure' || name === 'table') {
        if (boundary === 'begin') {
          float = { kind: name === 'figure' ? 'Figure' : 'Table', caption: '', labels: [] };
        } else {
          for (const target of float?.caption ? float.labels : []) {
            target.info = `${float!.kind}: ${float!.caption}`;
          }
          float = null;
        }
      }
    } else if (label) {
      addLabel(labelKey.trim());
    } else if (titled) {
      if (titled === 'caption') {
        if (float) {
          float.caption = plainText(title);
        }
      } else {
        heading = plainText(title);
      }
      // A label may also sit inside the title or caption itself.
      for (const inner of title.matchAll(/\\label\s*\{([^{}\n]+)\}/g)) {
        addLabel(inner[1]!.trim());
      }
    }
  }
  return [...labels.values()];
}

function bibField(entry: string, name: string): string {
  const field = new RegExp(
    String.raw`[,\s]${name}\s*=\s*(?:${ARGUMENT}|"([^"]*)"|(\w+))`,
    'i',
  ).exec(entry);
  return (field?.[1] ?? field?.[2] ?? field?.[3] ?? '').trim();
}

/** `Knuth`, `Knuth & Plass` or `Hammer et al.` */
function shortAuthors(authors: string): string {
  if (!authors) {
    return '';
  }
  const surnames = authors.split(/\s+and\s+/).map((author) => {
    const isOrganization = /^\{.*\}$/.test(author);
    const name = plainText(author);
    return isOrganization
      ? name
      : name.includes(',')
        ? name.split(',')[0]!.trim()
        : (name.split(' ').at(-1) ?? name);
  });
  return surnames.length > 2 ? `${surnames[0]} et al.` : surnames.join(' & ');
}

/** The sources in a BibTeX file, in file order. */
export function parseBibSources(bib: string): ReferenceTarget[] {
  const starts = [...bib.matchAll(/^[ \t]*@([A-Za-z]+)\s*[{(]\s*([^\s,{}()="]+)\s*,/gm)];
  return starts.flatMap((start, i) => {
    if (/^(?:comment|string|preamble)$/i.test(start[1]!)) {
      return [];
    }
    const entry = bib.slice(start.index, starts[i + 1]?.index);
    const year = bibField(entry, 'year') || bibField(entry, 'date').slice(0, 4);
    const who = [shortAuthors(bibField(entry, 'author')), year].filter(Boolean).join(' ');
    const title = plainText(bibField(entry, 'title'));
    return [{ key: start[2]!, info: [who, title].filter(Boolean).join(', ') }];
  });
}
