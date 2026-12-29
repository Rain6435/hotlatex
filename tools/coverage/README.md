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

A document can also be a folder whose file `MAIN` names the main file. This is how the papers are tested.

`compare.py` looks at page counts and the places of words, not at graphics, fonts or links.
The small documents were written to probe suspected gaps, so their pass rate is no measure of how many
real documents work. That is what the papers are for.

## Scoreboard with arXiv papers

`corpus.json` lists 200 papers, picked by chance with the rule in `arxiv_select.py`. The papers are not in
the repository, because most of their licences do not allow it, and must not be added.

```bash
CORPUS=/tmp/corpus                                           # outside of the repository, 2 GB
python3 -I arxiv_fetch.py corpus.json $CORPUS                # half an hour, as arXiv asks for slow clients
python3 -I reference.py $CORPUS/docs $CORPUS/out             # needs a full TeX Live 2023
python3 -I run_hlx.py $CORPUS/docs $CORPUS/out HLX TEX_DIR   # the command line
PLAYWRIGHT=/path node run.mjs SITE $CORPUS/docs $CORPUS/out  # or the web page
python3 -I scoreboard.py compare corpus.json $CORPUS/out wasmtex new.json
python3 -I scoreboard.py check results/arxiv-200.json new.json
```

`check` fails if a paper that passed before no longer does. Then replace the file in `results/`.
The three runners take a pattern as the next argument to run only some papers. The others keep their result.

The papers come from strangers. `arxiv_fetch.py` writes only plain files below one folder for each paper.
`sandbox.py` runs TeX and `hlx` without network or files outside of that folder, for a limited time, and
as the user `nobody` if it is started as root. TeX itself runs only the programs that TeX Live allows by
default, such as the one that converts EPS figures; without it, those figures are empty frames. Use `python3 -I`, and do not start
programs from inside a paper's folder. `run.mjs` runs them in the browser's own sandbox.

What counts as a pass is at the top of `scoreboard.py`. To see how much is chance, compare two references:
`reference.py $CORPUS/docs $CORPUS/out '' dvips`, then `scoreboard.py compare` with the engine `dvips`.

### Result

`results/arxiv-200.json` is from 2026-12-29, with pdfTeX for pdfLaTeX documents. 141 of the 200 papers
compile with TeX Live 2023; most of the others need classes that it no longer has. 118 of the 141 pass,
measured with PostScript figures (task T27); before those, 88 did.

| Result | Papers | Main reasons |
| --- | --- | --- |
| pass | 118 | |
| error | 12 | AMS-TeX (4), driver options of dvips (2), missing files such as `pstricks.sty` and `cp1251.def` |
| graphics | 9 | in seven of them, less than 0.4% of the pixels of the worst page differ |
| position | 2 | not looked into yet |

Papers from 2020 on pass in 29 of 33 cases, those before 2010 in 49 of 63. Years count equally here,
so this is not the rate for all of arXiv.
