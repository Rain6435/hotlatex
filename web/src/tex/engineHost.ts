import type { TexTree } from './texTree.ts';

/** Directory of the project files, which is also the engines' working directory. */
export const WORK = '/work';

/**
 * File that an engine is writing. A prefix of it is an earlier state: a program that changes what a
 * saved state needs goes on with a copy of the file.
 */
export class OutputFile {
  #bytes = new Uint8Array(4096);
  length = 0;
  /** Length in the last saved state. */
  savedLength = 0;

  static of(contents: Uint8Array): OutputFile {
    const file = new OutputFile();
    file.write(0, contents);
    return file;
  }

  write(position: number, data: Uint8Array): void {
    const length = Math.max(this.length, position + data.length);
    if (length > this.#bytes.length) {
      const grown = new Uint8Array(Math.max(length, this.#bytes.length * 2));
      grown.set(this.#bytes.subarray(0, this.length));
      this.#bytes = grown;
    }
    this.#bytes.fill(0, this.length, Math.max(this.length, position));
    this.#bytes.set(data, position);
    this.length = length;
  }

  view(): Uint8Array {
    return this.#bytes.subarray(0, this.length);
  }
}

/** Project files, and what earlier engine runs wrote. */
export type WorkFiles = Map<string, Uint8Array>;

/** File that a run read, and how far. */
export interface ReadRecord {
  /** Contents at that time, or `null` if the file did not exist. */
  contents: Uint8Array | null;
  /** Bytes that the engine has taken in. */
  end: number;
  /** Whether the file was closed again, in which case all of it counts as read. */
  closed: boolean;
}

interface Descriptor {
  path: string;
  position: number;
  /** Set for files that this run wrote. */
  output: OutputFile | null;
  writable: boolean;
  /** Set for files of the TeX tree. */
  contents: Uint8Array | null;
}

/** State of an engine outside its memory. */
export interface FileState {
  descriptors: Map<number, Descriptor>;
  outputs: Map<string, OutputEntry>;
  reads: Map<string, ReadRecord>;
}

interface OutputEntry {
  file: OutputFile;
  length: number;
  /** Whether a command of the document wrote it. Each run makes such files again. */
  isByCommand: boolean;
}

/** Answers the commands of a document; see `hlx-shell`. */
export interface CommandRunner {
  run_command(
    command: string,
    read: (path: string) => Uint8Array | null,
    write: (path: string, contents: Uint8Array) => void,
    remove: (path: string) => void,
    request: (result: string, job: string) => void,
  ): number | undefined;
}

export interface EngineHooks {
  safePoint?(events: number): void;
  tick?(): void;
  /** Without it, all commands fail. */
  commands?: CommandRunner;
}

/** Thrown through an engine to end its run. */
export class EngineExit extends Error {
  readonly status: number;

  constructor(status: number) {
    super(`engine exited with status ${status}`);
    this.status = status;
  }
}

const ENOENT = 44;
const EBADF = 8;
const EPERM = 63;
const ENOSYS = 52;

/** Kinds of files for programs that ask for them. */
const CHARACTER_DEVICE = 2;
const DIRECTORY = 3;
const REGULAR_FILE = 4;
/** Flags of `path_open`: to create a file, or to empty it. */
const WRITES = 1 | 8;

/** Empty file by which LaTeX packages tell Unix from Windows. */
const NO_FILE = '/dev/null';
/** Status of a shell that does not find a program, as `system` returns it. */
const NOT_FOUND = 127 << 8;

/** Runs one instance of an engine and gives it files. */
export class EngineHost {
  readonly instance: WebAssembly.Instance;
  readonly memory: WebAssembly.Memory;
  /**
   * Project files that the engine reads; replaced contents show up in open files too. Files that
   * earlier runs wrote elsewhere, which are caches, take the place of those in the tree.
   */
  readonly work: WorkFiles;
  files: FileState = { descriptors: new Map(), outputs: new Map(), reads: new Map() };
  terminal = '';
  /** Jobs for Pygments, by the files for their results. */
  readonly requests = new Map<string, string>();
  #time = 0n;
  readonly #tree: TexTree;
  readonly #decoder = new TextDecoder();

  constructor(
    module: WebAssembly.Module,
    args: string[],
    tree: TexTree,
    work: WorkFiles,
    hooks: EngineHooks = {},
    variables: string[] = [],
  ) {
    this.#tree = tree;
    this.work = work;
    // Programs take the first value of a variable.
    const environment = [...variables, 'TEXMFCNF=/texmf/web2c'];
    const imports: Record<string, Record<string, unknown>> = {
      hlx: {
        open: (path: number, write: number, append: number) =>
          this.#open(this.#string(path), write !== 0, append !== 0),
        stat: (path: number, size: number) => this.#stat(this.#string(path), size),
        fstat: (fd: number) => {
          const file = this.files.descriptors.get(fd);
          return file ? this.#contents(file).length : fd < 3 ? 0 : -1;
        },
        unlink: (path: number) => {
          const name = resolvePath(this.#string(path));
          // The project's own files stay.
          return this.files.outputs.delete(name) ? 0 : -EPERM;
        },
        watched: (fd: number) =>
          isSource(this.files.descriptors.get(fd)?.path ?? '') ? 1 : 0,
        position: (fd: number, position: number) => {
          const path = this.files.descriptors.get(fd)?.path;
          const record = path === undefined ? undefined : this.files.reads.get(path);
          if (record && !record.closed) {
            record.end = position;
          }
        },
        safe_point: (events: number) => hooks.safePoint?.(events),
        tick: () => hooks.tick?.(),
      },
      wasi_snapshot_preview1: {
        args_sizes_get: (count: number, size: number) => this.#stringSizes(args, count, size),
        args_get: (list: number, buffer: number) => this.#strings(args, list, buffer),
        environ_sizes_get: (count: number, size: number) =>
          this.#stringSizes(environment, count, size),
        environ_get: (list: number, buffer: number) => this.#strings(environment, list, buffer),
        clock_time_get: (_clock: number, _precision: bigint, out: number) => {
          // Biber waits until the time has changed, to get unique names.
          // The engines know no time zones, and print this as the local time.
          const local = Date.now() - new Date().getTimezoneOffset() * 60_000;
          const now = BigInt(local) * 1_000_000n;
          this.#time = now > this.#time ? now : this.#time + 1000n;
          this.#view().setBigUint64(out, this.#time, true);
          return 0;
        },
        fd_read: (fd: number, list: number, count: number, out: number) =>
          this.#read(fd, list, count, out),
        fd_write: (fd: number, list: number, count: number, out: number) =>
          this.#write(fd, list, count, out),
        fd_seek: (fd: number, offset: bigint, whence: number, out: number) =>
          this.#seek(fd, Number(offset), whence, out),
        fd_close: (fd: number) => this.#close(fd),
        proc_exit: (status: number) => {
          throw new EngineExit(status);
        },
        ...this.#folderFunctions(),
      },
      env: {
        emscripten_notify_memory_growth: () => undefined,
        ...(hooks.commands && {
          _emscripten_system: (command: number) =>
            // Without a command, the question is whether there is a shell.
            command === 0 ? 1 : this.#runCommand(hooks.commands!, this.#string(command)),
        }),
      },
    };
    // Pipes, sockets and programs, which TeX only uses if asked to.
    for (const { module: namespace, name, kind } of WebAssembly.Module.imports(module)) {
      if (kind === 'function') {
        // Only the functions of Emscripten return negative numbers for errors.
        const error = namespace === 'wasi_snapshot_preview1' ? ENOSYS : -ENOSYS;
        (imports[namespace] ??= {})[name] ??= () => error;
      }
    }
    this.instance = new WebAssembly.Instance(module, imports as WebAssembly.Imports);
    this.memory = this.instance.exports.memory as WebAssembly.Memory;
  }

  /** Calls an export, and returns the exit status if the engine ended. */
  call(name: string, ...args: number[]): number | undefined {
    try {
      return (this.instance.exports[name] as (...args: number[]) => number | undefined)(...args);
    } catch (error) {
      if (error instanceof EngineExit) {
        return error.status;
      }
      throw error;
    }
  }

  /** Returns a copy of the file state that later writes do not change. */
  saveFiles(): FileState {
    const { descriptors, outputs, reads } = this.files;
    for (const { file } of outputs.values()) {
      file.savedLength = file.length;
    }
    for (const { output } of descriptors.values()) {
      if (output) {
        output.savedLength = output.length;
      }
    }
    return {
      descriptors: new Map([...descriptors].map(([fd, file]) => [fd, { ...file }])),
      outputs: new Map(
        [...outputs].map(([path, entry]) => [path, { ...entry, length: entry.file.length }]),
      ),
      reads: new Map([...reads].map(([path, record]) => [path, { ...record }])),
    };
  }

  /** Goes back to a saved state. States that were saved after it become invalid. */
  restoreFiles(state: FileState): void {
    for (const { file, length } of state.outputs.values()) {
      file.length = length;
    }
    this.files = state;
    this.files = this.saveFiles();
    for (const result of this.requests.keys()) {
      if (!state.reads.has(`${WORK}/${result}`)) {
        this.requests.delete(result);
      }
    }
  }

  output(path: string): Uint8Array {
    return this.files.outputs.get(path)?.file.view() ?? new Uint8Array();
  }

  #open(name: string, write: boolean, append: boolean): number {
    const path = resolvePath(name);
    let output: OutputFile | null = null;
    let contents: Uint8Array | null = null;
    if (write) {
      const existing = append ? this.files.outputs.get(path)?.file : undefined;
      if (existing) {
        output = existing;
      } else {
        const isProject = path.startsWith(`${WORK}/`);
        const kept = append && (!isProject || this.#noteRead(path)) ? this.work.get(path) : null;
        output = OutputFile.of(kept ?? new Uint8Array());
      }
      this.files.outputs.set(path, { file: output, length: output.length, isByCommand: false });
    } else {
      output = this.files.outputs.get(path)?.file ?? null;
      if (output) {
        // Written earlier in this run.
      } else if (path.startsWith(`${WORK}/`)) {
        if (!this.#noteRead(path)) {
          return -ENOENT;
        }
      } else {
        contents =
          path === NO_FILE ? new Uint8Array() : (this.work.get(path) ?? this.#tree.read(path));
        if (!contents) {
          return -ENOENT;
        }
      }
    }
    let fd = 3;
    while (this.files.descriptors.has(fd)) {
      fd += 1;
    }
    const position = write ? (output?.length ?? 0) : 0;
    this.files.descriptors.set(fd, { path, position, output, writable: write, contents });
    return fd;
  }

  #noteRead(path: string): boolean {
    const contents = this.work.get(path) ?? null;
    if (!this.files.reads.has(path)) {
      this.files.reads.set(path, { contents, end: contents?.length ?? 0, closed: false });
    }
    return contents !== null;
  }

  #stat(name: string, size: number): number {
    const path = resolvePath(name);
    let kind = 0;
    let length = 1;
    const output = this.files.outputs.get(path);
    if (path === WORK) {
      kind = 2;
    } else if (output) {
      kind = 1;
      length = output.file.length;
    } else if (path.startsWith(`${WORK}/`)) {
      if (this.#noteRead(path)) {
        kind = 1;
        length = this.work.get(path)!.length;
      }
    } else {
      const found = this.work.has(path) || path === NO_FILE ? 'file' : this.#tree.stat(path);
      kind = found === 'file' ? 1 : found === 'directory' ? 2 : 0;
    }
    this.#view().setInt32(size, length, true);
    return kind;
  }

  #contents(file: Descriptor): Uint8Array {
    if (file.contents) {
      return file.contents;
    }
    return file.output?.view() ?? this.work.get(file.path) ?? new Uint8Array();
  }

  #read(fd: number, list: number, count: number, out: number): number {
    const file = this.files.descriptors.get(fd);
    if (!file && fd !== 0) {
      return EBADF;
    }
    const view = this.#view();
    let total = 0;
    if (file) {
      const contents = this.#contents(file);
      for (let i = 0; i < count; i += 1) {
        const address = view.getUint32(list + i * 8, true);
        const wanted = view.getUint32(list + i * 8 + 4, true);
        const part = contents.subarray(file.position, file.position + wanted);
        new Uint8Array(this.memory.buffer, address, part.length).set(part);
        file.position += part.length;
        total += part.length;
        if (part.length < wanted) {
          break;
        }
      }
    }
    view.setUint32(out, total, true);
    return 0;
  }

  #write(fd: number, list: number, count: number, out: number): number {
    const file = this.files.descriptors.get(fd);
    if (!file && fd > 2) {
      return EBADF;
    }
    const view = this.#view();
    let total = 0;
    for (let i = 0; i < count; i += 1) {
      const address = view.getUint32(list + i * 8, true);
      const length = view.getUint32(list + i * 8 + 4, true);
      const part = new Uint8Array(this.memory.buffer, address, length);
      if (file?.output && file.writable) {
        this.#keepSavedContents(file.output, file.position);
        file.output.write(file.position, part);
        file.position += length;
      } else if (this.terminal.length < 100_000) {
        this.terminal += this.#decoder.decode(part);
      }
      total += length;
    }
    view.setUint32(out, total, true);
    return 0;
  }

  /** Replaces `output` by a copy if a write at `position` would change what a saved state needs. */
  #keepSavedContents(output: OutputFile, position: number): void {
    if (position >= output.savedLength) {
      return;
    }
    const copy = OutputFile.of(output.view());
    for (const file of this.files.descriptors.values()) {
      if (file.output === output) {
        file.output = copy;
      }
    }
    for (const entry of this.files.outputs.values()) {
      if (entry.file === output) {
        entry.file = copy;
      }
    }
  }

  #seek(fd: number, offset: number, whence: number, out: number): number {
    const file = this.files.descriptors.get(fd);
    if (!file) {
      return fd < 3 ? 29 : EBADF;
    }
    const base = [0, file.position, this.#contents(file).length][whence] ?? 0;
    file.position = Math.max(0, base + offset);
    this.#view().setBigUint64(out, BigInt(file.position), true);
    return 0;
  }

  #close(fd: number): number {
    const file = this.files.descriptors.get(fd);
    const record = file && this.files.reads.get(file.path);
    if (record?.contents) {
      record.end = record.contents.length;
      record.closed = true;
    }
    return this.files.descriptors.delete(fd) || fd < 3 ? 0 : EBADF;
  }

  /** Carries out a command of the document. No other program starts. */
  #runCommand(runner: CommandRunner, command: string): number {
    const status = runner.run_command(
      command,
      (name) => {
        const path = resolvePath(name);
        const output = this.files.outputs.get(path);
        if (output) {
          return output.file.view().slice();
        }
        if (!path.startsWith(`${WORK}/`)) {
          return this.#tree.read(path);
        }
        if (!this.#noteRead(path)) {
          return null;
        }
        const contents = this.work.get(path)!;
        const record = this.files.reads.get(path)!;
        record.end = contents.length;
        record.closed = true;
        return contents;
      },
      (name, contents) => {
        const file = OutputFile.of(contents);
        const entry = { file, length: file.length, isByCommand: true };
        this.files.outputs.set(resolvePath(name), entry);
      },
      (name) => {
        this.files.outputs.delete(resolvePath(name));
      },
      (result, job) => {
        this.requests.set(result, job);
      },
    );
    return status === undefined ? NOT_FOUND : status << 8;
  }

  // --- Programs that open files by folder, as Python does ------------------------------------------

  /** Opens the root directory, and puts a file with `input` in place of the standard input. */
  openRoot(input: Uint8Array): void {
    const file = { position: 0, output: null, writable: false };
    this.files.descriptors.set(0, { ...file, path: '/dev/stdin', contents: input });
    this.files.descriptors.set(3, { ...file, path: '/', contents: new Uint8Array() });
  }

  #folderFunctions(): Record<string, (...args: number[]) => number> {
    const kind = (fd: number): number | null => {
      const file = this.files.descriptors.get(fd);
      if (!file) {
        return fd < 3 ? CHARACTER_DEVICE : null;
      }
      return file.path === '/' ? DIRECTORY : REGULAR_FILE;
    };
    const pathAt = (folder: number, name: number, length: number): string | null => {
      const bytes = new Uint8Array(this.memory.buffer, name, length);
      return kind(folder) === DIRECTORY ? resolvePath(`/${this.#decoder.decode(bytes)}`) : null;
    };
    const describe = (out: number, type: number, size: number): number => {
      new Uint8Array(this.memory.buffer, out, 64).fill(0);
      const view = this.#view();
      view.setUint8(out + 16, type);
      // One name.
      view.setUint8(out + 24, 1);
      view.setUint32(out + 32, size, true);
      return 0;
    };
    return {
      fd_prestat_get: (fd, out) => {
        if (kind(fd) !== DIRECTORY) {
          return EBADF;
        }
        // A folder, and the length of its name.
        this.#view().setUint32(out!, 0, true);
        this.#view().setUint32(out! + 4, 1, true);
        return 0;
      },
      fd_prestat_dir_name: (fd, name) => {
        if (kind(fd) !== DIRECTORY) {
          return EBADF;
        }
        this.#view().setUint8(name!, '/'.charCodeAt(0));
        return 0;
      },
      path_open: (folder, _follow, name, length, flags, _rights, _inherited, mode, out) => {
        const path = pathAt(folder!, name!, length!);
        if (path === null) {
          return EBADF;
        }
        const fd = this.#open(path, (flags! & WRITES) !== 0, (mode! & 1) !== 0);
        if (fd < 0) {
          return -fd;
        }
        this.#view().setUint32(out!, fd, true);
        return 0;
      },
      path_filestat_get: (folder, _follow, name, length, out) => {
        const path = pathAt(folder!, name!, length!);
        if (path === null) {
          return EBADF;
        }
        if (path === '/') {
          return describe(out!, DIRECTORY, 0);
        }
        // The size goes where the description overwrites it.
        const found = this.#stat(path, out!);
        const size = this.work.get(path)?.length ?? this.#view().getInt32(out!, true);
        if (found === 0) {
          return ENOENT;
        }
        return describe(out!, found === 1 ? REGULAR_FILE : DIRECTORY, size);
      },
      fd_filestat_get: (fd, out) => {
        const type = kind(fd!);
        if (type === null) {
          return EBADF;
        }
        const file = this.files.descriptors.get(fd!);
        return describe(out!, type, file ? this.#contents(file).length : 0);
      },
      fd_fdstat_get: (fd, out) => {
        const type = kind(fd!);
        if (type === null) {
          return EBADF;
        }
        // All rights, for the file and for those in it.
        new Uint8Array(this.memory.buffer, out, 24).fill(0xff, 8).fill(0, 0, 8);
        this.#view().setUint8(out!, type);
        return 0;
      },
      fd_tell: (fd, out) => {
        const file = this.files.descriptors.get(fd!);
        if (!file) {
          return EBADF;
        }
        this.#view().setBigUint64(out!, BigInt(file.position), true);
        return 0;
      },
      // The same bytes every time, so that equal input leads to equal output.
      random_get: (address, length) => {
        const bytes = new Uint8Array(this.memory.buffer, address, length);
        bytes.forEach((_, index) => (bytes[index] = index));
        return 0;
      },
    };
  }

  #view(): DataView {
    return new DataView(this.memory.buffer);
  }

  #string(address: number): string {
    const bytes = new Uint8Array(this.memory.buffer);
    return this.#decoder.decode(bytes.subarray(address, bytes.indexOf(0, address)));
  }

  #stringSizes(strings: string[], count: number, size: number): number {
    const encoder = new TextEncoder();
    this.#view().setUint32(count, strings.length, true);
    const total = strings.reduce((sum, text) => sum + encoder.encode(text).length + 1, 0);
    this.#view().setUint32(size, total, true);
    return 0;
  }

  #strings(strings: string[], list: number, buffer: number): number {
    const encoder = new TextEncoder();
    for (const [i, text] of strings.entries()) {
      const bytes = encoder.encode(`${text}\0`);
      this.#view().setUint32(list + i * 4, buffer, true);
      new Uint8Array(this.memory.buffer, buffer, bytes.length).set(bytes);
      buffer += bytes.length;
    }
    return 0;
  }
}

/** Whether the project file `path` holds TeX source by its name. */
export function isSource(path: string): boolean {
  return path.startsWith(`${WORK}/`) && /\.(tex|ltx)$/.test(path);
}

/** Makes a path absolute and removes `.`, `..` and repeated slashes. */
export function resolvePath(name: string): string {
  const parts: string[] = [];
  for (const part of (name.startsWith('/') ? name : `${WORK}/${name}`).split('/')) {
    if (part === '..') {
      parts.pop();
    } else if (part !== '' && part !== '.') {
      parts.push(part);
    }
  }
  return `/${parts.join('/')}`;
}
