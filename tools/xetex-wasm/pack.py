"""Packs a TeX Live installation into static files that the web app downloads piece by piece.

Usage: pack.py OUTPUT_DIRECTORY [FOLDER...]

The folders are those that make-fonts.py, ../luatex-wasm/make-font-cache.py and
../biber-wasm/pack-perl.py filled. All are optional.

Small files that are used together, such as a LaTeX package, share one blob; font outlines get a
blob each. Blobs are gzip files named after their contents, so they can be cached forever.
`index.json` maps every path of the tree to its blob.
"""

import concurrent.futures
import gzip
import hashlib
import json
import pathlib
import re
import struct
import subprocess
import sys

ROOTS = [
    pathlib.Path("/usr/share/texlive/texmf-dist"),
    pathlib.Path("/usr/share/texmf"),
    pathlib.Path("/var/lib/texmf"),
]

# What the engines, BibTeX and MakeIndex read, by directory below a root.
WANTED = re.compile(
    r"^(tex/(latex|generic|xelatex|xetex|plain|amstex|lualatex|luatex)|bibtex/(bib|bst|csf)|makeindex|metapost"
    r"|fonts/(opentype|truetype|type1|tfm|vf|pk|enc|cmap|map|misc))/|^scripts/.*\.lua$"
    # Code that dvips puts before the pages, also of PSTricks.
    r"|^dvips/.*\.pro$"
)
UNWANTED = re.compile(
    r"(^|/)(README|CHANGES|ls-R.*|[^/]*\.(md|log|dtx|ins|afm|pfm))$"
    r"|^tex/latex/tex-ini-files/(?!lualatexquotejobname)|^fonts/map/(dvipdfm|dvipdfmx|dvips|glyphlist|vtex|dvipdfm-x)/"
    r"|^tex/generic/context/|^fonts/.*\.pdf$"
    # Programs that TeX doesn't load.
    r"|^scripts/(context|l3build|make4ht|mflua|ptex2pdf|runtexshebang|tex4ebook|texdoc|texfindpkg|texlive)/"
    # Metrics that only the Japanese engines read.
    r"|^fonts/(vf|tfm)/(ptex-fonts|uptex-fonts|public/(japanese-otf[^/]*|jlreq|morisawa|pxufont|zhmetrics-uptex))/"
)

# `texlive-fonts-extra` is larger than everything else together, so only its common families and
# its small ones are packed.
SMALL_FAMILY = 2_000_000
EXTRA_FAMILIES = set(
    """academicons arev bbold-type1 bera boondox cabin calligra-type1 cascadia-code charissil
    cinzel cmbright cochineal comfortaa cormorantgaramond crimson crimsonpro cyklop dejavu
    doublestroke ebgaramond erewhon erewhon-math esrelation esstix esvect fbb fira firamath
    fontawesome fontawesome5 fourier gentium-tug gillius heuristica inconsolata inter kpfonts
    kurier lato libertine libertinus-fonts libertinus-type1 libertinust1math librebaskerville
    librebodoni librecaslon librefranklin mathabx-type1 mathdesign merriweather mlmodern mnsymbol
    montserrat newcomputermodern newpx newtx newtxsf newtxtt nunito opensans oswald playfair plex
    ptsans ptserif quattrocento raleway roboto rosario sansmathfonts sourcecodepro sourcesanspro
    sourceserifpro stickstoo stix stix2-otf stix2-type1 tinos txfontsb typicons universalis
    xcharter xcharter-math""".split()
)

BLOB_LIMIT = 700_000
REQUIRE = re.compile(rb"\\(?:RequirePackage|usepackage|LoadClass)\s*(?:\[[^\]]*\])?\s*\{([^}]*)\}")


def extra_font_directories():
    """Returns the directories of large font families that are not packed."""
    packages = ["texlive-fonts-extra", "texlive-fonts-extra-links"]
    listing = subprocess.run(
        ["dpkg", "-L", *packages], capture_output=True, text=True, check=True
    ).stdout
    pattern = re.compile(r"^/usr/share/texlive/texmf-dist/(fonts/\w+/[^/]+/([^/]+))$", re.M)
    families = {}
    for match in pattern.finditer(listing):
        families.setdefault(match.group(2), []).append(match.group(1))

    def size(directories):
        paths = [path for name in directories for path in (ROOTS[0] / name).glob("*")]
        return sum(path.stat().st_size for path in paths if path.is_file())

    return {
        directory
        for family, directories in families.items()
        if family not in EXTRA_FAMILIES and size(directories) > SMALL_FAMILY
        for directory in directories
    }


def collect(roots):
    """Returns the files of the tree, as {path: source}."""
    skipped = extra_font_directories()
    files = {}
    for root in roots:
        for source in root.rglob("*"):
            path = source.relative_to(root).as_posix()
            if not WANTED.match(path) or UNWANTED.search(path) or not source.is_file():
                continue
            if "/".join(path.split("/")[:4]) in skipped:
                continue
            files.setdefault(path, source)
    return files


def cache_name(font):
    """Returns the name without suffix under which luaotfload keeps what it read from a font."""
    return re.sub(r"[^a-z0-9]+", "-", font.rsplit("/", 1)[-1].rsplit(".", 1)[0].lower())


def collect_font_cache(folder):
    """Returns what luaotfload has read from the fonts and compiled, as {path: source}."""
    return {
        source.relative_to(folder / "texmf").as_posix(): source
        for source in (folder / "texmf/luatex-cache").rglob("*.luc")
    }


def collect_perl(folder):
    """Returns the Perl modules and scripts of Biber, as {path: source}."""
    return {
        f"perl/{source.relative_to(folder).as_posix()}": source
        for part in ["bin", "lib"]
        for source in (folder / part).rglob("*")
        if source.is_file()
    }


def group(files):
    """Splits the paths into lists that become one blob each."""

    def split(paths, depth):
        if len(paths) == 1 or sum(files[path].stat().st_size for path in paths) <= BLOB_LIMIT:
            yield paths
            return
        parts = {}
        for path in paths:
            parts.setdefault("/".join(path.split("/")[:depth]), []).append(path)
        if len(parts) == len(paths):
            # Files of one directory: large ones on their own, the rest in groups.
            rest, size = [], 0
            for path in paths:
                length = files[path].stat().st_size
                if length > BLOB_LIMIT / 4:
                    yield [path]
                    continue
                if rest and size + length > BLOB_LIMIT / 4:
                    yield rest
                    rest, size = [], 0
                rest.append(path)
                size += length
            if rest:
                yield rest
            return
        for part in parts.values():
            yield from split(part, depth + 1)

    units = {}
    perl = []
    # Every use of a font in LuaTeX needs its file and what luaotfload read from it.
    font_of = {
        cache_name(path): path
        for path in sorted(files)
        if re.match(r"fonts/(opentype|truetype)/", path)
    }
    for path in sorted(files):
        if path.startswith("perl/") and not re.match(r"perl/lib/(unicore|Unicode/Collate)/", path):
            # Biber loads most of these before it does anything.
            perl.append(path)
        elif re.match(r"fonts/(opentype|truetype|type1)/", path):
            units[path] = [path]
        elif path.startswith("luatex-cache/"):
            name = path.rsplit("/", 1)[1].removesuffix(".luc")
            units.setdefault(font_of.get(name, path), []).append(path)
        else:
            depth = 4 if path.startswith("fonts/") else 3
            units.setdefault("/".join(path.split("/")[:depth]), []).append(path)
    if perl:
        yield perl
    for paths in units.values():
        if any(path.startswith("luatex-cache/") for path in paths):
            yield paths
        else:
            yield from split(paths, 4)


def write_blob(output, files, paths):
    """Writes the blob of `paths` and returns its name."""
    contents = [files[path].read_bytes() for path in paths]
    header = json.dumps([[path, len(data)] for path, data in zip(paths, contents)]).encode()
    raw = struct.pack("<I", len(header)) + header + b"".join(contents)
    name = hashlib.sha256(raw).hexdigest()[:20]
    target = output / "blobs" / f"{name}.gz"
    if not target.exists():
        target.write_bytes(gzip.compress(raw, 9, mtime=0))
    return name


def font_list(files):
    """Describes the fonts for fontlist.cpp."""
    by_source = {str(files[path]): path for path in files if path.startswith("fonts/")}
    fields = "%{file}\t%{index}\t%{weight}\t%{width}\t%{slant}\t%{[]family{%{family}|}}\t%{[]style{%{style}|}}\t%{[]fullname{%{fullname}|}}%{postscriptname}\n"
    fonts = [source for source in by_source if source.endswith((".otf", ".ttf", ".ttc", ".pfb"))]
    lines = []
    for start in range(0, len(fonts), 500):
        scan = subprocess.run(
            ["fc-scan", "--format", fields, *fonts[start : start + 500]],
            capture_output=True,
            text=True,
            check=False,
        )
        for line in scan.stdout.splitlines():
            columns = line.split("\t")
            if len(columns) != 8 or columns[0] not in by_source:
                continue
            columns[0] = "/texmf/" + by_source[columns[0]]
            columns[2:5] = [re.sub(r"^\D*(\d+).*", r"\1", value) for value in columns[2:5]]
            columns[5:] = ["|".join(filter(None, value.split("|"))) for value in columns[5:]]
            lines.append("\t".join(columns))
    return "\n".join(sorted(set(lines))) + "\n"


def write_licenses(output, sources):
    """Copies the licence texts of all packages with one of `sources`, and lists the packages."""
    licenses = output / "licenses"
    licenses.mkdir(exist_ok=True)
    rows = []
    for listing in sorted(pathlib.Path("/var/lib/dpkg/info").glob("*.list")):
        if sources.isdisjoint(listing.read_text(encoding="utf-8").splitlines()):
            continue
        package = listing.stem.split(":")[0]
        fields = "${source:Package}\t${source:Version}"
        source, version = subprocess.run(
            ["dpkg-query", "--show", f"--showformat={fields}", package],
            capture_output=True,
            text=True,
            check=True,
        ).stdout.split("\t")
        text = pathlib.Path("/usr/share/doc", package, "copyright").read_bytes()
        (licenses / f"{source}.txt").write_bytes(text)
        rows.append(f"{package} {version}\n    licences: {source}.txt\n"
                    f"    source: https://launchpad.net/ubuntu/+source/{source}/{version}\n")
    (licenses / "PACKAGES.txt").write_text(
        "The fonts, macros and styles in ../blobs come unchanged from these Ubuntu packages.\n"
        "Only the documentation inside Biber's Perl modules is left out.\n"
        "Metafont made the pictures in fonts/pk and the metrics in fonts/tfm/public/cm-super from them.\n\n"
        + "\n".join(rows),
        encoding="utf-8",
    )


def main():
    output = pathlib.Path(sys.argv[1])
    (output / "blobs").mkdir(parents=True, exist_ok=True)
    folders = [pathlib.Path(argument).resolve() for argument in sys.argv[2:]]
    files = collect(ROOTS + [folder / "texmf" for folder in folders])
    for folder in folders:
        files.update(collect_font_cache(folder))

    generated = output / "generated"
    generated.mkdir(exist_ok=True)
    (generated / "fonts.list").write_text(font_list(files), encoding="utf-8")
    files["fonts.list"] = generated / "fonts.list"
    files["web2c/texmf.cnf"] = pathlib.Path(__file__).with_name("texmf.cnf")
    files["web2c/luatex/texmf.cnf"] = pathlib.Path(__file__).parents[1] / "luatex-wasm/texmf.cnf"

    sources = {str(source) for source in files.values()}
    for perl in folders:
        if (perl / "origins.txt").exists():
            files.update(collect_perl(perl))
            sources.update((perl / "origins.txt").read_text(encoding="utf-8").splitlines())

    write_licenses(output, sources)
    groups = list(group(files))
    with concurrent.futures.ThreadPoolExecutor() as pool:
        names = list(pool.map(lambda paths: write_blob(output, files, paths), groups))

    # Blobs of earlier runs whose files have changed since.
    for path in (output / "blobs").iterdir():
        if path.name.removesuffix(".gz") not in names:
            path.unlink()

    owner = {path: number for number, paths in enumerate(groups) for path in paths}
    packages = {
        path.rsplit("/", 1)[1]: number
        for path, number in owner.items()
        if path.endswith((".sty", ".cls")) and path.startswith("tex/")
    }
    needs = {}
    for number, paths in enumerate(groups):
        found = set()
        for path in paths:
            if not path.endswith((".sty", ".cls")):
                continue
            for match in REQUIRE.finditer(files[path].read_bytes()):
                for name in match.group(1).decode("latin-1").split(","):
                    for suffix in (".sty", ".cls"):
                        found.add(packages.get(name.strip() + suffix))
        found -= {None, number}
        if found:
            needs[number] = sorted(found)

    directories = {}
    for path in sorted(files):
        directory, _, name = path.rpartition("/")
        directories.setdefault(directory, []).append([name, owner[path]])
    index = {"blobs": names, "needs": needs, "directories": {}}
    for directory, entries in directories.items():
        blobs = {blob for _, blob in entries}
        same = blobs.pop() if len(blobs) == 1 else None
        index["directories"][directory] = {
            "files": [name for name, _ in entries],
            "blob": same if same is not None else [blob for _, blob in entries],
        }
    (output / "index.json").write_text(json.dumps(index, separators=(",", ":")))
    size = sum(path.stat().st_size for path in (output / "blobs").iterdir())
    print(f"{len(files)} files in {len(groups)} blobs, {size / 1e6:.0f} MB")


if __name__ == "__main__":
    main()
