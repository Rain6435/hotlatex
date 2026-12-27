import type { TexFormat } from './texSession.ts';

export const BEGIN_DOCUMENT = '\\begin{document}';

/** The source up to and including `\begin{document}`, or all of it. */
export function preambleOf(source: string): string {
  const start = source.indexOf(BEGIN_DOCUMENT);
  return start < 0 ? source : source.slice(0, start + BEGIN_DOCUMENT.length);
}

/** The format that `source` asks for. */
export function texFormatOf(source: string): TexFormat {
  return needsXelatex(preambleOf(source)) ? 'xelatex' : 'pdflatex';
}

/** Whether LaTeX source is written for XeLaTeX or LuaLaTeX. All else is taken for pdfLaTeX. */
export function needsXelatex(source: string): boolean {
  if (/^%\s*!\s*T[Ee]X\s+(TS-)?program\s*=\s*(xe|lua)(la)?tex/im.test(source)) {
    return true;
  }
  const code = source.replace(/(^|[^\\])%.*/g, '$1');
  return (
    /\\(usepackage|RequirePackage)\s*(\[[^\]]*\])?\s*\{[^}]*\b(fontspec|unicode-math|polyglossia|xeCJK|mathspec|xltxtra)\b/.test(
      code,
    ) || /\\(setmainfont|documentclass\s*(\[[^\]]*\])?\s*\{ctex)/.test(code)
  );
}
