"""Compares the results of an engine with the references and writes the scoreboard.

Usage: python3 -I scoreboard.py compare CORPUS OUTPUT ENGINE RESULT
       python3 -I scoreboard.py check OLD_RESULT NEW_RESULT

OUTPUT is the folder that reference.py and run_hlx.py or run.mjs filled, ENGINE the folder in it:
`wasmtex`, `xetex` or `builtin`. `check` fails if a document that passed before does not pass now.

A document gets the first class of failure that applies: crash, timeout, error, pages, text,
position, graphics. A PDF with other links does not fail, but the number of links is in the result.
Needs Poppler's pdftotext and pdftoppm, qpdf and Pillow.
"""

import collections
import concurrent.futures
import json
import pathlib
import re
import subprocess
import sys
import tempfile

import PIL.Image
import PIL.ImageChops
import PIL.ImageFilter

HERE = pathlib.Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))  # `python3 -I` leaves it out.

import arxiv_fetch  # noqa: E402
import compare  # noqa: E402

CLASSES = ("crash", "timeout", "error", "pages", "text", "position", "graphics")
TEXT_SHARE = 0.95  # of the longer words, wherever they are. Other line breaks alone can cost 3%.
PLACE_SHARE = compare.PASS_SHARE
DPI = 50
REACH = 3  # pixels, odd: a pixel may match any other in a square this wide around it
PIXEL_DIFFERENCE = 64  # of 255, in any colour channel
GRAPHICS_SHARE = 0.002  # of the pixels on the worst page
AT_ONCE = 2


def render(pdf, folder):
    command = ["pdftoppm", "-hide-annotations", "-r", str(DPI), str(pdf), f"{folder}/page"]
    subprocess.run(command, check=True, capture_output=True, timeout=300)
    return sorted(pathlib.Path(folder).glob("page-*"), key=lambda path: int(path.stem.split("-")[1]))


def beyond(image, other):
    """Returns how far each pixel of an image is from all pixels around it in the other."""
    low = PIL.ImageChops.subtract(other.filter(PIL.ImageFilter.MinFilter(REACH)), image)
    high = PIL.ImageChops.subtract(image, other.filter(PIL.ImageFilter.MaxFilter(REACH)))
    return PIL.ImageChops.add(low, high)


def page_difference(ours, theirs):
    """Returns the share of pixels on one of two rendered pages that the other has nowhere near."""
    images = [PIL.Image.open(path).convert("RGB") for path in (ours, theirs)]
    size = tuple(max(image.size[axis] for image in images) for axis in (0, 1))
    pages = []
    for image in images:
        pages.append(PIL.Image.new("RGB", size, "white"))
        pages[-1].paste(image)
    different = PIL.ImageChops.lighter(beyond(*pages), beyond(*reversed(pages)))
    red, green, blue = different.split()
    histogram = PIL.ImageChops.lighter(PIL.ImageChops.lighter(red, green), blue).histogram()
    return sum(histogram[PIXEL_DIFFERENCE:]) / sum(histogram)


def graphics_difference(candidate, expected):
    """Returns the worst page, counted from 1, and its share of different pixels."""
    with tempfile.TemporaryDirectory() as first, tempfile.TemporaryDirectory() as second:
        pages = zip(render(candidate, first), render(expected, second))
        shares = [(page_difference(*pair), -number) for number, pair in enumerate(pages, 1)]
    share, number = max(shares)
    return -number, round(share, 4)


def links(pdf):
    """Counts the links to web pages and those within the document."""
    done = subprocess.run(["qpdf", "--json=2", "--json-key=qpdf", str(pdf)], capture_output=True, timeout=300)
    web = inside = 0
    for value in json.loads(done.stdout)["qpdf"][1].values():
        annotation = value.get("value")
        if isinstance(annotation, dict) and annotation.get("/Subtype") == "/Link":
            action = annotation.get("/A")
            is_web = isinstance(action, dict) and "/URI" in action
            web, inside = web + is_web, inside + (not is_web)
    return [web, inside]


def long_word_share(candidate, expected):
    """Returns the share of the longer words that both have, wherever they are."""
    counts = [
        collections.Counter(word[1] for word in compare.words_of(path)[1] if re.fullmatch(r"[^\W\d_]{3,}", word[1]))
        for path in (candidate, expected)
    ]
    either = sum((counts[0] | counts[1]).values())
    return sum((counts[0] & counts[1]).values()) / either if either else 1.0


def judge(candidate, expected):
    expected_pages, pages, _, place = compare.compare(candidate, expected)
    text = long_word_share(candidate, expected)
    result = {"pages": [pages, expected_pages], "text": round(text, 3), "place": round(place, 3)}
    result["links"] = [links(candidate), links(expected)]
    result["worst_page"], result["graphics"] = graphics_difference(candidate, expected)
    failed = None
    if pages != expected_pages:
        failed = "pages"
    elif text < TEXT_SHARE:
        failed = "text"
    elif place < PLACE_SHARE:
        failed = "position"
    elif result["graphics"] > GRAPHICS_SHARE:
        failed = "graphics"
    return {"result": failed or "pass"} | result


def engine_results(output, engine):
    """Returns {document: (status, messages)} of either runner."""
    if (output / f"{engine}.json").exists():
        runs = json.loads((output / f"{engine}.json").read_text())
        return {run["document"]: (run["status"], run["messages"]) for run in runs}
    results = {}
    for run in json.loads((output / "results.json").read_text()):
        if run["engine"] == engine:
            error = run.get("error", "")
            status = "ok" if not error else "timeout" if error.startswith("timeout") else "error"
            messages = [f"error: {error}"] if error else []
            messages += [f"{m['severity']}: {m['message']}" for m in run.get("diagnostics", [])]
            results[run["document"]] = status, messages
    return results


def summary(documents):
    tested = [document for document in documents if document["result"] != "no reference"]
    counts = collections.Counter(document["result"] for document in tested)
    row = {"documents": len(documents), "with_reference": len(tested), "pass": counts["pass"]}
    return row | {name: counts[name] for name in CLASSES if counts[name]}


def compare_all(corpus_path, output, engine, result_path):
    corpus = json.loads(corpus_path.read_text())["documents"]
    references = {run["document"]: run for run in json.loads((output / "reference.json").read_text())}
    runs = engine_results(output, engine)

    def row(paper):
        name = arxiv_fetch.folder_name(paper["id"])
        entry = {"id": paper["id"], "category": paper["category"], "year": paper["year"]}
        reference = references[name]
        if not reference["engine"]:
            return entry | {"result": "no reference", "reason": reference["reason"]}
        entry["reference"] = reference["engine"]
        status, messages = runs[name]
        if status != "ok":
            first = next((message for message in messages if message.startswith("error")), None)
            return entry | {"result": status, "message": first}
        paths = [output / folder / f"{name}.pdf" for folder in (engine, "reference")]
        entry |= judge(*paths)
        if entry["result"] != "pass":
            # What the engine itself says is missing, as "page 3: ...", without the page.
            said = [re.fullmatch(r"warning: page \d+: (.*)", message) for message in messages]
            entry["reported"] = sorted({match.group(1) for match in said if match})
        return entry

    with concurrent.futures.ThreadPoolExecutor(AT_ONCE) as pool:
        documents = sorted(pool.map(row, corpus), key=lambda entry: entry["id"])
    groups = collections.defaultdict(list), collections.defaultdict(list)
    for document in documents:
        start = document["year"] // 5 * 5
        groups[0][f"{start}-{start + 4}"].append(document)
        groups[1][document["category"].partition(".")[0]].append(document)
    result = {
        "engine": engine,
        "limits": {
            "text": TEXT_SHARE,
            "place": PLACE_SHARE,
            "graphics": GRAPHICS_SHARE,
            "dpi": DPI,
            "reach": REACH,
            "pixel_difference": PIXEL_DIFFERENCE,
        },
        "summary": summary(documents),
        "by_year": {name: summary(group) for name, group in sorted(groups[0].items())},
        "by_category": {name: summary(group) for name, group in sorted(groups[1].items())},
        "documents": documents,
    }
    result_path.parent.mkdir(parents=True, exist_ok=True)
    result_path.write_text(json.dumps(result, indent=1) + "\n")
    print(json.dumps({key: result[key] for key in ("summary", "by_year", "by_category")}, indent=1))


def check(old_path, new_path):
    old, new = (json.loads(path.read_text()) for path in (old_path, new_path))
    if old["limits"] != new["limits"]:
        sys.exit("The two results have different limits, so they cannot be compared.")
    now = {document["id"]: document for document in new["documents"]}
    before = {document["id"]: document["result"] for document in old["documents"]}
    worse = [name for name, result in before.items() if result == "pass" and now.get(name, {}).get("result") != "pass"]
    better = [name for name in now if now[name]["result"] == "pass" and before.get(name) != "pass"]
    print(f"{old['summary']['pass']} documents passed before, {new['summary']['pass']} pass now")
    for name in better:
        print(f"better: {name} ({before.get(name, 'new')})")
    for name in worse:
        print(f"WORSE:  {name}: {now.get(name, {}).get('result', 'missing')}")
    sys.exit(bool(worse))


def main():
    match sys.argv[1:]:
        case ["compare", corpus, output, engine, result]:
            compare_all(pathlib.Path(corpus), pathlib.Path(output), engine, pathlib.Path(result))
        case ["check", old, new]:
            check(pathlib.Path(old), pathlib.Path(new))
        case _:
            sys.exit(__doc__)


if __name__ == "__main__":
    main()
