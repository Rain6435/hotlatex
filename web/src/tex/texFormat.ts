import { isSource, type ReadRecord, type WorkFiles } from './engineHost.ts';
import { convertedName, originalOf } from './projectFiles.ts';

/**
 * Macros of TeX for one engine: LaTeX or plain TeX for pdfTeX, or LaTeX for LuaHBTeX or XeTeX.
 * `pdflatex` is XeTeX with 8-bit fonts, which only looks like pdfLaTeX. It is for documents that
 * pdfTeX cannot typeset, and for servers without pdfTeX. `pdftex-latex` is for documents that go
 * through dvips, and gives pages in DVI.
 */
export type TexFormat =
  | 'pdftex-pdflatex'
  | 'pdftex-latex'
  | 'pdftex-plain'
  | 'luahbtex-lualatex'
  | 'pdflatex'
  | 'xelatex';

export type TexEngine = 'pdftex' | 'luahbtex' | 'xetex';

export function engineOf(format: TexFormat): TexEngine {
  if (format === 'luahbtex-lualatex') {
    return 'luahbtex';
  }
  return format.startsWith('pdftex-') ? 'pdftex' : 'xetex';
}

export const BEGIN_DOCUMENT = '\\begin{document}';

/** The source up to and including `\begin{document}`, or all of it. */
export function preambleOf(source: string): string {
  const start = source.indexOf(BEGIN_DOCUMENT);
  return start < 0 ? source : source.slice(0, start + BEGIN_DOCUMENT.length);
}

/** The format that `source` asks for. */
export function texFormatOf(source: string): TexFormat {
  // Comments of plain TeX documents may mention `\begin{document}` too.
  if (isPlain(source)) {
    return 'pdftex-plain';
  }
  return latexFormatOf(preambleOf(source));
}

/**
 * Whether the source is written for plain TeX or AMS-TeX. A file that shows neither is taken for
 * LaTeX, such as one that only has `\input`.
 */
export function isPlain(source: string): boolean {
  let found = false;
  for (const line of source.split('\n')) {
    const code = withoutComment(line);
    let before = '';
    for (const { 0: match, 1: command, index } of code.matchAll(/\\([A-Za-z]+|.)/gsu)) {
      // Documents define commands of their own with names that LaTeX has too, and vice versa.
      const isDefined = /^([gex]?def|let)$/.test(before);
      before = command!;
      if (isDefined) {
        continue;
      }
      const argument = code.slice(index + match.length).trimStart();
      switch (command) {
        case 'input':
          if (argument.startsWith('amstex')) {
            return true;
          }
          break;
        case 'documentstyle':
          // AMS-TeX uses the same command as LaTeX 2.09.
          return argument.startsWith('{amsppt}');
        case 'documentclass':
        case 'usepackage':
        case 'RequirePackage':
          return false;
        case 'begin':
          if (argument.startsWith('{document}')) {
            return false;
          }
          break;
        case 'end':
          if (argument.startsWith('{document}')) {
            return false;
          }
          found ||= argument === '';
          break;
        case 'bye':
        case 'magnification':
        case 'headline':
        case 'footline':
        case 'beginsection':
          found = true;
      }
    }
  }
  return found;
}

/** Packages that say little or nothing about why they do not work with another engine. */
const LUALATEX_PACKAGES = new Set([
  'chickenize',
  'emoji',
  'lua-ul',
  'luacode',
  'luacolor',
  'lualatex-math',
  'luamplib',
  'luaotfload',
  'luatexbase',
  'luatexja',
  'luatexja-fontspec',
  'luatexja-preset',
  'luatextra',
]);
const XELATEX_PACKAGES = new Set([
  'fontspec',
  'unicode-math',
  'polyglossia',
  'xeCJK',
  'mathspec',
  'xltxtra',
]);

/** The format for a LaTeX preamble. What shows neither XeLaTeX nor LuaLaTeX is for pdfLaTeX. */
function latexFormatOf(preamble: string): TexFormat {
  // Editors read this as well.
  const program =
    /^%\s*!\s*TEX\s+(?:TS-)?program\s*=\s*(?:(xe|lua)(?:hb)?(?:la)?tex|(latex|dvips)\b)/im.exec(preamble);
  if (program?.[2]) {
    return 'pdftex-latex';
  }
  if (program) {
    return program[1]!.toLowerCase() === 'xe' ? 'xelatex' : 'luahbtex-lualatex';
  }
  const code = preamble.split('\n').map(withoutComment).join('\n');
  const packages = [
    ...code.matchAll(/\\(?:usepackage|RequirePackage)\s*(?:\[[^\]]*\])?\s*\{([^}]*)\}/g),
  ].flatMap(([, list]) => list!.split(',').map((name) => name.trim()));
  const documentClass =
    /\\documentclass\s*(?:\[[^\]]*\])?\s*\{\s*([^}]*)\}/.exec(code)?.[1] ?? '';
  // Documents for several engines ask which one it is before they load such packages.
  const isForSeveral = /\\if(luatex|LuaTeX|luahbtex|LuaHBTeX)/.test(code);
  const hasLua =
    packages.some((name) => LUALATEX_PACKAGES.has(name)) || code.includes('\\directlua');
  if ((hasLua && !isForSeveral) || /^(ltjs|ltjt|letgut|novel)/.test(documentClass)) {
    return 'luahbtex-lualatex';
  }
  const hasXelatex =
    packages.some((name) => XELATEX_PACKAGES.has(name)) ||
    code.includes('\\setmainfont') ||
    documentClass.startsWith('ctex');
  if (hasXelatex) {
    return 'xelatex';
  }
  const output = new RegExp(PDF_OUTPUT).exec(code.slice(0, PDF_OUTPUT_RANGE));
  return output?.[1] === '0' ? 'pdftex-latex' : 'pdftex-pdflatex';
}

/**
 * Where arXiv wants to know whether a document is for pdfTeX; not a question such as
 * `\ifnum\pdfoutput=1`.
 */
export const PDF_OUTPUT = /(?<!\\ifnum\s*)\\pdfoutput\s*=?\s*([01])/g;
/** Characters in which that is looked for; arXiv wants it in the first lines. */
export const PDF_OUTPUT_RANGE = 4096;

function withoutComment(line: string): string {
  return line.replace(/^((?:[^\\%]|\\.)*)%.*$/s, '$1');
}

/** Whether the log of another format says that the document needs XeLaTeX. */
export function asksForXelatex(log: string): boolean {
  return (
    // Written by the `pdflatex` format when a package loads OpenType fonts.
    log.includes('hlx: this document needs xelatex') ||
    // Written with pdfTeX by `fontspec`, which other packages for OpenType fonts load.
    log.includes('The fontspec package requires either XeTeX or')
  );
}

/**
 * Whether the log of another format says that the document needs LuaLaTeX, and that XeLaTeX would
 * not do.
 */
export function asksForLualatex(log: string): boolean {
  // Errors begin with `! `, or with the file and the line.
  for (const { 0: start, index } of log.matchAll(/^(?:! |[^\n]+?:\d+: )/gm)) {
    const error = log.slice(index + start.length, index + start.length + LONGEST_ERROR);
    const undefinedCommand = /^Undefined control sequence\.\n([^\n]*)/.exec(error);
    if (undefinedCommand) {
      if (/\\(directlua|latelua|luafunction)\s*$/.test(undefinedCommand[1]!)) {
        return true;
      }
      continue;
    }
    // What follows the first sentence are hints.
    const message = error.split(/\.\s|\n\n/, 1)[0]!.replace(/\s+/g, ' ');
    // `hyperref` says the last one about options for dvips.
    const isForOthers = /xetex|xelatex|xe\/lua|pdftex or luatex is running/i.test(message);
    if (/luatex|lualatex|luahbtex/i.test(message) && !isForOthers) {
      return true;
    }
  }
  return false;
}

const LONGEST_ERROR = 1000;

/** Packages and classes whose pictures are PostScript, which pdfTeX leaves out. */
const DVIPS_FILES =
  /\([^\s()]*\/(?:auto-pst-pdf|axodraw|axodraw4j|eepic|feynarts|psfrag|pst-pdf|pstcol|pstricks)\.sty|\([^\s()]*\/(?:powerdot|prosper)\.cls|\([^\s()]*\/pstricks\.tex/;

/**
 * Whether the document needs another engine only for the links of hyperref's `hypertex` driver,
 * which dvips leaves out.
 */
export function asksForHypertex(log: string): boolean {
  const joined = log.replaceAll('\n', '');
  return joined.includes("Wrong DVI mode driver option `hypertex'") && !DVIPS_FILES.test(joined);
}

/**
 * Whether a run of pdfTeX looked for figures that only `dvips` draws, and pdfTeX does not, or told
 * LaTeX that another program follows it. `reads` is what the run read of the project `files`.
 */
export function isForDvips(
  log: string,
  reads: ReadonlyMap<string, ReadRecord>,
  files: WorkFiles,
): boolean {
  // TeX breaks its lines anywhere.
  const joined = log.replaceAll('\n', '');
  if (
    joined.includes('hyperref Error: Wrong DVI mode driver option') ||
    joined.includes('LaTeX Error: Backend request inconsistent with engine') ||
    DVIPS_FILES.test(joined)
  ) {
    return true;
  }
  const leavesOutSpecials = log.includes('Non-PDF special ignored');
  for (const [path, { contents }] of reads) {
    if (!contents) {
      // pdfLaTeX tries this extension last, and dvips has one more.
      if (path.endsWith('.eps') && files.get(path.replace(/eps$/, 'ps'))) {
        return true;
      }
      continue;
    }
    // Packages such as epsfig read the bounding box and leave the rest to dvips.
    const converted = convertedName(path);
    if (converted === null ? /\.e?ps$/i.test(path) : !reads.has(converted)) {
      return true;
    }
    // Handwritten specials, which pdfTeX leaves out.
    if (
      leavesOutSpecials &&
      isSource(path) &&
      DVIPS_SPECIALS.test(new TextDecoder('latin1').decode(contents))
    ) {
      return true;
    }
  }
  return false;
}

/** How specials begin that only dvips takes. */
const DVIPS_SPECIALS = /\{(PS|ps)file=|\\special\{(ps:|"|!|em:|pn)/;

/** Whether the log says that the document chose the other kind of output than its format has. */
export function hasOtherOutput(log: string, format: TexFormat): boolean {
  const [name] = log.replaceAll('\n', '').split('Output written on ').pop()!.split(' (');
  return (
    log.includes('Output written on ') &&
    ((format === 'pdftex-pdflatex' && name!.endsWith('.dvi')) ||
      (format === 'pdftex-latex' && name!.endsWith('.pdf')))
  );
}

/** Whether the log of LaTeX for dvips says that it found figures which only pdfLaTeX takes. */
export function rejectsFigures(log: string): boolean {
  return (
    log.includes('LaTeX Error: Cannot determine size of graphic') ||
    log.includes('LaTeX Error: Unknown graphics extension')
  );
}

/** Whether a run wanted figures that the project has for pdfTeX only. */
export function hasFiguresForPdf(
  reads: ReadonlyMap<string, ReadRecord>,
  files: WorkFiles,
): boolean {
  for (const [path, { contents }] of reads) {
    if (files.has(originalOf(path) ?? '')) {
      continue;
    }
    // LaTeX for dvips tries `.eps` last.
    const [, stem] = (contents ? /^(.*)\.(?:pdf|png|jpe?g)$/ : /^(.*)\.eps$/).exec(path) ?? [];
    const has = (extension: string) => files.has(`${stem}.${extension}`);
    if (
      stem !== undefined &&
      ['pdf', 'png', 'jpg', 'jpeg'].some(has) &&
      !['eps', 'ps'].some(has)
    ) {
      return true;
    }
  }
  return false;
}

/** Lines of the source that may decide which engine can typeset the document. */
export function setupLines(source: string): string {
  const words =
    /\\document|\{document\}|[Pp]ackage|\\input|\\include|\\def|command|\\if|\\fi|\\special|psf|PSf/;
  return source
    .split('\n')
    .filter((line) => words.test(line))
    .join('\n');
}
