/**
 * Dumps `xelatex.fmt` and `pdflatex.fmt` with the WebAssembly engine, since a format only fits the
 * binary that made it.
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
const module = new WebAssembly.Module(readFileSync(join(site, 'xetex.wasm')));
const sources = ['xelatex.ini', 'pdflatex.ini', 'pdftex-commands.tex', 'hlx-latex.tex', 'hlx-engine.tex'];

for (const name of process.argv.length > 3 ? process.argv.slice(3) : ['xelatex', 'pdflatex']) {
  const work = new Map(
    sources.map((file) => [`/work/${file}`, readFileSync(new URL(file, import.meta.url))]),
  );
  const engine = new EngineHost(
    module,
    [
      '/texmf/bin/xetex',
      '-ini',
      '-etex',
      '-progname=xelatex',
      '-interaction=nonstopmode',
      `${name}.ini`,
      '\\dump',
    ],
    tree,
    work,
  );
  const status = engine.call('_start');
  const dumped = engine.output(`/work/${name}.fmt`);
  const log = new TextDecoder().decode(engine.output(`/work/${name}.log`));
  if (process.env.LOG) writeFileSync(`${process.env.LOG}/${name}.log`, log);
  if (status !== 0 || dumped.length === 0) {
    const problem = log.search(/^! /m);
    console.error(problem < 0 ? log.slice(-3000) : log.slice(Math.max(0, problem - 200), problem + 2000));
    process.exit(1);
  }
  // XeTeX compresses formats lightly. It also reads plain ones, which start faster.
  const format = gunzipSync(dumped);
  writeFileSync(join(site, `${name}.fmt.gz`), gzipSync(format, { level: 9 }));
  console.log(`${name}.fmt: ${format.length} bytes`);
}
