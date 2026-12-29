"""Picks the papers of corpus.json by chance, from a fixed seed.

Usage: python3 -I arxiv_select.py FOLDER [COUNT]

The rule, which does not look at whether a paper compiles:

1. Start from the 27 papers of arxiv-sample.json.
2. For each year from 1995 to 2025, draw 60 arXiv numbers: a month, then a number up to a bound that
   no month of the year reached. Until 2006 the number belongs to an archive, which is drawn too.
   Ask arXiv for those of four years at once. Numbers that do not exist fall away.
3. Take the year that has the fewest papers, the earliest if several do.
4. Take the first paper drawn for it whose main category is not in the corpus for this year, or
   else has the fewest papers in it, and which has TeX source. Papers passed over because they have
   none are listed in the corpus under `skipped`, with the reason.

Years and, until 2006, archives are weighted equally, so old papers and small fields count more than
their share of arXiv. The corpus is written after each paper, and a second call goes on where the first
stopped.
"""

import hashlib
import json
import pathlib
import random
import re
import sys
import xml.etree.ElementTree

HERE = pathlib.Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))  # `python3 -I` leaves it out.

import arxiv_fetch  # noqa: E402

SEED = "hotlatex-arxiv-200"
YEARS = range(1995, 2026)
ARCHIVES = {  # with the years they were open until 2006, and a bound for the papers in a month
    "hep-th": (1995, 2006, 500), "hep-ph": (1995, 2006, 900), "hep-lat": (1995, 2006, 250),
    "hep-ex": (1995, 2006, 200), "nucl-th": (1995, 2006, 200), "nucl-ex": (1995, 2006, 80),
    "gr-qc": (1995, 2006, 300), "quant-ph": (1995, 2006, 500), "astro-ph": (1995, 2006, 999),
    "cond-mat": (1995, 2006, 999), "physics": (1997, 2006, 400), "math-ph": (1997, 2006, 120),
    "math": (1998, 2006, 999), "nlin": (2000, 2006, 100), "cs": (1998, 2006, 250),
    "q-bio": (2004, 2006, 100), "alg-geom": (1995, 1997, 60), "dg-ga": (1995, 1997, 40),
    "q-alg": (1995, 1997, 70), "funct-an": (1995, 1997, 20), "chao-dyn": (1995, 1999, 60),
    "solv-int": (1995, 1999, 40), "cmp-lg": (1995, 1998, 60),
}  # fmt: skip
BOUNDS = {2007: 6000, 2010: 8000, 2013: 9999, 2015: 12000, 2018: 16000, 2020: 20000, 2023: 26000, 2025: 32000}
DRAWN = 60
ATOM = {"a": "http://www.w3.org/2005/Atom", "x": "http://arxiv.org/schemas/atom"}
LICENCE = re.compile(r'class="abs-license"><a href="([^"]+)"')


def draw_numbers(year):
    """Returns arXiv numbers of a year, by chance. Many do not exist."""
    chance = random.Random(f"{SEED} {year}")
    numbers = []
    while len(numbers) < DRAWN:
        if year < 2007:
            name = chance.choice([a for a, (first, last, _) in ARCHIVES.items() if first <= year <= last])
            number = chance.randint(1, ARCHIVES[name][2])
            numbers.append(f"{name}/{year % 100:02}{chance.randint(1, 12):02}{number:03}")
        else:
            month = chance.randint(4 if year == 2007 else 1, 12)
            number = chance.randint(1, max(bound for first, bound in BOUNDS.items() if first <= year))
            numbers.append(f"{year % 100:02}{month:02}.{number:0{4 if year < 2015 else 5}}")
    return list(dict.fromkeys(numbers))


def existing(folder, year):
    """Returns [identifier with version, main category] for the numbers that exist, in drawn order."""
    path = folder / "drawn.json"
    known = json.loads(path.read_text()) if path.exists() else {}
    if str(year) not in known:
        numbers = {y: draw_numbers(y) for y in YEARS if (y - YEARS[0]) // 4 == (year - YEARS[0]) // 4}
        together = ",".join(number for drawn in numbers.values() for number in drawn)
        feed = arxiv_fetch.get(f"/api/query?id_list={together}&max_results={4 * DRAWN}")
        found = {}
        for entry in xml.etree.ElementTree.fromstring(feed).findall("a:entry", ATOM):
            primary = entry.find("x:primary_category", ATOM)
            identifier = entry.findtext("a:id", "", ATOM).partition("/abs/")[2]
            if identifier and primary is not None:
                found[re.sub(r"v\d+$", "", identifier)] = [identifier, primary.get("term")]
        for y, drawn in numbers.items():
            known[y] = [found[number] for number in drawn if number in found]
        path.write_text(json.dumps(known))
        return known[year]
    return known[str(year)]


def describe(folder, identifier, category, year):
    """Loads a paper and returns its entry, or raises `Refused`."""
    data = arxiv_fetch.source(folder, identifier)
    files = arxiv_fetch.read_archive(data)
    main = arxiv_fetch.main_file(files)
    arxiv_fetch.unpack(files, main, folder / "docs" / arxiv_fetch.folder_name(identifier))
    licence = LICENCE.search(arxiv_fetch.get(f"/abs/{identifier}").decode(errors="replace"))
    return {
        "id": identifier,
        "category": category,
        "year": year,
        "main": main,
        "url": f"{arxiv_fetch.HOST}/e-print/{identifier}",
        "sha256": hashlib.sha256(data).hexdigest(),
        "bytes": len(data),
        "licence": licence.group(1) if licence else None,
    }


def draw(folder, year, documents, skipped):
    """Returns the next paper of a year."""
    taken = {document["id"] for document in documents}
    used = [document["category"] for document in documents if document["year"] == year]
    drawn = [paper for paper in existing(folder, year) if paper[0] not in taken and paper[0] not in skipped]
    for identifier, category in sorted(drawn, key=lambda paper: used.count(paper[1])):
        try:
            return describe(folder, identifier, category, year)
        except arxiv_fetch.Refused as reason:
            skipped[identifier] = str(reason)
    raise RuntimeError(f"no paper left for {year}")


def main():
    folder = arxiv_fetch.outside_repository(pathlib.Path(sys.argv[1]))
    count = int(sys.argv[2]) if len(sys.argv) > 2 else 200
    path = HERE / "corpus.json"
    corpus = json.loads(path.read_text()) if path.exists() else {"seed": SEED, "documents": [], "skipped": {}}
    documents, skipped = corpus["documents"], corpus["skipped"]

    def save():
        path.write_text(json.dumps(corpus, indent=1) + "\n")

    for paper in json.loads((HERE / "arxiv-sample.json").read_text()):
        if paper["id"] not in {document["id"] for document in documents}:
            documents.append(describe(folder, paper["id"], paper["category"], paper["year"]))
            if documents[-1]["sha256"] != paper["sha256"]:
                sys.exit(f"{paper['id']} has another hash than in arxiv-sample.json")
            save()
    while len(documents) < count:
        count_of = [document["year"] for document in documents].count
        documents.append(draw(folder, min(YEARS, key=count_of), documents, skipped))
        save()
        print(len(documents), *(documents[-1][key] for key in ("year", "category", "id")), flush=True)


if __name__ == "__main__":
    main()
