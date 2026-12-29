/** PostScript figure as pdfTeX can include it; `pdf` is `null` if the file is not PostScript. */
export interface ConvertedFigure {
  pdf: Uint8Array | null;
  warnings: string[];
}

const CONVERTED = '-eps-converted-to.pdf';

/**
 * Files of the project, and what earlier engine runs wrote.
 *
 * pdfTeX reads no PostScript. LaTeX's `epstopdf` package lets Ghostscript write
 * `figure-eps-converted-to.pdf` beside a figure. Here that file seems to exist already, and is made
 * when pdfTeX opens it.
 */
export class ProjectFiles extends Map<string, Uint8Array> {
  readonly #convert: (source: Uint8Array) => ConvertedFigure;
  /** Files that the project came with. */
  readonly #supplied: ReadonlyMap<string, Uint8Array>;

  /** `convert` should remember its results, as files are compared by their identity. */
  constructor(
    files: Iterable<[string, Uint8Array]>,
    convert: (source: Uint8Array) => ConvertedFigure,
  ) {
    super();
    this.#convert = convert;
    for (const [path, bytes] of files) {
      this.set(path, bytes);
    }
    this.#supplied = new Map(this);
  }

  /** Puts a file that a program wrote in place of the project's own, which `null` brings back. */
  setOutput(path: string, output: Uint8Array | null): void {
    const bytes = output ?? this.#supplied.get(path);
    const previous = super.get(path);
    if (!bytes) {
      this.delete(path);
    } else if (!previous || !sameBytes(previous, bytes)) {
      // An unchanged file keeps its identity, by which a pass is compared with the files it read.
      this.set(path, bytes);
    }
  }

  override get(path: string): Uint8Array | undefined {
    return super.get(path) ?? this.#figure(path)?.pdf ?? undefined;
  }

  /** What the figure lacks that pdfTeX reads from `path`. */
  warnings(path: string): string[] {
    return super.has(path) ? [] : (this.#figure(path)?.warnings ?? []);
  }

  #figure(path: string): ConvertedFigure | undefined {
    const original = originalOf(path);
    const source = original === null ? undefined : super.get(original);
    return source && this.#convert(source);
  }
}

/** Path of the figure that a file named by `epstopdf` is made of. */
export function originalOf(path: string): string | null {
  return path.endsWith(CONVERTED) ? `${path.slice(0, -CONVERTED.length)}.eps` : null;
}

/** Path that `epstopdf` gives to the PDF file of a figure. */
export function convertedName(path: string): string | null {
  return path.endsWith('.eps') ? `${path.slice(0, -'.eps'.length)}${CONVERTED}` : null;
}

export function sameBytes(a: Uint8Array, b: Uint8Array): boolean {
  return a.length === b.length && a.every((byte, i) => byte === b[i]);
}
