"""Packs a TeX Live installation into static files that the web app downloads piece by piece.

Usage: pack.py [OPTIONS] OUTPUT_DIRECTORY [FOLDER...]

The folders are those that make-fonts.py, ../luatex-wasm/make-font-cache.py and
../biber-wasm/pack-perl.py filled. All are optional.

Small files that are used together, such as a LaTeX package, share one blob; font outlines start
in a blob each. When the blob count would exceed `--max-blobs` (default 15,000, leaving headroom
below Cloudflare's 20,000-file limit), small blobs sharing a directory prefix are deterministically
merged together. Use `--extra-dir` to overlay packages or fonts that TeX Live lacks (such as
`svjour3`). Blobs are gzip files named after their contents, so they can be cached forever.
`index.json` maps every path of the tree to its blob.
"""

import argparse
import concurrent.futures
import gzip
import hashlib
import heapq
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

BLOB_LIMIT = 700_000
# Leaves headroom under Cloudflare's 20,000-file limit for wasm, formats, licenses, and sources.
DEFAULT_MAX_BLOBS = 15_000
MAX_MERGED_BLOB = 4_000_000
REQUIRE = re.compile(rb"\\(?:RequirePackage|usepackage|LoadClass)\s*(?:\[[^\]]*\])?\s*\{([^}]*)\}")


def collect(roots, *, overwrite=False):
    """Returns the files of the tree, as {path: source}."""
    files = {}
    for root in roots:
        if not root.exists():
            continue
        for source in sorted(root.rglob("*")):
            path = source.relative_to(root).as_posix()
            if not WANTED.match(path) or UNWANTED.search(path) or not source.is_file():
                continue
            if overwrite:
                files[path] = source
            else:
                files.setdefault(path, source)
    return files


def collect_extra(folders):
    """Collects overlay packages and fonts from extra TDS directories.

    Each folder may either be a TDS root directly (e.g. containing `tex/latex/...` or
    `fonts/opentype/...`) or contain a `texmf/` subdirectory.
    """
    roots = [
        folder / "texmf" if (folder / "texmf").is_dir() else folder
        for folder in folders
    ]
    return collect(roots, overwrite=True)


def cache_name(font):
    """Returns the name without suffix under which luaotfload keeps what it read from a font."""
    return re.sub(r"[^a-z0-9]+", "-", font.rsplit("/", 1)[-1].rsplit(".", 1)[0].lower())


def collect_font_cache(folder):
    """Returns what luaotfload has read from the fonts and compiled, as {path: source}."""
    cache_dir = folder / "texmf/luatex-cache"
    if not cache_dir.exists():
        return {}
    return {
        source.relative_to(folder / "texmf").as_posix(): source
        for source in sorted(cache_dir.rglob("*.luc"))
    }


def collect_perl(folder):
    """Returns the Perl modules and scripts of Biber, as {path: source}."""
    return {
        f"perl/{source.relative_to(folder).as_posix()}": source
        for part in ["bin", "lib"]
        for source in sorted((folder / part).rglob("*"))
        if source.is_file()
    }


def _merge_groups(groups, files, max_blobs, merge_limit=None):
    """Deterministically merges small groups until `len(groups) <= max_blobs`."""
    if max_blobs is None or max_blobs <= 0 or len(groups) <= max_blobs:
        return groups

    cap = merge_limit if merge_limit is not None else max(BLOB_LIMIT, MAX_MERGED_BLOB)
    current = [
        (sorted(paths), sum(files[path].stat().st_size for path in paths))
        for paths in groups
        if paths
    ]
    remaining = len(current)

    # Pass 1: merge consecutive small groups sharing a common directory prefix (deepest first)
    # so files that are used together stay in the same blob whenever possible.
    for depth in (4, 3, 2, 1, 0):
        if remaining <= max_blobs:
            break
        buckets = {}
        for paths, size in current:
            key = "/".join(paths[0].split("/")[:depth]) if depth > 0 else ""
            buckets.setdefault(key, []).append((paths, size))
        next_current = []
        for key in sorted(buckets):
            bucket = sorted(buckets[key], key=lambda item: item[0][0])
            acc_paths, acc_size = bucket[0]
            for paths, size in bucket[1:]:
                if remaining > max_blobs and acc_size + size <= cap:
                    acc_paths = acc_paths + paths
                    acc_size += size
                    remaining -= 1
                else:
                    next_current.append((acc_paths, acc_size))
                    acc_paths, acc_size = paths, size
            next_current.append((acc_paths, acc_size))
        current = next_current

    # Pass 2: if still above max_blobs, merge the smallest pairs until the limit is met.
    if len(current) > max_blobs:
        counter = 0
        heap = []
        entries = {}
        for paths, size in current:
            entry_id = counter
            counter += 1
            entries[entry_id] = (paths, size)
            heapq.heappush(heap, (size, paths[0], entry_id))
        while len(entries) > max_blobs:
            size_a, _, id_a = heapq.heappop(heap)
            while id_a not in entries:
                size_a, _, id_a = heapq.heappop(heap)
            paths_a, _ = entries.pop(id_a)

            size_b, _, id_b = heapq.heappop(heap)
            while id_b not in entries:
                size_b, _, id_b = heapq.heappop(heap)
            paths_b, _ = entries.pop(id_b)

            merged_paths = sorted(paths_a + paths_b)
            merged_size = size_a + size_b
            new_id = counter
            counter += 1
            entries[new_id] = (merged_paths, merged_size)
            heapq.heappush(heap, (merged_size, merged_paths[0], new_id))
        current = sorted(entries.values(), key=lambda item: item[0][0])

    return [sorted(paths) for paths, _ in current]


def group(files, blob_limit=BLOB_LIMIT, max_blobs=None, merge_limit=None):
    """Splits the paths into lists that become one blob each."""

    def split(paths, depth):
        if len(paths) == 1 or sum(files[path].stat().st_size for path in paths) <= blob_limit:
            yield paths
            return
        parts = {}
        for path in paths:
            parts.setdefault("/".join(path.split("/")[:depth]), []).append(path)
        if len(parts) == len(paths):
            # Files of one directory: large ones on their own, the rest in groups.
            # Metrics shrink to a fifth, and a document needs those of many sizes and shapes.
            limit = blob_limit if paths[0].startswith("fonts/tfm/") else blob_limit / 4
            rest, size = [], 0
            for path in paths:
                length = files[path].stat().st_size
                if length > limit:
                    yield [path]
                    continue
                if rest and size + length > limit:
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
    groups = []
    if perl:
        groups.append(perl)
    for paths in units.values():
        if any(path.startswith("luatex-cache/") for path in paths):
            groups.append(paths)
        else:
            groups.extend(split(paths, 4))
    yield from _merge_groups(groups, files, max_blobs, merge_limit=merge_limit)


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


def write_licenses(output, sources, *, has_extra=False):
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
    extra_note = (
        "Custom packages and fonts added with --extra-dir keep their own licences.\n"
        if has_extra
        else ""
    )
    (licenses / "PACKAGES.txt").write_text(
        "The fonts, macros and styles in ../blobs come unchanged from these Ubuntu packages.\n"
        "Only the documentation inside Biber's Perl modules is left out.\n"
        "Metafont made the pictures in fonts/pk and the metrics in fonts/tfm/public/cm-super from them.\n"
        + extra_note
        + "\n"
        + "\n".join(rows),
        encoding="utf-8",
    )


def parse_args(argv=None):
    parser = argparse.ArgumentParser(
        description="Pack a TeX Live installation into static gzip blobs and index.json."
    )
    parser.add_argument("output", type=pathlib.Path, help="Output directory (site root)")
    parser.add_argument(
        "folders",
        nargs="*",
        type=pathlib.Path,
        help="Optional folders from make-fonts.py, make-font-cache.py, or pack-perl.py",
    )
    parser.add_argument(
        "--root",
        dest="roots",
        action="append",
        type=pathlib.Path,
        default=None,
        help="TeX Live texmf root directory (repeatable; overrides the default Ubuntu paths)",
    )
    parser.add_argument(
        "--extra-dir",
        dest="extra_dirs",
        action="append",
        type=pathlib.Path,
        default=[],
        help="Overlay TDS directory with custom packages or fonts (repeatable; overrides TeX Live files)",
    )
    parser.add_argument(
        "--blob-limit",
        type=int,
        default=BLOB_LIMIT,
        help=f"Target uncompressed size per blob in bytes before merging (default: {BLOB_LIMIT})",
    )
    parser.add_argument(
        "--max-blobs",
        type=int,
        default=DEFAULT_MAX_BLOBS,
        help=(
            f"Maximum number of blobs to emit; small blobs are merged when exceeded "
            f"(default: {DEFAULT_MAX_BLOBS}; 0 disables merging)"
        ),
    )
    parser.add_argument(
        "--merge-limit",
        type=int,
        default=MAX_MERGED_BLOB,
        help=(
            f"Soft uncompressed size cap in bytes when merging small blobs "
            f"(default: {MAX_MERGED_BLOB})"
        ),
    )
    return parser.parse_args(argv)


def main(argv=None):
    args = parse_args(argv)
    output = args.output
    (output / "blobs").mkdir(parents=True, exist_ok=True)
    roots = [root.resolve() for root in args.roots] if args.roots else ROOTS
    folders = [folder.resolve() for folder in args.folders]
    extra_dirs = [folder.resolve() for folder in args.extra_dirs]

    files = collect(roots + [folder / "texmf" for folder in folders])
    for folder in folders:
        files.update(collect_font_cache(folder))
    if extra_dirs:
        files.update(collect_extra(extra_dirs))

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

    write_licenses(output, sources, has_extra=bool(extra_dirs))
    max_blobs = args.max_blobs if args.max_blobs > 0 else None
    groups = list(
        group(
            files,
            blob_limit=args.blob_limit,
            max_blobs=max_blobs,
            merge_limit=args.merge_limit,
        )
    )
    with concurrent.futures.ThreadPoolExecutor() as pool:
        names = list(pool.map(lambda paths: write_blob(output, files, paths), groups))

    # Blobs of earlier runs whose files have changed since.
    live_names = set(names)
    for path in (output / "blobs").iterdir():
        if path.name.removesuffix(".gz") not in live_names:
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
    main(sys.argv[1:])
