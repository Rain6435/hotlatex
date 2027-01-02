"""Reads the fonts that pack.py packs with the luaotfload of TeX Live, so that LuaLaTeX need not.

Usage: make-font-cache.py [--root DIR]... [--extra-dir DIR]... OUTPUT_DIRECTORY

Reading a font takes luaotfload between half a second and a minute in WebAssembly. This writes what
it keeps of each, and the list in which it looks for fonts by name. `run.ts cache` compiles both.
Fonts that are there already are not read again.
"""

import argparse
import concurrent.futures
import gzip
import os
import pathlib
import re
import runpy
import subprocess
import sys

FONTS_PER_RUN = 12
# The hosts of the engine tell these for every file of the tree. luaotfload compares them.
SIZE, TIME = 1, 0
FONT_PATTERN = re.compile(r"fonts/(opentype|truetype)/.*\.(otf|ttf|ttc)$", re.IGNORECASE)


def parse_args(argv=None):
    parser = argparse.ArgumentParser(
        description="Pre-build luaotfload font cache for all fonts packed by pack.py."
    )
    parser.add_argument("output", type=pathlib.Path, help="Output directory for the font cache")
    parser.add_argument(
        "--root",
        dest="roots",
        action="append",
        type=pathlib.Path,
        default=None,
        help="TeX Live texmf root directory (repeatable; overrides pack.py's default ROOTS)",
    )
    parser.add_argument(
        "--extra-dir",
        dest="extra_dirs",
        action="append",
        type=pathlib.Path,
        default=[],
        help="Overlay TDS directory with extra fonts (repeatable; matches pack.py --extra-dir)",
    )
    return parser.parse_args(argv)


def main(argv=None):
    args = parse_args(argv)
    pack = runpy.run_path(
        str(pathlib.Path(__file__).parent / "../xetex-wasm/pack.py"), run_name="pack"
    )
    output = args.output.resolve()
    work = output / "work"
    cache = work / "cache/luatex-cache/generic"
    texmf = output / "texmf/luatex-cache/generic"
    for folder in [cache, texmf / "names", texmf / "fonts/otl"]:
        folder.mkdir(parents=True, exist_ok=True)

    roots = [root.resolve() for root in args.roots] if args.roots else pack["ROOTS"]
    extra_dirs = [folder.resolve() for folder in args.extra_dirs]

    collected = pack["collect"](roots)
    if extra_dirs:
        collected.update(pack["collect_extra"](extra_dirs))

    fonts = []
    for path, source in sorted(collected.items()):
        if FONT_PATTERN.match(path):
            link = work / "tree" / path
            link.parent.mkdir(parents=True, exist_ok=True)
            if link.is_symlink() and link.readlink() != source:
                link.unlink()
            if not link.is_symlink():
                link.symlink_to(source)
            fonts.append(link.name)
    fonts = sorted(set(fonts))

    environment = {
        **os.environ,
        "TEXMFVAR": str(work / "cache"),
        "TEXMFCACHE": str(work / "cache"),
        "OPENTYPEFONTS": f"{work}/tree/fonts/opentype//",
        "TTFONTS": f"{work}/tree/fonts/truetype//",
        "T1FONTS": f"{work}/none",
        # TeX Live's settings take the place of an empty value.
        "OSFONTDIR": f"{work}/none",
    }

    def run(*command):
        subprocess.run(command, env=environment, cwd=work, stdout=subprocess.DEVNULL, check=False)

    # Without the fonts of this computer.
    (work / "luaotfload.conf").write_text(
        "[db]\n  location-precedence = texmf\n", encoding="utf-8"
    )
    run("luaotfload-tool", "--update", "--force")
    names = gzip.decompress((cache / "names/luaotfload-names.lua.gz").read_bytes()).decode("utf-8")
    (texmf / "names/luaotfload-names.lua").write_text(
        names.replace(f"{work}/tree/", "/texmf/"), encoding="utf-8"
    )

    def is_read(font):
        return (cache / "fonts/otl" / f"{pack['cache_name'](font)}.lua").exists()

    def read(number, group):
        lines = [f"\\font\\x={{file:{font}:mode=node}}\\relax" for font in group]
        text = "\n".join(["\\input luaotfload.sty \\batchmode", *lines, "\\bye\n"])
        (work / f"read{number}.tex").write_text(text, encoding="utf-8")
        run("luahbtex", "-fmt=luahbtex", "-interaction=batchmode", f"read{number}.tex")

    missing = [font for font in fonts if not is_read(font)]
    groups = [
        missing[start : start + FONTS_PER_RUN] for start in range(0, len(missing), FONTS_PER_RUN)
    ]
    with concurrent.futures.ThreadPoolExecutor(os.cpu_count() or 1) as pool:
        list(pool.map(read, range(len(groups)), groups))

    for source in sorted((cache / "fonts/otl").glob("*.lua")):
        text = source.read_text(encoding="utf-8", errors="surrogateescape")
        text, sizes = re.subn(r'(?m)^( \["size"\]=)\d+', rf"\g<1>{SIZE}", text)
        text, times = re.subn(r'(?m)^( \["time"\]=)\d+', rf"\g<1>{TIME}", text)
        if (sizes, times) != (1, 1):
            sys.exit(f"{source}: cannot find size and time")
        text = text.replace(f"{work}/tree/", "/texmf/")
        target = texmf / "fonts/otl" / source.name
        target.write_text(text, encoding="utf-8", errors="surrogateescape")
    print(f"{len(fonts)} fonts, {sum(map(is_read, fonts))} of them read")


if __name__ == "__main__":
    main()
