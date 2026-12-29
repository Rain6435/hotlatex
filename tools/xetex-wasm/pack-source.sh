#!/usr/bin/env bash
# Collects the source code of xetex.wasm, bibtex.wasm, makeindex.wasm and, if it is there, pdftex.wasm in `$1/source`.
# It has to be offered to everyone who gets these files, as they contain code under the GNU GPL.
#
# The source packages have to be those that the two build-engine.sh have compiled, in `$WORK/src` and
# `$PDFTEX_WORK/src`.
set -euo pipefail

HERE=$(cd "$(dirname "$0")" && pwd)
SITE=$(realpath "${1:?usage: pack-source.sh SITE_DIRECTORY}")
WORK=${WORK:-/tmp/xetex-wasm}
PDFTEX_WORK=${PDFTEX_WORK:-/tmp/pdftex-wasm}
# Some hosts take no files over 25 MiB.
PART=20000000
EMSCRIPTEN=$(emcc -dumpversion)

mkdir -p "$SITE/source" "$WORK/archive"
cd "$WORK/archive"

# Prints a line with name and version for each package that the script `$1` has compiled in `$2`.
packages() {
    local package version
    for package in $(sed -n 's/^for package in \(.*\); do$/\1/p' "$1"); do
        version=$(sed -n '1s/.*(\(.*\)).*/\1/p' "$2/src/$package/debian/changelog")
        echo "$package $version"
    done
}
list=$(packages "$HERE/build-engine.sh" "$WORK")
engines="xetex.wasm, bibtex.wasm and makeindex.wasm"
if [ -e "$SITE/pdftex.wasm" ]; then
    engines="xetex.wasm, bibtex.wasm, makeindex.wasm and pdftex.wasm"
    # Both engines may come from the same packages.
    more=$(packages "$HERE/../pdftex-wasm/build-engine.sh" "$PDFTEX_WORK")
    list=$(sort -u <<<"$list"$'\n'"$more")
fi

while read -r package version; do
    dsc=${package}_${version#*:}.dsc
    [ -f "$dsc" ] ||
        apt-get source --download-only -o APT::Sandbox::User=root "$package=$version" </dev/null
    # The signed list in the .dsc file names all other files of the package.
    files=$(sed -n '/^Checksums-Sha256:/,/^[^ ]/s/^ \([0-9a-f]\{64\}\) [0-9]* \(.*\)/\1  \2/p' "$dsc")
    sha256sum --quiet --check <<<"$files"
    for file in "$dsc" $(cut -c67- <<<"$files"); do
        rm -f "$SITE/source/$file" "$SITE/source/$file.part"*
        if [ "$(stat -c %s "$file")" -gt "$PART" ]; then
            split -b "$PART" -d -a 1 "$file" "$SITE/source/$file.part"
        else
            cp "$file" "$SITE/source/"
        fi
    done
done <<<"$list"

cp /usr/share/common-licenses/GPL-2 "$SITE/source/GPL-2.txt"
cp "$WORK/src/texlive-bin/texk/makeindexk/COPYING" "$SITE/source/MakeIndex-licence.txt"

# The scripts and code of hotlatex that turn them into the engines.
rm -f "$SITE/source/hotlatex-"*
tar -czf "$SITE/source/hotlatex-tex-wasm.tar.gz" --owner=0 --group=0 --sort=name \
    -C "$HERE/../.." LICENSE-MIT LICENSE-APACHE tools/xetex-wasm tools/pdftex-wasm web/src/tex

cat >"$SITE/source/README.txt" <<TEXT
Source code of $engines
======================================================

These are XeTeX, BibTeX, MakeIndex and pdfTeX, compiled to WebAssembly with Emscripten
$EMSCRIPTEN. They come from the Ubuntu source packages in this folder, with
the changes that hotlatex-tex-wasm.tar.gz makes to them. XeTeX and pdfTeX are
under the GNU General Public License, version 2 or later, or contain code that
is; see GPL-2.txt. MakeIndex has a licence of its own; see MakeIndex-licence.txt.

To build them, unpack hotlatex-tex-wasm.tar.gz, put the source packages in
/tmp/xetex-wasm/src and /tmp/pdftex-wasm/src, and follow the README.md in
tools/xetex-wasm and tools/pdftex-wasm. Files that end in .part0, .part1 and
so on are pieces of one file. Join them first:

    cat NAME.part* > NAME

Files:

$(cd "$SITE/source" && sha256sum -- *_* hotlatex-*)
TEXT
du -sh "$SITE/source"
