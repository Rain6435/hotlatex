"""Compares the PDFs of two engines, or of an engine with a reference, document by document.

Usage: python3 compare.py OUTPUT [CANDIDATE [REFERENCE]]

OUTPUT is the directory that run.mjs filled. A reference TeX Live adds a third folder of PDFs there.
Needs Poppler's pdftotext and pdfinfo.
"""

import concurrent.futures
import json
import pathlib
import re
import subprocess
import sys


def text_of(path):
    """Returns the letters and digits of a PDF in reading order."""
    command = ["pdftotext", "-layout", path, "-"]
    text = subprocess.run(command, capture_output=True, text=True, check=True).stdout
    return re.sub(r"[\W_]+", "", text)


def pages_of(path):
    text = subprocess.run(["pdfinfo", path], capture_output=True, text=True, check=True).stdout
    return int(re.search(r"^Pages:\s*(\d+)", text, re.M).group(1))


def verdict(output, document, candidate, reference):
    paths = [output / engine / document.replace(".tex", ".pdf") for engine in (candidate, reference)]
    if not paths[1].exists():
        return "no reference"
    if not paths[0].exists():
        return "no output"
    if pages_of(paths[0]) != pages_of(paths[1]):
        return "page count"
    return "same text" if text_of(paths[0]) == text_of(paths[1]) else "text"


def main():
    output = pathlib.Path(sys.argv[1])
    candidate, reference = (sys.argv[2:] + ["builtin", "xetex"][len(sys.argv) - 2 :])[:2]
    runs = json.loads((output / "results.json").read_text())
    reported = {run["document"]: len(run.get("diagnostics", [])) for run in runs if run["engine"] == candidate}
    documents = sorted({run["document"] for run in runs})
    with concurrent.futures.ThreadPoolExecutor(4) as pool:
        verdicts = pool.map(lambda name: verdict(output, name, candidate, reference), documents)
        rows = list(zip(documents, verdicts))
    for document, result in rows:
        silent = result in ("page count", "text") and not reported.get(document)
        print(f"{document:42} {result}{'  (NOT REPORTED)' if silent else ''}")
    for result in sorted({result for _, result in rows}):
        print(f"{sum(row[1] == result for row in rows):5} {result}")


if __name__ == "__main__":
    main()
