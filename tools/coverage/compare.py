"""Compares the PDFs of two engines, or of an engine with a reference, document by document.

Usage: python3 compare.py OUTPUT [CANDIDATE [REFERENCE]]

OUTPUT is the directory that run.mjs and reference.py filled. For each document it prints the page
counts, the share of words that both have, and the share of the reference's longer words that
are on the same page within a point of the same place. A document passes if the page counts are
equal and 95% of these words are in place. This does not look at graphics, fonts or links.
Needs Poppler's pdftotext and pdfinfo.
"""

import collections
import concurrent.futures
import html
import json
import pathlib
import re
import subprocess
import sys

PASS_SHARE = 0.95
LIGATURES = {0xFB00: "ff", 0xFB01: "fi", 0xFB02: "fl", 0xFB03: "ffi", 0xFB04: "ffl"}
WORD = re.compile(r'<word xMin="([\d.-]+)" yMin="[\d.-]+" xMax="[\d.-]+" yMax="([\d.-]+)">([^<]*)<')


def words_of(path):
    """Returns the page count and the words as (page, text, left, bottom)."""
    command = ["pdftotext", "-bbox", path, "-"]
    pages = subprocess.run(command, capture_output=True, text=True, check=True).stdout.split("<page ")[1:]
    words = [
        (number, html.unescape(text).translate(LIGATURES), float(left), float(bottom))
        for number, page in enumerate(pages)
        for left, bottom, text in WORD.findall(page)
    ]
    return len(pages), words


def compare(candidate, reference):
    pages, words = words_of(candidate)
    expected_pages, expected = words_of(reference)
    ours, theirs = (collections.Counter(word[1] for word in side) for side in (words, expected))
    common = sum((ours & theirs).values()) / max(1, sum((ours | theirs).values()))

    places = collections.defaultdict(list)
    for page, text, left, bottom in words:
        places[page, text].append((left, bottom))
    long_words = [word for word in expected if re.fullmatch(r"[^\W\d_]{3,}", word[1])]
    in_place = sum(
        any(abs(left - x) <= 1 and abs(bottom - y) <= 3 for x, y in places[page, text])
        for page, text, left, bottom in long_words
    )
    # Fonts differ in how high their boxes are, so the baseline has more room than the left edge.
    return expected_pages, pages, common, in_place / len(long_words) if long_words else common


def main():
    output = pathlib.Path(sys.argv[1])
    candidate = sys.argv[2] if len(sys.argv) > 2 else "builtin"
    reference = sys.argv[3] if len(sys.argv) > 3 else "xetex"
    runs = json.loads((output / "results.json").read_text())
    reported = {run["document"]: bool(run.get("diagnostics")) for run in runs if run["engine"] == candidate}

    def row(document):
        name = document.removesuffix(".tex") + ".pdf"
        paths = [output / engine / name for engine in (candidate, reference)]
        if not paths[1].exists():
            return "no reference", ""
        if not paths[0].exists():
            return "no output", ""
        expected, pages, common, in_place = compare(*paths)
        passed = pages == expected and in_place >= PASS_SHARE
        detail = f"pages {pages}/{expected}, words {common:.0%}, in place {in_place:.0%}"
        if not passed and not reported.get(document):
            detail += ", NOT REPORTED"
        return "pass" if passed else "fail", detail

    documents = sorted({run["document"] for run in runs})
    with concurrent.futures.ThreadPoolExecutor(4) as pool:
        rows = list(pool.map(row, documents))
    for document, (result, detail) in zip(documents, rows):
        print(f"{document:40} {result:13} {detail}".rstrip())
    print(dict(collections.Counter(result for result, _ in rows)))


if __name__ == "__main__":
    main()
