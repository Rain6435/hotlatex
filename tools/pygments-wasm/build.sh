#!/bin/bash
# Makes `$OUT/python.wasm` and `$OUT/python.zip` from Python for WebAssembly and Pygments, and puts
# their licences into `$OUT/licenses`.
set -euo pipefail

: "${OUT:?directory for the results}"
WORK=${WORK:-/tmp/pygments-wasm}
here=$(cd "$(dirname "$0")" && pwd)

PYTHON=3.13.11
PYTHON_URL=https://github.com/brettcannon/cpython-wasi-build/releases/download/v$PYTHON/python-$PYTHON-wasi_sdk-24.zip
PYTHON_LICENCE=https://raw.githubusercontent.com/python/cpython/v$PYTHON/LICENSE
PYTHON_SHA256=e99a617738ade87cd263aa46cace7173faa91b5de994499c83e49d132c40bb77
PYGMENTS=2.21.0

mkdir -p "$WORK" "$OUT/licenses"
archive=$WORK/python-$PYTHON.zip
[ -e "$archive" ] || curl -fsSL "$PYTHON_URL" -o "$archive"
echo "$PYTHON_SHA256  $archive" | sha256sum -c -
rm -rf "$WORK/python" "$WORK/pygments"
unzip -q "$archive" -d "$WORK/python"
python3 -m pip install --quiet --no-deps --no-compile --only-binary=:all: --target "$WORK/pygments" \
    "pygments==$PYGMENTS"

# Without the names of its functions, it is below the size that some hosts allow for a file.
"${WASM_OPT:-wasm-opt}" --enable-bulk-memory --enable-sign-ext --enable-mutable-globals \
    --enable-nontrapping-float-to-int --strip-debug --strip-producers -O2 \
    "$WORK/python/python.wasm" -o "$OUT/python.wasm"

# The compiled files have to come from the same version of Python, which is there already.
cat > "$WORK/pack.mjs" <<'J'
import { WASI } from 'node:wasi';
import { readFileSync } from 'node:fs';
const [wasm, work, here, out, library] = process.argv.slice(2);
const wasi = new WASI({
  version: 'preview1',
  args: ['python', '-B', '/here/pack.py', "/library", '/work/pygments/pygments', '/out/python.zip'],
  env: { PYTHONHOME: '/work/python', PYTHONPATH: '/library' },
  preopens: { '/work': work, '/here': here, '/out': out, '/library': library },
});
const { instance } = await WebAssembly.instantiate(readFileSync(wasm), wasi.getImportObject());
process.exit(wasi.start(instance));
J
library=$(dirname "$(find "$WORK/python/lib" -name os.py -path '*python3*' | head -1)")
node --no-warnings "$WORK/pack.mjs" "$OUT/python.wasm" "$WORK" "$here" "$OUT" "$library"
curl -fsSL "$PYTHON_LICENCE" -o "$OUT/licenses/python.txt"
cp "$WORK"/pygments/pygments-*.dist-info/licenses/LICENSE "$OUT/licenses/pygments.txt"
ls -l "$OUT"/python.*
