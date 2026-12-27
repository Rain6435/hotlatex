"""Compiles the documents with an installed TeX Live, as the reference for compare.py.

Usage: python3 reference.py DOCUMENTS OUTPUT [PATTERN]

The engine comes from the `% !TEX program` comment or the packages. Papers that pdfLaTeX cannot set
are tried with latex, dvips and ps2pdf. Documents cannot run programs, except for TeX Live's own
short list, but this is no sandbox: use a container for documents from strangers.
"""

import concurrent.futures
import json
import os
import pathlib
import re
import shutil
import subprocess
import sys
import tempfile

XELATEX = re.compile(r"\\usepackage(\[[^\]]*\])?\{[^}]*(fontspec|unicode-math|xeCJK|polyglossia)|\\babelfont")
MAGIC = re.compile(r"%\s*!TEX\s+program\s*=\s*(\w+)", re.I)
ENVIRONMENT = dict(os.environ, SOURCE_DATE_EPOCH="1700000000", FORCE_SOURCE_DATE="1")


def run(command, folder):
    done = subprocess.run(command, cwd=folder, env=ENVIRONMENT, capture_output=True, timeout=120)
    return done.returncode == 0


def compile_with(engine, folder, main):
    """Returns whether the PDF was made without errors. The PDF may exist in either case."""
    stem = pathlib.PurePath(main).stem
    program = "latex" if engine == "dvips" else engine
    command = [program, "-interaction=nonstopmode", main]
    clean = run(command, folder)
    log, aux = folder / f"{stem}.log", folder / f"{stem}.aux"
    if not log.exists():
        return False
    citations = aux.read_text("latin1") if aux.exists() else ""
    if (folder / f"{stem}.bcf").exists():
        run(["biber", stem], folder)
    elif "\\bibdata" in citations and not (folder / f"{stem}.bbl").exists():
        run(["bibtex", stem], folder)
    if (folder / f"{stem}.idx").exists():
        run(["makeindex", stem], folder)
    if (folder / f"{stem}.glo").exists():
        run(["makeglossaries", stem], folder)
    for _ in range(3):
        clean = run(command, folder)
        if not re.search(r"Rerun to|rerun LaTeX", log.read_text("latin1")):
            break
    if engine == "dvips":
        return clean and run(["dvips", "-q", stem], folder) and run(["ps2pdf", f"{stem}.ps"], folder)
    return clean


def reference(documents, output, name):
    source = documents / name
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
        text = (folder / main).read_text("latin1")
        magic = MAGIC.search(text)
        if magic:
            engines = [magic.group(1).lower()]
        elif XELATEX.search(text):
            engines = ["xelatex"]
        elif "documentclass" not in text and "documentstyle" not in text or "amstex" in text:
            engines = ["pdftex"]
        else:
            engines = ["pdflatex", "dvips"]
        pdf = folder / (pathlib.PurePath(main).stem + ".pdf")
        for engine in engines:
            pdf.unlink(missing_ok=True)
            try:
                clean = compile_with(engine, folder, main)
            except subprocess.TimeoutExpired:
                break
            if clean:
                target = output / "reference" / (name.removesuffix(".tex") + ".pdf")
                target.parent.mkdir(parents=True, exist_ok=True)
                shutil.copy(pdf, target)
                return {"document": name, "engine": engine}
    return {"document": name, "engine": None}


def main():
    documents, output = map(pathlib.Path, sys.argv[1:3])
    pattern = re.compile(sys.argv[3] if len(sys.argv) > 3 else "")
    projects = [path.parent for path in documents.rglob("MAIN")]
    files = [
        path for path in documents.rglob("*.tex") if not any(folder in path.parents for folder in projects)
    ]
    names = sorted(path.relative_to(documents).as_posix() for path in projects + files)
    names = [name for name in names if pattern.search(name)]
    with concurrent.futures.ThreadPoolExecutor(3) as pool:
        results = list(pool.map(lambda name: reference(documents, output, name), names))
    output.mkdir(parents=True, exist_ok=True)
    (output / "reference.json").write_text(json.dumps(results, indent=1) + "\n")
    failed = [result["document"] for result in results if result["engine"] is None]
    print(f"{len(names)} documents, {len(failed)} without a reference: {' '.join(failed)}")


if __name__ == "__main__":
    main()
