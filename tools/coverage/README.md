# LaTeX coverage

Small documents, one feature each, and the scripts that typeset them with both engines.

```bash
# SITE is a built web app that includes the TeX files, such as web/demo/dist
PLAYWRIGHT=/path/with/node_modules node run.mjs SITE documents /tmp/coverage
python3 compare.py /tmp/coverage                      # built-in engine against XeTeX
python3 compare.py /tmp/coverage xetex reference      # XeTeX against reference PDFs, once they exist
```

`compare.py` looks at page counts and text only. "Same text" says nothing about positions, fonts or
graphics. The documents were written to probe suspected gaps, so their pass rate is no measure of
how many real documents work. That takes the corpus of [T23](../../docs/tasks/T23-reference-corpus-and-scoreboard.md).
