# LaTeX coverage

Compares both engines with a real TeX Live. `documents/` has small documents, one feature each.

```bash
# SITE is a built web app that includes the TeX files, such as web/demo/dist.
# PLAYWRIGHT is a folder whose node_modules has Playwright.
PLAYWRIGHT=/path node run.mjs SITE documents /tmp/coverage   # both engines
python3 reference.py documents /tmp/coverage                 # needs a full TeX Live
python3 compare.py /tmp/coverage xetex reference
python3 compare.py /tmp/coverage builtin reference
```

A document can also be a folder whose file `MAIN` names the main file. This is how the arXiv papers of
`arxiv-sample.json` were tested; the papers themselves are not in the repository, because most of
their licences do not allow it.

`compare.py` looks at page counts and the places of words, not at graphics, fonts or links.
The small documents were written to probe suspected gaps, so their pass rate is no measure of how many
real documents work. That takes the corpus of [T23](../../docs/tasks/T23-reference-corpus-and-scoreboard.md).
