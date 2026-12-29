#!/usr/bin/env bash
# Builds the public demo in web/demo/dist: the editor, the TeX files, and the licences and source
# code that have to come with them.
#
# Needs the TeX files from tools/xetex-wasm and tools/pdftex-wasm at web/public/tex, wasm-pack, cargo-about and npm.
set -euo pipefail

cd "$(dirname "$0")/.."
DIST=demo/dist
TEX=public/tex

for file in index.json pdftex.wasm pdftex-pdflatex.fmt.gz xetex.wasm pdflatex.fmt.gz licenses/PACKAGES.txt source/README.txt; do
    [ -e "$TEX/$file" ] || {
        echo "web/$TEX/$file is missing; see tools/xetex-wasm/README.md" >&2
        exit 1
    }
done
# Every engine needs its source code beside it.
for engine in xetex bibtex makeindex pdftex luahbtex biber; do
    if [ -e "$TEX/$engine.wasm" ] && ! grep -qF "$engine.wasm" "$TEX/source/README.txt"; then
        echo "the source code of $engine.wasm is missing; run tools/xetex-wasm/pack-source.sh again" >&2
        exit 1
    fi
done

npm ci
# wasm-pack downloads an old wasm-opt, so the one from npm is used.
npm run build:wasm -- --no-opt
wasm=src/wasm-pkg/hlx_wasm_bg.wasm
npx --yes --package binaryen@134.0.0 wasm-opt -O3 "$wasm" -o "$wasm.opt"
mv "$wasm.opt" "$wasm"

VITE_LICENSES_URL=licenses.html npm run build -- --outDir "$DIST" --emptyOutDir
rm -rf "$DIST/tex/generated"
cp demo/_headers "$DIST"
# Fills one of the lists in licenses.html with links to files.
links() {
    (cd "$DIST" && find "$1" -type f ! -name README.txt ! -name GPL-2.txt ! -name MakeIndex-licence.txt ! -name Artistic.txt ! -name PACKAGES.txt | LC_ALL=C sort) |
        sed -E 's|(.*)/([^/]*)|      <li><a href="\1/\2">\2</a></li>|'
}
awk -v source="$(links tex/source)" -v tex="$(links tex/licenses)" '
    /<ul id="source">/ { list = source }
    /<ul id="tex">/ { list = tex }
    /build.sh lists/ { print list; next }
    { print }
' demo/licenses.html >"$DIST/licenses.html"

licenses=$DIST/licenses
mkdir -p "$licenses"
cp ../LICENSE-MIT "$licenses/hotlatex-MIT.txt"
cp ../LICENSE-APACHE "$licenses/hotlatex-Apache-2.0.txt"
cp ../crates/hlx-backend/assets/LICENSE-DEJAVU.txt "$licenses/dejavu-fonts.txt"
(cd .. && cargo about generate --manifest-path crates/hlx-wasm/Cargo.toml \
    --target wasm32-unknown-unknown --locked --fail about.hbs) >"$licenses/rust-crates.txt"
npm ls --omit=dev --all --parseable | tail -n +2 | sort -u | while read -r package; do
    printf '%s\n\n' "$(basename "$(dirname "$package")" | grep '^@' || true)/$(basename "$package")"
    cat "$package"/LICENSE*
    printf '\n%s\n\n' "--------------------------------------------------------------------------------"
done | sed 's|^/||' >"$licenses/npm-packages.txt"

# The limits of Cloudflare's free plan.
files=$(find "$DIST" -type f | wc -l)
large=$(find "$DIST" -type f -size +25M)
echo "$files files, $(du -sh "$DIST" | cut -f1)"
if [ "$files" -gt 20000 ] || [ -n "$large" ]; then
    echo "too many or too large files for the free plan: $large" >&2
    exit 1
fi
