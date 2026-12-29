/**
 * Makes the format for `pdftex.wasm`, and typesets documents with it in Node.js.
 *
 * Usage: node run.ts format SITE
 *        node run.ts compile SITE MAIN.tex OUTPUT_DIRECTORY
 *
 * SITE holds pdftex.wasm, bibtex.wasm and the output of ../xetex-wasm/pack.py. With the environment
 * variable SOURCE_DATE_EPOCH, documents are set at that time instead of now.
 */
import { mkdirSync, readFileSync, readdirSync, writeFileSync } from 'node:fs';
import { basename, dirname, join, relative } from 'node:path';
import { gunzipSync, gzipSync } from 'node:zlib';

import { EngineExit, EngineHost } from '../../web/src/tex/engineHost.ts';
import type { EngineHooks, WorkFiles } from '../../web/src/tex/engineHost.ts';
import { TexTree } from '../../web/src/tex/texTree.ts';

const PROGRAM = '/texmf/bin/pdftex';
const TRANSLATION = '/usr/share/texlive/texmf-dist/web2c/cp227.tcx';
const EVENT_PAGE = 2;

export function openSite(site: string): { module: WebAssembly.Module; tree: TexTree } {
  const tree = new TexTree(JSON.parse(readFileSync(join(site, 'index.json'), 'utf8')), (blob) =>
    readFileSync(join(site, 'blobs', `${blob}.gz`)),
  );
  tree.add(PROGRAM, new Uint8Array());
  tree.add('/texmf/web2c/texmf.cnf', readFileSync(new URL('texmf.cnf', import.meta.url)));
  return { module: new WebAssembly.Module(readFileSync(join(site, 'pdftex.wasm'))), tree };
}

export function start(
  { module, tree }: ReturnType<typeof openSite>,
  args: string[],
  work: WorkFiles,
  hooks: EngineHooks = {},
): EngineHost {
  return new EngineHost(
    module,
    [PROGRAM, '-progname=pdflatex', '-interaction=nonstopmode', ...args],
    tree,
    work,
    hooks,
  );
}

function makeFormat(site: string, name: string): void {
  const work: WorkFiles = new Map([
    [`/work/${name}.ini`, readFileSync(new URL(`${name}.ini`, import.meta.url))],
    ['/work/hlx-latex.tex', readFileSync(new URL('../xetex-wasm/hlx-latex.tex', import.meta.url))],
    // Bytes above 127 go into the log and the `.aux` file as they are, as with TeX Live's format.
    ['/work/cp227.tcx', readFileSync(TRANSLATION)],
  ]);
  const options = ['-ini', '-etex', '-translate-file=cp227.tcx', `${name}.ini`];
  const engine = start(openSite(site), options, work);
  const status = engine.call('_start');
  const dumped = engine.output(`/work/${name}.fmt`);
  if (status !== 0 || dumped.length === 0) {
    console.error(engine.terminal.slice(-3000));
    process.exit(1);
  }
  // pdfTeX compresses formats lightly. It also reads plain ones, which start faster.
  const format = gunzipSync(dumped);
  writeFileSync(join(site, `pdftex-${name}.fmt.gz`), gzipSync(format, { level: 9 }));
  console.log(`${name}.fmt: ${format.length} bytes`);
}

/** Reads the files of a project; TeX's own output from earlier runs is left out. */
export function readProject(directory: string): WorkFiles {
  const work: WorkFiles = new Map();
  for (const entry of readdirSync(directory, { recursive: true, withFileTypes: true })) {
    if (entry.isFile()) {
      const path = join(entry.parentPath, entry.name);
      work.set(`/work/${relative(directory, path)}`, readFileSync(path));
    }
  }
  return work;
}

export function addFormat(site: string, tree: TexTree): void {
  tree.add(
    '/texmf/web2c/pdflatex.fmt',
    gunzipSync(readFileSync(join(site, 'pdftex-pdflatex.fmt.gz'))),
  );
}

function compile(site: string, main: string, output: string): void {
  const loaded = openSite(site);
  addFormat(site, loaded.tree);
  const work = readProject(dirname(main));
  const job = basename(main).replace(/\.[^.]*$/, '');
  const bibtex = new WebAssembly.Module(readFileSync(join(site, 'bibtex.wasm')));
  for (let pass = 1, changed = true; changed && pass <= 5; pass++) {
    let pages = 0;
    const from = performance.now();
    const engine = start(loaded, ['-fmt=pdflatex', basename(main)], work, {
      safePoint: (events) => {
        pages += events & EVENT_PAGE ? 1 : 0;
      },
    });
    let status: number | string | undefined;
    try {
      status = engine.call('_start');
    } catch (error) {
      if (!(error instanceof EngineExit)) {
        console.error(engine.terminal.slice(-2000));
        throw error;
      }
      status = error.status;
    }
    const seconds = ((performance.now() - from) / 1000).toFixed(2);
    const memory = Math.round(engine.memory.buffer.byteLength / 1e6);
    console.log(`pass ${pass}: status ${status}, ${pages} pages, ${seconds} s, ${memory} MB`);
    changed = false;
    mkdirSync(output, { recursive: true });
    for (const [path, { file }] of engine.files.outputs) {
      const bytes = file.view().slice();
      writeFileSync(join(output, basename(path)), bytes);
      if (!/\.(log|pdf)$/.test(path)) {
        changed ||= Buffer.compare(work.get(path) ?? new Uint8Array(), bytes) !== 0;
        work.set(path, bytes);
      }
    }
    const aux = Buffer.from(work.get(`/work/${job}.aux`) ?? []).toString('latin1');
    if (pass === 1 && aux.includes('\\bibdata')) {
      const run = new EngineHost(bibtex, ['/texmf/bin/bibtex', job], loaded.tree, work);
      run.call('_start');
      const bbl = run.output(`/work/${job}.bbl`);
      const messages = Buffer.from(run.output(`/work/${job}.blg`)).toString('latin1');
      const missing = messages.includes("I couldn't open");
      // Papers often come with the finished bibliography instead of the database.
      if (bbl.length > 0 && !(missing && work.has(`/work/${job}.bbl`))) {
        work.set(`/work/${job}.bbl`, bbl.slice());
        changed = true;
      }
    }
  }
}

if (import.meta.main ?? process.argv[1] === import.meta.filename) {
  const [command, site, main, output] = process.argv.slice(2);
  if (process.env.SOURCE_DATE_EPOCH) {
    const now = Number(process.env.SOURCE_DATE_EPOCH) * 1000;
    Date.now = () => now;
  }
  if (command === 'format' && site) {
    makeFormat(site, 'pdflatex');
    makeFormat(site, 'latex');
    makeFormat(site, 'plain');
  } else if (command === 'compile' && site && main && output) {
    compile(site, main, output);
  } else {
    console.error('usage: run.ts format SITE | compile SITE MAIN.tex OUTPUT_DIRECTORY');
    process.exit(2);
  }
}
