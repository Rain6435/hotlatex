/**
 * Dumps `xelatex.fmt` with the WebAssembly engine, since a format only fits the binary that made it.
 *
 * Usage: node build-format.ts SITE_DIRECTORY   (which holds xetex.wasm and the output of pack.py)
 */
import { readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { gunzipSync, gzipSync } from 'node:zlib';

import { EngineHost } from '../../web/src/tex/engineHost.ts';
import { TexTree } from '../../web/src/tex/texTree.ts';

const site = process.argv[2]!;
const tree = new TexTree(JSON.parse(readFileSync(join(site, 'index.json'), 'utf8')), (blob) =>
  readFileSync(join(site, 'blobs', `${blob}.gz`)),
);
const work = new Map([
  ['/work/xelatex.ini', readFileSync(new URL('./xelatex.ini', import.meta.url))],
]);
const engine = new EngineHost(
  new WebAssembly.Module(readFileSync(join(site, 'xetex.wasm'))),
  ['/texmf/bin/xetex', '-ini', '-etex', '-progname=xelatex', '-interaction=nonstopmode', 'xelatex.ini', '\\dump'],
  tree,
  work,
);
const status = engine.call('_start');
const dumped = engine.output('/work/xelatex.fmt');
if (status !== 0 || dumped.length === 0) {
  console.error(engine.terminal.slice(-3000));
  console.error(new TextDecoder().decode(engine.output('/work/xelatex.log')).slice(-2000));
  process.exit(1);
}
// XeTeX compresses formats lightly. It also reads plain ones, which start faster.
const format = gunzipSync(dumped);
writeFileSync(join(site, 'xelatex.fmt.gz'), gzipSync(format, { level: 9 }));
console.log(`xelatex.fmt: ${format.length} bytes`);
