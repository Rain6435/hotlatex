/**
 * Whether BibTeX could not find a `.bib` or `.bst` file, going by its log. Papers from arXiv often
 * come with the finished `.bbl` file only, which is then better than the output of that run.
 */
export function lacksSources(log: string): boolean {
  return /^I couldn't open (database|style) file /m.test(log);
}
