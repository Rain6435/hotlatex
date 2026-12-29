/**
 * Makes the format for `luahbtex.wasm`, and typesets documents with it in Node.js.
 *
 * Usage: node run.ts format SITE
 *        node run.ts cache SITE FONT_CACHE
 *        node run.ts japanese SITE FONT_CACHE
 *        node run.ts compile SITE MAIN.tex OUTPUT_DIRECTORY
 *
 * SITE holds luahbtex.wasm, bibtex.wasm and the output of ../xetex-wasm/pack.py. With the environment
 * variable SOURCE_DATE_EPOCH, documents are set at that time instead of now.
 */
import { mkdirSync, readFileSync, readdirSync, writeFileSync } from 'node:fs';
import { basename, dirname, join, relative } from 'node:path';
import { gunzipSync, gzipSync } from 'node:zlib';

import { EngineExit, EngineHost } from '../../web/src/tex/engineHost.ts';
import type { EngineHooks, WorkFiles } from '../../web/src/tex/engineHost.ts';
import { TexTree } from '../../web/src/tex/texTree.ts';
import type { TreeIndex } from '../../web/src/tex/texTree.ts';

const PROGRAM = '/texmf/bin/luahbtex';
const EVENT_PAGE = 2;

export function openSite(site: string): { module: WebAssembly.Module; tree: TexTree } {
  const tree = new TexTree(JSON.parse(readFileSync(join(site, 'index.json'), 'utf8')), (blob) =>
    readFileSync(join(site, 'blobs', `${blob}.gz`)),
  );
  tree.add(PROGRAM, new Uint8Array());
  return { module: new WebAssembly.Module(readFileSync(join(site, 'luahbtex.wasm'))), tree };
}

export function start(
  { module, tree }: ReturnType<typeof openSite>,
  args: string[],
  work: WorkFiles,
  hooks: EngineHooks = {},
): EngineHost {
  return new EngineHost(
    module,
    [PROGRAM, '-progname=lualatex', '-interaction=nonstopmode', ...args],
    tree,
    work,
    hooks,
    // Lua libraries expect these two.
    ['TEXMFCNF=/texmf/web2c/luatex', 'PATH=/bin', 'HOME=/work'],
  );
}

function makeFormat(site: string, name: string): void {
  const work: WorkFiles = new Map([
    [`/work/${name}.ini`, readFileSync(new URL(`${name}.ini`, import.meta.url))],
    ['/work/hlx-latex.tex', readFileSync(new URL('../xetex-wasm/hlx-latex.tex', import.meta.url))],
  ]);
  const options = ['-ini', `${name}.ini`];
  const engine = start(openSite(site), options, work);
  const status = engine.call('_start');
  const dumped = engine.output(`/work/${name}.fmt`);
  if (status !== 0 || dumped.length === 0) {
    console.error(engine.terminal.slice(-3000));
    process.exit(1);
  }
  // LuaTeX compresses formats lightly.
  const format = gunzipSync(dumped);
  writeFileSync(join(site, `luahbtex-${name}.fmt.gz`), gzipSync(format, { level: 9 }));
  console.log(`${name}.fmt: ${format.length} bytes`);
}

/** Compiles the output of make-font-cache.py, which the engine loads much faster then. */
function compileCache(site: string, directory: string): void {
  const root = join(directory, 'texmf/luatex-cache');
  const loaded = openSite(site);
  for (const entry of readdirSync(root, { recursive: true, withFileTypes: true })) {
    if (!entry.name.endsWith('.lua')) {
      continue;
    }
    const path = join(entry.parentPath, entry.name);
    const work: WorkFiles = new Map([
      ['/work/in.lua', readFileSync(path)],
      ['/work/main.lua', Buffer.from('io.open("out.luc", "wb"):write(string.dump(loadfile("in.lua"), true))')],
    ]);
    const engine = new EngineHost(loaded.module, [PROGRAM, '--luaonly', 'main.lua'], loaded.tree, work);
    const status = engine.call('_start');
    const compiled = engine.output('/work/out.luc');
    if (status !== 0 || compiled.length === 0) {
      throw new Error(`${path}: ${engine.terminal.slice(-1000)}`);
    }
    writeFileSync(path.replace(/lua$/, 'luc'), compiled);
  }
}

/** Fonts of which LuaTeX-ja keeps notes of its own, which take seconds to make. */
const JAPANESE_FONTS =
  /^\/texmf\/fonts\/(?:opentype|truetype)\/.*\/(haranoaji(?:mincho|gothic)-|fandol|ipaex?[gm]).*\.(otf|ttf)$/i;
const JAPANESE_CLASSES = ['\\documentclass{ltjsarticle}\n', '\\documentclass[fontset=fandol]{ctexart}\n'];

/** Adds what LuaTeX-ja keeps of character sets and fonts, with the engine that uses it later. */
function addJapaneseCache(site: string, directory: string): void {
  const loaded = openSite(site);
  addFormat(site, loaded.tree);
  // LuaTeX-ja only writes to a folder that exists.
  loaded.tree.add('/texmf/luatex-cache/luatexja/none', new Uint8Array());
  const index = JSON.parse(readFileSync(join(site, 'index.json'), 'utf8')) as TreeIndex;
  const lines = Object.entries(index.directories)
    .flatMap(([folder, { files }]) => files.map((name) => `/texmf/${folder}/${name}`))
    .filter((path) => JAPANESE_FONTS.test(path))
    .map((path) => `\\jfont\\x={file:${basename(path)}:jfm=ujis} \\x あ\n`);
  const styles = '\\section{あ中}あ\\textbf{中a}\\textsf{中a}\\texttt{中a}$a$\\textit{a}\n';
  for (const beginning of JAPANESE_CLASSES) {
    const document = `${beginning}\\begin{document}\n${styles}${lines.join('')}\\end{document}\n`;
    const work: WorkFiles = new Map([['/work/main.tex', Buffer.from(document)]]);
    const engine = start(loaded, ['-fmt=lualatex', 'main.tex'], work);
    if (engine.call('_start') !== 0) {
      throw new Error(engine.terminal.slice(-2000));
    }
    for (const [path, { file }] of engine.files.outputs) {
      if (/^\/texmf\/luatex-cache\/luatexja\/.*\.luc$/.test(path)) {
        const target = join(directory, path);
        mkdirSync(dirname(target), { recursive: true });
        writeFileSync(target, file.view());
        loaded.tree.add(path, file.view().slice());
      }
    }
  }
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
    '/texmf/web2c/lualatex.fmt',
    gunzipSync(readFileSync(join(site, 'luahbtex-lualatex.fmt.gz'))),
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
    const engine = start(loaded, ['-fmt=lualatex', basename(main)], work, {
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
      if (!path.startsWith('/work/')) {
        // What luaotfload has read from fonts.
        loaded.tree.add(path, bytes);
        continue;
      }
      writeFileSync(join(output, basename(path)), bytes);
      if (process.env.KEEP_LOGS && path.endsWith('.log')) {
        writeFileSync(join(output, `${pass}.log`), bytes);
      }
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
    makeFormat(site, 'lualatex');
  } else if (command === 'cache' && site && main) {
    compileCache(site, main);
  } else if (command === 'japanese' && site && main) {
    addJapaneseCache(site, main);
  } else if (command === 'compile' && site && main && output) {
    compile(site, main, output);
  } else {
    console.error('usage: run.ts format SITE | (cache | japanese) SITE FONT_CACHE | compile SITE MAIN.tex OUTPUT_DIRECTORY');
    process.exit(2);
  }
}
