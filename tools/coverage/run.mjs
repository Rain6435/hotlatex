/**
 * Typesets every document below DOCUMENTS with both engines of a built web app, and writes the
 * exported PDFs and `results.json` to OUTPUT.
 *
 * Usage: node run.mjs SITE DOCUMENTS OUTPUT [PATTERN]
 */
import { mkdirSync, readFileSync, readdirSync, writeFileSync } from 'node:fs';
import { readFile } from 'node:fs/promises';
import { createServer } from 'node:http';
import { createRequire } from 'node:module';
import { dirname, extname, join, normalize, relative } from 'node:path';

const ENGINES = ['builtin', 'xetex'];
const PAGES_AT_ONCE = 3;
const TYPES = { '.js': 'text/javascript', '.wasm': 'application/wasm', '.json': 'application/json' };

const [site, documents, output, pattern = ''] = process.argv.slice(2);
if (!output) {
  console.error('usage: node run.mjs SITE DOCUMENTS OUTPUT [PATTERN]');
  process.exit(2);
}
const { chromium } = loadPlaywright();

const paths = readdirSync(documents, { recursive: true, withFileTypes: true })
  .filter((entry) => entry.isFile() && entry.name.endsWith('.tex'))
  .map((entry) => relative(documents, join(entry.parentPath, entry.name)))
  .filter((path) => new RegExp(pattern).test(path))
  .sort();
const worker = readdirSync(join(site, 'assets')).find((name) => /^hlx\.worker.*\.js$/.test(name));
const server = await serve(site);
const browser = await chromium.launch();
const jobs = paths.flatMap((path) => ENGINES.map((engine) => ({ path, engine })));
const results = [];

await Promise.all(
  Array.from({ length: PAGES_AT_ONCE }, async () => {
    const page = await browser.newPage();
    await page.goto(`http://127.0.0.1:${server.address().port}/blank`);
    for (let job = jobs.shift(); job; job = jobs.shift()) {
      results.push(await typeset(page, job));
    }
  }),
);
await browser.close();
server.close();

results.sort((a, b) => (`${a.document} ${a.engine}` < `${b.document} ${b.engine}` ? -1 : 1));
mkdirSync(output, { recursive: true });
writeFileSync(join(output, 'results.json'), `${JSON.stringify(results, null, 1)}\n`);
console.log(`${paths.length} documents, ${results.filter((r) => r.error).length} runs without a PDF`);

async function typeset(page, { path, engine }) {
  const source = readFileSync(join(documents, path), 'utf8');
  const { pdf, ...result } = await page.evaluate(typesetInPage, { worker, source, engine });
  if (pdf) {
    const target = join(output, engine, path.replace(/\.tex$/, '.pdf'));
    mkdirSync(dirname(target), { recursive: true });
    writeFileSync(target, Buffer.from(pdf, 'base64'));
  }
  return { document: path, engine, ...result };
}

/** Runs in the browser. */
async function typesetInPage({ worker, source, engine }) {
  const host = new Worker(`/assets/${worker}`, { type: 'module' });
  const waiting = new Map();
  let lastId = 0;
  host.onmessage = ({ data }) => waiting.get(data.id)?.(data);
  const call = (request) =>
    new Promise((resolve, reject) => {
      const id = (lastId += 1);
      const timer = setTimeout(() => reject(new Error(`timeout in ${request.type}`)), 60_000);
      waiting.set(id, (reply) => {
        clearTimeout(timer);
        if (reply.ok) resolve(reply.data);
        else reject(new Error(reply.error.message));
      });
      host.postMessage({ ...request, id });
    });
  try {
    await call({ type: 'init' });
    // Some documents read a second file.
    const assets = [{ path: 'part.tex', bytes: new TextEncoder().encode('Included text.\n') }];
    const opened = await call({ type: 'openRoot', rootPath: 'doc.tex', source, engine, assets });
    let state = opened;
    for (let i = 0; !state.converged && i < 60; i += 1) {
      state = await call({ type: 'driveBackground', dpi: 72 });
    }
    const exported = await call({ type: 'exportPdf', profile: 'standard' });
    let binary = '';
    for (const byte of exported.pdfBytes) binary += String.fromCharCode(byte);
    return {
      pages: state.pageCount || opened.pageCount,
      converged: state.converged,
      openMs: Math.round(opened.latencyMs),
      diagnostics: state.diagnostics.map(({ severity, code, message }) => ({ severity, code, message })),
      pdf: btoa(binary),
    };
  } catch (err) {
    return { error: err.message };
  } finally {
    host.terminate();
  }
}

function serve(root) {
  const handle = async (request, response) => {
    const path = normalize(new URL(request.url, 'http://localhost').pathname);
    if (path === '/blank') {
      response.setHeader('content-type', 'text/html');
      response.end('<!doctype html>');
      return;
    }
    try {
      const body = await readFile(join(root, path));
      response.setHeader('content-type', TYPES[extname(path)] ?? 'application/octet-stream');
      response.end(body);
    } catch {
      response.statusCode = 404;
      response.end();
    }
  };
  return new Promise((resolve) => {
    const server = createServer(handle).listen(0, '127.0.0.1', () => resolve(server));
  });
}

/** Playwright is not a dependency of the web app. `PLAYWRIGHT` can name the folder that has it. */
function loadPlaywright() {
  return createRequire(join(process.env.PLAYWRIGHT ?? process.cwd(), 'package.json'))('playwright');
}
