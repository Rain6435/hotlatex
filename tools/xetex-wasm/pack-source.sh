#!/usr/bin/env bash
# Collects the source code of xetex.wasm and bibtex.wasm in `$1/source`, which has to be offered
# to everyone who gets these files, as they contain code under the GNU GPL.
#
# The source packages have to be those that build-engine.sh has compiled, in `$WORK/src`.
set -euo pipefail

HERE=$(cd "$(dirname "$0")" && pwd)
SITE=$(realpath "${1:?usage: pack-source.sh SITE_DIRECTORY}")
WORK=${WORK:-/tmp/xetex-wasm}
# Some hosts take no files over 25 MiB.
PART=20000000
EMSCRIPTEN=$(emcc -dumpversion)

mkdir -p "$SITE/source" "$WORK/archive"
cd "$WORK/archive"
for package in $(sed -n 's/^for package in \(.*\); do$/\1/p' "$HERE/build-engine.sh"); do
    changelog=$WORK/src/$package/debian/changelog
    version=$(sed -n '1s/.*(\(.*\)).*/\1/p' "$changelog")
    dsc=${package}_${version#*:}.dsc
    [ -f "$dsc" ] ||
        apt-get source --download-only -o APT::Sandbox::User=root "$package=$version"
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
done

cp /usr/share/common-licenses/GPL-2 "$SITE/source/GPL-2.txt"

# The scripts and code of hotlatex that turn them into the engines.
tar -czf "$SITE/source/hotlatex-xetex-wasm.tar.gz" --owner=0 --group=0 --sort=name \
    -C "$HERE/../.." LICENSE-MIT LICENSE-APACHE tools/xetex-wasm web/src/tex

cat >"$SITE/source/README.txt" <<TEXT
Source code of xetex.wasm and bibtex.wasm
=========================================

These are XeTeX and BibTeX, compiled to WebAssembly with Emscripten
$EMSCRIPTEN. They come from the Ubuntu source packages in this folder, with
the changes that hotlatex-xetex-wasm.tar.gz makes to them. XeTeX contains code
under the GNU General Public License, version 2 or later; see GPL-2.txt.

To build them, unpack hotlatex-xetex-wasm.tar.gz, put the source packages in
/tmp/xetex-wasm/src and follow tools/xetex-wasm/README.md. Files that end in
.part0, .part1 and so on are pieces of one file. Join them first:

    cat NAME.part* > NAME

Files:

$(cd "$SITE/source" && sha256sum -- *_* hotlatex-*)
TEXT
du -sh "$SITE/source"
