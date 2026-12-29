"""Makes the font files that TeX Live leaves to Metafont, which the engines cannot run.

Usage: make-fonts.py OUTPUT_DIRECTORY

These are the metrics of many outline fonts of cm-super, such as the Russian ones, and the characters
of fonts that exist only as pictures, such as bbm. TeX Live makes them when a document first asks for
them. Files that are already there stay. All of them take about an hour on four processors.
"""

import concurrent.futures
import os
import pathlib
import shutil
import subprocess
import sys

DISTRIBUTION = pathlib.Path("/usr/share/texlive/texmf-dist")
DEBIAN = pathlib.Path("/usr/share/texmf")

# In dots per inch, as the setting of TeX Live for pdfTeX. hotlatex scales them to other sizes.
RESOLUTION = 600


def known_metrics():
    """Returns the names of the fonts that have metrics."""
    return {path.stem for root in (DISTRIBUTION, DEBIAN) for path in root.glob("fonts/tfm/**/*.tfm")}


def metrics():
    """Returns the outline fonts without metrics."""
    names = set()
    for path in (DEBIAN / "fonts/map/dvips/cm-super").glob("*.map"):
        for line in path.read_text(encoding="latin-1").splitlines():
            if line.strip() and not line.startswith("%"):
                names.add(line.split()[0])
    return sorted(names - known_metrics())


def pictures():
    """Returns the fonts that Metafont can draw and that have no outlines."""
    font_map = subprocess.run(["kpsewhich", "pdftex.map"], capture_output=True, text=True, check=True)
    lines = pathlib.Path(font_map.stdout.strip()).read_text(encoding="latin-1").splitlines()
    outlines = {line.split()[0] for line in lines if line.strip() and not line.startswith("%")}
    programs = {path.stem for path in DISTRIBUTION.glob("fonts/source/**/*.mf")}
    return sorted((programs & known_metrics()) - outlines)


def run(output, target, command):
    if target.exists():
        return None
    environment = {**os.environ, "TEXMFVAR": str(output), "VARTEXFONTS": str(output / "fonts")}
    result = subprocess.run(
        command, cwd=output, env=environment, capture_output=True, text=True, check=False, stdin=subprocess.DEVNULL
    )
    made = pathlib.Path((result.stdout.strip().splitlines() or [""])[-1])
    if result.returncode != 0 or not made.is_file():
        return " ".join(command)
    target.parent.mkdir(parents=True, exist_ok=True)
    if made != target:
        shutil.copyfile(made, target)
    return None


def main():
    output = pathlib.Path(sys.argv[1]).resolve()
    output.mkdir(parents=True, exist_ok=True)
    jobs = []
    for name in pictures():
        command = ["mktexpk", "--mfmode", "ljfour", "--bdpi", str(RESOLUTION), "--mag", "1+0/600"]
        command += ["--dpi", str(RESOLUTION), name]
        jobs.append((output / "texmf/fonts/pk/ljfour/metafont" / f"{name}.{RESOLUTION}pk", command))
    for name in metrics():
        jobs.append((output / "texmf/fonts/tfm/public/cm-super" / f"{name}.tfm", ["mktextfm", name]))
    # Metafont waits for an answer when a font has a mistake, and gets none here.
    with concurrent.futures.ThreadPoolExecutor(os.cpu_count()) as pool:
        failures = list(filter(None, pool.map(lambda job: run(output, *job), jobs)))
    print(f"{len(jobs) - len(failures)} of {len(jobs)} files")
    for failure in failures:
        print("failed:", failure)


main()
