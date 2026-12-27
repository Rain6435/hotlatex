import { unzipSync } from 'fflate';
import type { VirtualAsset } from '../types/protocol.ts';

/** LaTeX project of the user, with paths relative to its main file's folder. */
export interface Project {
  rootPath: string;
  source: string;
  assets: VirtualAsset[];
}

/** Makes a project from opened files, which may include `.zip` files such as Overleaf's. */
export function readProject(files: VirtualAsset[]): Project {
  const contents = files.flatMap((file) =>
    /\.zip$/i.test(file.path) ? unzip(file.bytes) : [file],
  );
  const documents = contents
    .filter(({ path }) => /\.(tex|ltx)$/i.test(path))
    .map((file) => ({ ...file, source: new TextDecoder().decode(file.bytes) }));
  const mains = documents.filter(({ source }) =>
    /^[^%\n]*\\document(class|style)\b/m.test(source),
  );
  // Overleaf and arXiv projects usually have one of these; otherwise the outermost file counts.
  const main = (mains.length > 0 ? mains : documents).sort(
    (a, b) =>
      depth(a.path) - depth(b.path) ||
      Number(!isMainName(a.path)) - Number(!isMainName(b.path)) ||
      a.path.localeCompare(b.path),
  )[0];
  if (!main) {
    throw new Error('there is no .tex file among these files');
  }
  // TeX resolves the paths in the source from the folder of the main file.
  const folder = main.path.slice(0, main.path.lastIndexOf('/') + 1);
  return {
    rootPath: main.path.slice(folder.length),
    source: main.source.replace(/^\uFEFF/, '').replace(/\r\n?/g, '\n'),
    assets: contents
      .filter(({ path }) => path !== main.path && path.startsWith(folder))
      .map(({ path, bytes }) => ({ path: path.slice(folder.length), bytes })),
  };
}

function unzip(bytes: Uint8Array): VirtualAsset[] {
  return Object.entries(unzipSync(bytes))
    .filter(([path]) => !path.endsWith('/') && !/(^|\/)(__MACOSX|\.)/.test(path))
    .map(([path, content]) => ({ path, bytes: content }));
}

function depth(path: string): number {
  return path.split('/').length;
}

function isMainName(path: string): boolean {
  return /(^|\/)(main|ms|paper|thesis)\.tex$/i.test(path);
}
