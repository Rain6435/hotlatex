"""Compiles the documents with an installed TeX Live, as the reference for compare.py.

Usage: python3 -I reference.py DOCUMENTS OUTPUT [PATTERN [ENGINE]]

The engine comes from the `% !TEX program` comment or the packages. Papers that pdfLaTeX cannot set,
or that have PostScript figures, are tried with latex, dvips and ps2pdf.
Folders hold papers from strangers: their programs run in the sandbox of `sandbox.py`, and TeX itself
runs only TeX Live's own short list of programs, such as the one that converts EPS figures.
`OUTPUT/reference.json` has the engine of each document, or the reason why there is no reference.

With ENGINE, such as `dvips` or `xelatex`, that one is used for all documents, and the PDFs go to
`OUTPUT/ENGINE`, to be compared like any other engine. Two references show how much is chance, and
XeLaTeX shows which differences come from XeTeX itself.
"""

import concurrent.futures
import json
import pathlib
import re
import shutil
import sys
import tempfile

HERE = pathlib.Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))  # `python3 -I` leaves it out.

import sandbox  # noqa: E402

XELATEX = re.compile(r"\\usepackage(\[[^\]]*\])?\{[^}]*(fontspec|unicode-math|xeCJK|polyglossia)|\\babelfont")
MAGIC = re.compile(r"%\s*!TEX\s+program\s*=\s*(\w+)", re.I)
AMSTEX = re.compile(r"\\input\s*\{?amstex|\\documentstyle\s*\{amsppt\}")
SECONDS = 180
AT_ONCE = 2


class Job:
    """One document in a temporary folder."""

    def __init__(self, folder, main, trusted):
        self.folder, self.main, self.trusted = folder, main, trusted
        self.stem = pathlib.PurePath(main).stem
        self.home = folder.parent / "home"

    def run(self, *command):
        return sandbox.run(list(command), self.folder, self.home, SECONDS)[0] == 0

    def text(self, extension):
        path = self.folder / (self.stem + extension)
        return path.read_text("latin1") if path.exists() else ""

    def compile(self, engine):
        """Returns whether the PDF was made without errors. The PDF may exist in either case."""
        for extension in (".log", ".pdf"):
            (self.folder / (self.stem + extension)).unlink(missing_ok=True)
        dvi = engine.startswith("dvips")
        program = {"dvips": "latex", "dvips-plain": "tex"}.get(engine, engine)
        # Without any programs, pdfLaTeX draws an empty frame for each EPS figure, and no error.
        shell = [] if self.trusted else ["-shell-restricted"]
        command = [program, *shell, "-interaction=nonstopmode", self.main]
        clean = self.run(*command)
        if not self.text(".log"):
            return False
        has_list = (self.folder / f"{self.stem}.bbl").exists()
        if self.text(".bcf"):
            # Its configuration file could come with the paper.
            self.run("biber", "--noconf", self.stem)
        elif "\\bibdata" in self.text(".aux") and not has_list:
            self.run("bibtex", self.stem)
        if self.text(".idx"):
            self.run("makeindex", self.stem)
        if self.text(".glo") and self.trusted:
            # It builds shell commands from the document's files.
            self.run("makeglossaries", self.stem)
        for _ in range(3):
            clean = self.run(*command)
            if not re.search(r"Rerun to|rerun LaTeX", self.text(".log")):
                break
        if dvi:
            files = [f"{self.stem}.ps", f"{self.stem}.pdf"]
            return clean and self.run("dvips", "-q", "-R2", self.stem) and self.run("ps2pdf", *files)
        return clean

    def reason(self):
        """The first error of the last run."""
        error = re.search(r"^! (.*(?:\n(?!l\.|\s*$).*)?)", self.text(".log"), re.M)
        return " ".join(error.group(1).split())[:160] if error else "no PDF"


def engines_for(folder, main):
    """Returns the engines to try in order, much like arXiv: figures decide between the two for LaTeX.
    pdfTeX draws an empty frame for some PostScript figures, without an error."""
    text = (folder / main).read_text("latin1")
    magic = MAGIC.search(text)
    if magic:
        return [magic.group(1).lower()]
    if XELATEX.search(text):
        return ["xelatex"]
    if AMSTEX.search(text) or "documentclass" not in text and "documentstyle" not in text:
        return ["pdftex", "dvips-plain"]
    kinds = {path.suffix.lower() for path in folder.rglob("*")}
    only_postscript = kinds & {".eps", ".ps", ".epsi", ".epsf"} and not kinds & {".pdf", ".png", ".jpg", ".jpeg"}
    return ["dvips", "pdflatex"] if only_postscript else ["pdflatex", "dvips"]


def reference(documents, output, name, only=None):
    source = documents / name
    target = output / (only or "reference") / (name.removesuffix(".tex") + ".pdf")
    target.parent.mkdir(parents=True, exist_ok=True)
    target.unlink(missing_ok=True)
    with tempfile.TemporaryDirectory() as temporary:
        folder = pathlib.Path(temporary) / "work"
        if source.is_dir():
            shutil.copytree(source, folder)
            main = (source / "MAIN").read_text().strip()
        else:
            folder.mkdir()
            main = "doc.tex"
            shutil.copy(source, folder / main)
            (folder / "part.tex").write_text("Included text.\n")
        job = Job(folder, main, trusted=not source.is_dir())
        job.home.mkdir()
        pathlib.Path(temporary).chmod(0o755)
        sandbox.give(temporary)
        found, reasons = None, []
        for engine in [only] if only else engines_for(folder, main):
            try:
                clean = job.compile(engine)
            except sandbox.Timeout:
                reasons.append(f"{engine}: timeout")
                continue
            pdf = folder / (job.stem + ".pdf")
            if not clean or not pdf.exists():
                reasons.append(f"{engine}: {job.reason()}")
                continue
            found = engine
            shutil.copyfile(pdf, target)
            if not re.search(r"non-PDF special ignored", job.text(".log"), re.I):
                break
    if only:
        messages = [f"error: {reason.partition(': ')[2]}" for reason in reasons]
        status = "ok" if found else "timeout" if messages == ["error: timeout"] else "error"
        return {"document": name, "status": status, "messages": messages}
    return {"document": name, "engine": found} | ({} if found else {"reason": "; ".join(reasons)})


def names_of(documents, pattern):
    """Finds the documents: folders with a file MAIN, and TeX files elsewhere."""
    projects = [path.parent for path in documents.rglob("MAIN")]
    files = [
        path for path in documents.rglob("*.tex") if not any(folder in path.parents for folder in projects)
    ]
    names = sorted(path.relative_to(documents).as_posix() for path in projects + files)
    return [name for name in names if re.search(pattern, name)]


def save(path, results):
    """Writes the results, and keeps those of documents that were not run this time."""
    old = json.loads(path.read_text()) if path.exists() else []
    merged = {result["document"]: result for result in old + results}
    path.write_text(json.dumps([merged[name] for name in sorted(merged)], indent=1) + "\n")


def main():
    documents, output = (pathlib.Path(argument).resolve() for argument in sys.argv[1:3])
    names = names_of(documents, sys.argv[3] if len(sys.argv) > 3 else "")
    only = sys.argv[4] if len(sys.argv) > 4 else None
    with concurrent.futures.ThreadPoolExecutor(AT_ONCE) as pool:
        results = list(pool.map(lambda name: reference(documents, output, name, only), names))
    save(output / f"{only or 'reference'}.json", results)
    failed = [r["document"] for r in results if r.get("engine") is None and r.get("status") != "ok"]
    print(f"{len(names)} documents, {len(failed)} without a PDF: {' '.join(failed)}")


if __name__ == "__main__":
    main()
