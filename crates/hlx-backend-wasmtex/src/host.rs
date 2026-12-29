//! What the engines may do outside their memory: the host side of `tools/xetex-wasm/src/host.c`.
//!
//! Engines come from the user's TeX files and process untrusted documents, so every address and
//! length that they pass is checked, and an engine that misbehaves gets an error instead of a panic.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use hlx_backend::CancelToken;
use wasmtime::{
    AsContext, AsContextMut, Caller, ExternType, Linker, Memory, Module, ResourceLimiter, Val,
    ValType,
};

use crate::biber::Loaded;
use crate::bundle::{EntryKind, TexTree};
use crate::checkpoint::{self, Pass};
use crate::config::Limits;
use crate::error::WasmTexError;
use crate::project::{SharedProject, WORK, common_prefix, in_project, lock, resolve_path};
use crate::wasi;

// Error numbers of Emscripten, which are negated in results of the `hlx` functions.
const ENOENT: i32 = 44;
const EBADF: i32 = 8;
const EINVAL: i32 = 28;
const ESPIPE: i32 = 70;
const EPERM: i32 = 63;
const ENOSYS: i32 = 52;
const EMFILE: i32 = 33;

/// Module of the functions that all programs share.
pub(crate) const WASI: &str = "wasi_snapshot_preview1";

/// Longest file name that an engine may ask for.
const MAX_NAME: usize = 4096;
/// Longest command that a document may give.
const MAX_COMMAND: usize = 1 << 20;
/// Open files. XeTeX keeps those of its fonts open.
const MAX_DESCRIPTORS: usize = 4096;
/// Parts of one read or write. The C library uses two.
const MAX_PARTS: i32 = 1024;
/// Terminal output that is kept for messages, up to twice as much for a while.
const MAX_TERMINAL: usize = 100_000;
const MAX_TABLE: usize = 1 << 20;
/// Time that an engine gets to reach a safe point after its run was cancelled.
const CANCEL_GRACE: Duration = Duration::from_millis(500);

/// Empty file by which LaTeX packages tell Unix from Windows.
const NO_FILE: &str = "/dev/null";

/// Where LuaLaTeX keeps what it has read from fonts.
const CACHE: &str = "/texmf/luatex-cache/";

/// Folders there from which later runs may read. `luamplib` compares the times of its files, which do
/// not tell here whether a file of the project is newer.
const KEPT_CACHES: [&str; 2] = ["generic/fonts/", "luatexja/"];

/// Bytes that count as output for every file name that a run uses, and for each byte of it. All
/// checkpoints together have up to 32 copies of the names.
const NAME_COST: (usize, usize) = (4096, 32);

/// Files below [`CACHE`] by their paths.
pub(crate) type Cache = Arc<BTreeMap<String, Arc<[u8]>>>;

/// Reason to leave an engine through its host, which unwinds it like an exception.
#[derive(Debug, thiserror::Error)]
pub(crate) enum Signal {
    /// Left at a safe point, where `hlx_resume` continues.
    #[error("paused")]
    Pause,
    /// Cancelled between two safe points. The engine cannot continue.
    #[error("aborted")]
    Abort,
    #[error("exited with status {0}")]
    Exit(i32),
    #[error(transparent)]
    Fault(#[from] WasmTexError),
}

type Result<T, E = wasmtime::Error> = std::result::Result<T, E>;

fn fault(error: impl Into<WasmTexError>) -> wasmtime::Error {
    Signal::Fault(error.into()).into()
}

pub(crate) fn protocol_error(message: impl Into<String>) -> wasmtime::Error {
    fault(WasmTexError::Protocol(message.into()))
}

/// File that a run read, and how far.
#[derive(Debug, Clone)]
pub(crate) struct ReadRecord {
    /// Contents at that time, or `None` if the file did not exist.
    pub(crate) contents: Option<Arc<[u8]>>,
    pub(crate) extent: Extent,
    /// Length of the file, if the run may have used that.
    pub(crate) length: Option<usize>,
}

/// The part of a file that a run depends on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Extent {
    /// Only that it exists. LaTeX opens and closes source files to find that out.
    Existence,
    /// The first bytes, which TeX read line by line.
    Start(usize),
    Whole,
}

impl ReadRecord {
    /// Whether the run would have gone the same way with other contents.
    pub(crate) fn allows(&self, now: Option<&Arc<[u8]>>) -> bool {
        /// Bytes that XeTeX looks at to find out the encoding.
        const SNIFFED: usize = 4;
        let (then, now) = match (&self.contents, now) {
            (Some(then), Some(now)) => (then, now),
            (None, None) => return true,
            _ => return false,
        };
        if Arc::ptr_eq(then, now) {
            return true;
        }
        if self.length.is_some_and(|length| length != now.len()) {
            return false;
        }
        match self.extent {
            Extent::Existence => true,
            Extent::Start(end) => {
                let same = common_prefix(then, now);
                // An edit right behind a line that was read may still have changed that line.
                same > end
                    || (same == end && end > 0 && now.get(end - 1) == Some(&b'\n'))
                    || (end == 0 && same >= SNIFFED.min(then.len()))
            }
            Extent::Whole => then == now,
        }
    }
}

#[derive(Debug, Clone)]
enum Source {
    /// File that the run wrote, as an index into [`HostState::outputs`].
    Output(usize),
    /// Project file. Its new contents show up here after an edit behind the read part.
    Project,
    Tree(Arc<[u8]>),
}

#[derive(Debug, Clone)]
struct Descriptor {
    path: Arc<str>,
    position: usize,
    source: Source,
    writable: bool,
}

/// State of an engine outside its memory.
#[derive(Debug, Clone, Default)]
pub(crate) struct FileState {
    descriptors: BTreeMap<i32, Descriptor>,
    /// Files that were written, as indices into [`HostState::outputs`].
    written: BTreeMap<String, usize>,
    /// Project files that were read, or looked for.
    pub(crate) reads: BTreeMap<String, ReadRecord>,
    /// Those of `written` that a command of the document made. Each run makes them again.
    by_command: BTreeSet<String>,
    /// What the names of all these files count, see [`NAME_COST`].
    name_size: usize,
}

impl FileState {
    /// Open source files of the project, with their positions.
    pub(crate) fn open_sources(&self) -> impl Iterator<Item = (&str, usize)> {
        self.descriptors.values().filter_map(|file| {
            let path = in_project(&file.path).filter(|_| is_source(&file.path))?;
            match self.reads.get(path)?.extent {
                Extent::Start(end) => Some((path, end)),
                _ => None,
            }
        })
    }
}

/// Saved [`FileState`], with the lengths of all outputs.
#[derive(Debug, Clone, Default)]
pub(crate) struct SavedFiles {
    pub(crate) state: FileState,
    lengths: Vec<usize>,
}

/// Decides when a run has to end.
#[derive(Debug)]
pub(crate) struct Watchdog {
    cancel: CancelToken,
    cancelled_at: Option<Instant>,
    /// When TeX last read a line or finished a page.
    progress_at: Instant,
    resumed_at: Instant,
    /// Time of the run before it was resumed.
    spent: Duration,
    stall: Duration,
    pass: Duration,
}

impl Watchdog {
    fn new(limits: &Limits) -> Self {
        let now = Instant::now();
        Self {
            cancel: CancelToken::new(),
            cancelled_at: None,
            progress_at: now,
            resumed_at: now,
            spent: Duration::ZERO,
            stall: limits.stall,
            pass: limits.pass,
        }
    }

    pub(crate) fn resume(&mut self, cancel: &CancelToken) {
        self.cancel = cancel.clone();
        self.cancelled_at = None;
        self.resumed_at = Instant::now();
        self.progress_at = self.resumed_at;
    }

    pub(crate) fn pause(&mut self) {
        self.spent += self.resumed_at.elapsed();
    }

    /// Starts to count anew, because an edit sent the run back.
    pub(crate) fn restart(&mut self) {
        self.spent = Duration::ZERO;
    }

    /// Leaves only the limit for the whole run, for programs that do not report any progress.
    pub(crate) fn expect_no_progress(&mut self) {
        self.stall = Duration::MAX;
    }

    pub(crate) fn progress(&mut self, now: Instant) {
        self.progress_at = now;
    }

    pub(crate) fn is_cancelled(&self) -> bool {
        self.cancel.is_cancelled()
    }

    fn check(&mut self) -> Result<(), Signal> {
        let now = Instant::now();
        if now.duration_since(self.progress_at) > self.stall {
            return Err(WasmTexError::Stalled.into());
        }
        if self.spent + now.duration_since(self.resumed_at) > self.pass {
            let seconds = self.pass.as_secs();
            return Err(WasmTexError::TimeLimit { seconds }.into());
        }
        if self.is_cancelled()
            && now.duration_since(*self.cancelled_at.get_or_insert(now)) > CANCEL_GRACE
        {
            return Err(Signal::Abort);
        }
        Ok(())
    }
}

/// Limits the memory of an engine and remembers whether it wanted more.
#[derive(Debug)]
pub(crate) struct MemoryLimiter {
    limit: usize,
    /// Whether the host grows the memory, which can do without.
    pub(crate) by_host: bool,
    pub(crate) denied: bool,
}

impl ResourceLimiter for MemoryLimiter {
    fn memory_growing(&mut self, _: usize, desired: usize, _: Option<usize>) -> Result<bool> {
        let allowed = desired <= self.limit;
        self.denied |= !allowed && !self.by_host;
        Ok(allowed)
    }

    fn table_growing(&mut self, _: usize, desired: usize, _: Option<usize>) -> Result<bool> {
        Ok(desired <= MAX_TABLE)
    }
}

/// Everything about a running engine that is not in its memory.
pub(crate) struct HostState {
    arguments: Vec<String>,
    pub(crate) environment: Vec<String>,
    /// Seconds since 1970.
    date: u64,
    clock_reads: u64,
    pub(crate) limits: Limits,
    pub(crate) project: SharedProject,
    tree: Arc<TexTree>,
    memory: Option<Memory>,
    pub(crate) files: FileState,
    /// Contents of the files that were written. A prefix of each is its earlier state: a program that
    /// changes what a saved state needs goes on with a copy of the file.
    outputs: Vec<Vec<u8>>,
    /// Lengths of the outputs in the last saved state.
    saved_lengths: Vec<usize>,
    output_size: usize,
    terminal: Vec<u8>,
    pub(crate) limiter: MemoryLimiter,
    pub(crate) watchdog: Watchdog,
    /// Pages and checkpoints of XeTeX.
    pub(crate) pass: Option<Pass>,
    /// What earlier runs wrote below [`CACHE`].
    pub(crate) cache: Cache,
    /// What later runs of Biber start from.
    pub(crate) loaded: Option<Loaded>,
    /// Jobs for Pygments, by the files for their results.
    pub(crate) requests: BTreeMap<String, String>,
}

impl HostState {
    pub(crate) fn new(
        arguments: Vec<String>,
        date: u64,
        limits: Limits,
        project: SharedProject,
        tree: Arc<TexTree>,
        pass: Option<Pass>,
    ) -> Self {
        Self {
            arguments,
            environment: vec!["TEXMFCNF=/texmf/web2c".to_owned()],
            date,
            clock_reads: 0,
            project,
            tree,
            memory: None,
            files: FileState::default(),
            outputs: Vec::new(),
            saved_lengths: Vec::new(),
            output_size: 0,
            terminal: Vec::new(),
            limiter: MemoryLimiter {
                limit: limits.memory,
                by_host: false,
                denied: false,
            },
            watchdog: Watchdog::new(&limits),
            limits,
            pass,
            cache: Cache::default(),
            loaded: None,
            requests: BTreeMap::new(),
        }
    }

    /// Called about every [`crate::runtime::TICK`] while the engine runs.
    pub(crate) fn tick(&mut self) -> Result<()> {
        self.watchdog.check().map_err(Into::into)
    }

    /// The time in nanoseconds, which is always the same for TeX. For other programs, it goes on by
    /// a microsecond with every look, since Biber waits for that to get unique names.
    fn time(&mut self) -> u64 {
        if self.pass.is_none() {
            self.clock_reads += 1;
        }
        let date = self.date.saturating_mul(1_000_000_000);
        date.saturating_add(self.clock_reads * 1000)
    }

    /// Contents of a file that this run wrote.
    pub(crate) fn output(&self, path: &str) -> &[u8] {
        self.files
            .written
            .get(path)
            .and_then(|index| self.outputs.get(*index))
            .map_or(&[], Vec::as_slice)
    }

    /// Project files that this run wrote, without those of commands.
    pub(crate) fn project_outputs(&self) -> impl Iterator<Item = (&str, &[u8])> {
        self.files.written.iter().filter_map(|(path, index)| {
            let path = in_project(path).filter(|_| !self.files.by_command.contains(path))?;
            Some((path, self.outputs.get(*index)?.as_slice()))
        })
    }

    /// Adds what this run wrote below [`CACHE`] to what earlier ones did.
    pub(crate) fn updated_cache(&self) -> Cache {
        let mut cache = self.cache.clone();
        for (path, index) in &self.files.written {
            let is_kept = path
                .strip_prefix(CACHE)
                .is_some_and(|name| KEPT_CACHES.iter().any(|folder| name.starts_with(folder)));
            if is_kept
                && self.tree.stat(path).is_none()
                && let Some(bytes) = self.outputs.get(*index)
                && cache.get(path).is_none_or(|old| **old != **bytes)
            {
                Arc::make_mut(&mut cache).insert(path.clone(), Arc::from(bytes.as_slice()));
            }
        }
        cache
    }

    /// The last thing that the engine said on the terminal.
    pub(crate) fn last_words(&self) -> String {
        let text = String::from_utf8_lossy(&self.terminal);
        let line = text.lines().rev().find(|line| !line.trim().is_empty());
        line.unwrap_or("it gave no reason").trim().to_owned()
    }

    /// Everything that the engine said on the terminal.
    pub(crate) fn terminal(&self) -> &[u8] {
        &self.terminal
    }

    pub(crate) fn save_files(&mut self) -> SavedFiles {
        self.saved_lengths = self.outputs.iter().map(Vec::len).collect();
        SavedFiles {
            state: self.files.clone(),
            lengths: self.saved_lengths.clone(),
        }
    }

    /// Goes back to a saved state. States that were saved after it become invalid.
    pub(crate) fn restore_files(&mut self, saved: &SavedFiles) {
        self.outputs.truncate(saved.lengths.len());
        for (output, length) in self.outputs.iter_mut().zip(&saved.lengths) {
            output.truncate(*length);
        }
        self.requests
            .retain(|name, _| saved.state.reads.contains_key(name));
        let requests: usize = self.requests.values().map(String::len).sum();
        self.output_size = self.outputs.iter().map(Vec::len).sum::<usize>() + requests;
        self.saved_lengths.clone_from(&saved.lengths);
        self.files = saved.state.clone();
    }

    /// Adds `bytes` of output, and fails if that is too much.
    fn charge(&mut self, bytes: usize) -> Result<()> {
        self.output_size = self.output_size.saturating_add(bytes);
        self.check_output()
    }

    /// Adds a file name to those that the run uses.
    fn charge_name(&mut self, name: &str) -> Result<()> {
        let (fixed, for_byte) = NAME_COST;
        self.files.name_size += fixed + for_byte * name.len();
        self.check_output()
    }

    fn check_output(&self) -> Result<()> {
        let limit = self.limits.output;
        if self.output_size.saturating_add(self.files.name_size) > limit {
            return Err(fault(WasmTexError::OutputLimit { limit }));
        }
        Ok(())
    }

    /// Reads a project file for the run and notes that its output depends on it.
    fn note_read(&mut self, path: &str) -> Result<Option<Arc<[u8]>>> {
        let contents = lock(&self.project).read(path).map_err(fault)?;
        if !self.files.reads.contains_key(path) {
            self.charge_name(path)?;
        }
        self.files
            .reads
            .entry(path.to_owned())
            .or_insert_with(|| ReadRecord {
                contents: contents.clone(),
                extent: if is_source(path) {
                    Extent::Existence
                } else {
                    Extent::Whole
                },
                length: None,
            });
        Ok(contents)
    }

    pub(crate) fn open(&mut self, name: &str, write: bool, append: bool) -> Result<i32> {
        let path = resolve_path(name);
        if self.files.descriptors.len() >= MAX_DESCRIPTORS {
            return Ok(-EMFILE);
        }
        let written = self.files.written.get(&path).copied();
        let source = match written {
            Some(index) if !write || append => Source::Output(index),
            _ if write => {
                self.charge_name(&path)?;
                self.files.by_command.remove(&path);
                let kept = match in_project(&path) {
                    _ if !append => None,
                    Some(path) => self.note_read(path)?,
                    None => self.cache.get(&path).cloned(),
                };
                let kept = kept.map(|contents| contents.to_vec()).unwrap_or_default();
                self.charge(kept.len())?;
                self.outputs.push(kept);
                let index = self.outputs.len() - 1;
                self.files.written.insert(path.clone(), index);
                Source::Output(index)
            }
            _ if path == NO_FILE => Source::Tree(Arc::from([])),
            _ => {
                let source = match in_project(&path) {
                    Some(path) => self.note_read(path)?.map(|_| Source::Project),
                    None => match self.cache.get(&path) {
                        Some(bytes) => Some(Source::Tree(Arc::clone(bytes))),
                        None => self.tree.read(&path).map_err(fault)?.map(Source::Tree),
                    },
                };
                match source {
                    Some(source) => source,
                    None => return Ok(-ENOENT),
                }
            }
        };
        let position = match source {
            Source::Output(index) if write => self.outputs.get(index).map_or(0, Vec::len),
            _ => 0,
        };
        let mut fd = 3;
        for (used, _) in self.files.descriptors.range(fd..) {
            if *used != fd {
                break;
            }
            fd += 1;
        }
        self.files.descriptors.insert(
            fd,
            Descriptor {
                path: Arc::from(path),
                position,
                source,
                writable: write,
            },
        );
        Ok(fd)
    }

    /// Returns 0 for no file, 1 for a file and 2 for a directory, and the size of a file.
    pub(crate) fn stat(&mut self, name: &str) -> Result<(i32, usize)> {
        let path = resolve_path(name);
        if path == WORK {
            return Ok((2, 1));
        }
        if self.files.written.contains_key(&path) {
            return Ok((1, self.output(&path).len()));
        }
        if let Some(path) = in_project(&path) {
            let Some(contents) = self.note_read(path)? else {
                return Ok((0, 1));
            };
            // TeX also comes here for every file that it opens, without a look at the size.
            if lock(&self.project).uses_sizes()
                && let Some(record) = self.files.reads.get_mut(path)
            {
                record.length = Some(contents.len());
            }
            return Ok((1, contents.len()));
        }
        if self.cache.contains_key(&path) || path == NO_FILE {
            return Ok((1, 1));
        }
        // Files of the tree have no size here, because that would unpack them.
        Ok(match self.tree.stat(&path) {
            Some(EntryKind::File) => (1, 1),
            Some(EntryKind::Directory) => (2, 1),
            None => (0, 1),
        })
    }

    fn with_contents<T>(&self, file: &Descriptor, read: impl FnOnce(&[u8]) -> T) -> Result<T> {
        Ok(match &file.source {
            Source::Output(index) => read(self.outputs.get(*index).map_or(&[], Vec::as_slice)),
            Source::Tree(contents) => read(contents),
            Source::Project => {
                let path = in_project(&file.path).unwrap_or_default();
                let contents = lock(&self.project).read(path).map_err(fault)?;
                read(contents.as_deref().unwrap_or_default())
            }
        })
    }

    /// Puts a file with `contents` in place of the standard input.
    pub(crate) fn set_input(&mut self, contents: &[u8]) {
        let input = Descriptor {
            path: Arc::from("/dev/stdin"),
            position: 0,
            source: Source::Tree(Arc::from(contents)),
            writable: false,
        };
        self.files.descriptors.insert(0, input);
    }

    /// Path of an open file, and how far it was read or written.
    pub(crate) fn descriptor(&self, fd: i32) -> Option<(&str, usize)> {
        let file = self.files.descriptors.get(&fd)?;
        Some((&file.path, file.position))
    }

    /// Opens the root directory, in which programs with folders look for all files.
    pub(crate) fn open_root(&mut self) {
        let root = Descriptor {
            path: Arc::from("/"),
            position: 0,
            source: Source::Tree(Arc::from([])),
            writable: false,
        };
        self.files.descriptors.insert(3, root);
    }

    pub(crate) fn size(&self, fd: i32) -> Result<Option<usize>> {
        match self.files.descriptors.get(&fd) {
            Some(file) => self.with_contents(file, <[u8]>::len).map(Some),
            None => Ok((0..3).contains(&fd).then_some(0)),
        }
    }

    /// Keeps the end of what the engine says on the terminal.
    pub(crate) fn print(&mut self, data: &[u8]) {
        self.terminal
            .extend_from_slice(&data[data.len().saturating_sub(MAX_TERMINAL)..]);
        if self.terminal.len() > 2 * MAX_TERMINAL {
            self.terminal.drain(..self.terminal.len() - MAX_TERMINAL);
        }
    }

    /// Gives the file `fd` a copy of its contents if a write would change what a saved state needs.
    fn keep_saved_contents(&mut self, fd: i32) -> Result<()> {
        let Some(Descriptor {
            position,
            source: Source::Output(index),
            writable: true,
            ..
        }) = self.files.descriptors.get(&fd)
        else {
            return Ok(());
        };
        let (position, index) = (*position, *index);
        if self
            .saved_lengths
            .get(index)
            .is_none_or(|saved| position >= *saved)
        {
            return Ok(());
        }
        let copy = self.outputs.get(index).cloned().unwrap_or_default();
        self.charge(copy.len())?;
        self.outputs.push(copy);
        let new = self.outputs.len() - 1;
        for file in self.files.descriptors.values_mut() {
            if let Source::Output(used) = &mut file.source
                && *used == index
            {
                *used = new;
            }
        }
        for used in self
            .files
            .written
            .values_mut()
            .filter(|used| **used == index)
        {
            *used = new;
        }
        Ok(())
    }

    fn write(&mut self, fd: i32, data: &[u8]) -> Result<()> {
        if !data.is_empty() {
            self.keep_saved_contents(fd)?;
        }
        let is_output = self
            .files
            .descriptors
            .get(&fd)
            .is_some_and(|file| file.writable && matches!(file.source, Source::Output(_)));
        if is_output {
            self.charge(data.len())?;
        }
        let output = match self.files.descriptors.get_mut(&fd) {
            Some(file) => match file.source {
                Source::Output(index) if file.writable => {
                    self.outputs.get_mut(index).map(|output| (file, output))
                }
                _ => None,
            },
            None => None,
        };
        let Some((file, output)) = output else {
            self.print(data);
            return Ok(());
        };
        let limit = self.limits.output;
        // An engine may seek anywhere, but not make the file larger than its limit by that.
        let end = file.position.saturating_add(data.len());
        if end > limit {
            return Err(fault(WasmTexError::OutputLimit { limit }));
        }
        if end > output.len() {
            output.resize(end, 0);
        }
        if let Some(target) = output.get_mut(file.position..end) {
            target.copy_from_slice(data);
        }
        file.position = end;
        Ok(())
    }
}

pub(crate) fn is_source(path: &str) -> bool {
    path.ends_with(".tex") || path.ends_with(".ltx")
}

pub(crate) fn memory(caller: &mut Caller<'_, HostState>) -> Result<Memory> {
    if let Some(memory) = caller.data().memory {
        return Ok(memory);
    }
    let memory = caller
        .get_export("memory")
        .and_then(wasmtime::Extern::into_memory)
        .ok_or_else(|| protocol_error("it exports no memory"))?;
    caller.data_mut().memory = Some(memory);
    Ok(memory)
}

/// Returns `length` bytes of an engine's memory.
pub(crate) fn slice(memory: &[u8], address: u32, length: u32) -> Result<&[u8]> {
    let start = address as usize;
    memory
        .get(start..start.saturating_add(length as usize))
        .ok_or_else(|| protocol_error("it used an address outside its memory"))
}

pub(crate) fn slice_mut(memory: &mut [u8], address: u32, length: u32) -> Result<&mut [u8]> {
    let start = address as usize;
    memory
        .get_mut(start..start.saturating_add(length as usize))
        .ok_or_else(|| protocol_error("it used an address outside its memory"))
}

/// Reads `count` numbers from an engine's memory.
pub(crate) fn read_numbers(memory: &[u8], address: u32, count: usize) -> Result<Vec<u32>> {
    let length = u32::try_from(count * 4).map_err(|_| protocol_error("a list is too long"))?;
    let bytes = slice(memory, address, length)?;
    let (numbers, _) = bytes.as_chunks::<4>();
    Ok(numbers.iter().copied().map(u32::from_le_bytes).collect())
}

pub(crate) fn write(caller: &mut Caller<'_, HostState>, address: i32, bytes: &[u8]) -> Result<()> {
    let memory = memory(caller)?;
    let length = u32::try_from(bytes.len()).map_err(|_| protocol_error("a result is too long"))?;
    slice_mut(memory.data_mut(caller), address.cast_unsigned(), length)?.copy_from_slice(bytes);
    Ok(())
}

fn string(caller: &mut Caller<'_, HostState>, address: i32) -> Result<String> {
    string_up_to(caller, address, MAX_NAME)
}

fn string_up_to(caller: &mut Caller<'_, HostState>, address: i32, limit: usize) -> Result<String> {
    let memory = memory(caller)?;
    let bytes = memory
        .data(&*caller)
        .get(address.cast_unsigned() as usize..)
        .ok_or_else(|| protocol_error("it used an address outside its memory"))?;
    let end = bytes
        .iter()
        .take(limit)
        .position(|byte| *byte == 0)
        .ok_or_else(|| protocol_error("a file name or a command is too long"))?;
    Ok(String::from_utf8_lossy(&bytes[..end]).into_owned())
}

/// Reads the (address, length) pairs of a read or write.
fn parts(caller: &mut Caller<'_, HostState>, list: i32, count: i32) -> Result<Vec<(u32, u32)>> {
    if !(0..=MAX_PARTS).contains(&count) {
        return Err(protocol_error("it moves data in too many parts"));
    }
    let memory = memory(caller)?;
    let numbers = read_numbers(
        memory.data(&*caller),
        list.cast_unsigned(),
        count.unsigned_abs() as usize * 2,
    )?;
    let (pairs, _) = numbers.as_chunks::<2>();
    Ok(pairs
        .iter()
        .map(|[start, length]| (*start, *length))
        .collect())
}

fn fd_read(
    mut caller: Caller<'_, HostState>,
    fd: i32,
    list: i32,
    count: i32,
    out: i32,
) -> Result<i32> {
    let mut total = 0u32;
    if let Some(mut file) = caller.data().files.descriptors.get(&fd).cloned() {
        // The contents are borrowed from the host, so they are taken out before they are copied.
        let contents: Arc<[u8]>;
        let output;
        let whole: &[u8] = match &file.source {
            Source::Tree(tree) => tree,
            Source::Project => {
                let path = in_project(&file.path).unwrap_or_default();
                let read = lock(&caller.data().project).read(path).map_err(fault)?;
                contents = read.unwrap_or_else(|| Arc::from([]));
                &contents
            }
            Source::Output(index) => {
                let parts = parts(&mut caller, list, count)?;
                let wanted: usize = parts.iter().map(|(_, length)| *length as usize).sum();
                let written = caller.data().outputs.get(*index);
                let rest = written.and_then(|bytes| bytes.get(file.position..));
                let rest = rest.unwrap_or_default();
                output = rest[..rest.len().min(wanted)].to_vec();
                &output
            }
        };
        let start = match file.source {
            Source::Output(_) => 0,
            _ => file.position,
        };
        let mut rest = whole.get(start..).unwrap_or_default();
        for (address, wanted) in parts(&mut caller, list, count)? {
            let (part, behind) = rest.split_at(rest.len().min(wanted as usize));
            write(&mut caller, address.cast_signed(), part)?;
            rest = behind;
            file.position += part.len();
            total += u32::try_from(part.len()).unwrap_or(u32::MAX);
            if part.len() < wanted as usize {
                break;
            }
        }
        let position = file.position;
        if let Some(file) = caller.data_mut().files.descriptors.get_mut(&fd) {
            file.position = position;
        }
    } else if fd != 0 {
        return Ok(EBADF);
    }
    write(&mut caller, out, &total.to_le_bytes())?;
    Ok(0)
}

fn fd_write(
    mut caller: Caller<'_, HostState>,
    fd: i32,
    list: i32,
    count: i32,
    out: i32,
) -> Result<i32> {
    if fd > 2 && !caller.data().files.descriptors.contains_key(&fd) {
        return Ok(EBADF);
    }
    let mut total = 0u32;
    let memory = memory(&mut caller)?;
    for (address, length) in parts(&mut caller, list, count)? {
        let (bytes, state) = memory.data_and_store_mut(&mut caller);
        state.write(fd, slice(bytes, address, length)?)?;
        total = total.saturating_add(length);
    }
    write(&mut caller, out, &total.to_le_bytes())?;
    Ok(0)
}

fn fd_seek(
    mut caller: Caller<'_, HostState>,
    fd: i32,
    offset: i64,
    whence: i32,
    out: i32,
) -> Result<i32> {
    let state = caller.data();
    let Some(file) = state.files.descriptors.get(&fd) else {
        return Ok(if (0..3).contains(&fd) { ESPIPE } else { EBADF });
    };
    let base = match whence {
        0 => 0,
        1 => file.position,
        2 => state.with_contents(file, <[u8]>::len)?,
        _ => return Ok(EINVAL),
    };
    let position = i64::try_from(base)
        .unwrap_or(i64::MAX)
        .saturating_add(offset)
        .max(0);
    if let Some(file) = caller.data_mut().files.descriptors.get_mut(&fd) {
        file.position = usize::try_from(position).unwrap_or(usize::MAX);
    }
    write(&mut caller, out, &position.to_le_bytes())?;
    Ok(0)
}

fn fd_close(mut caller: Caller<'_, HostState>, fd: i32) -> i32 {
    let files = &mut caller.data_mut().files;
    match files.descriptors.remove(&fd) {
        Some(file) => {
            // At position 0, the file was only opened, which does not depend on its contents.
            if matches!(file.source, Source::Project)
                && file.position > 0
                && let Some(record) =
                    in_project(&file.path).and_then(|path| files.reads.get_mut(path))
            {
                record.extent = Extent::Whole;
            }
            0
        }
        None if (0..3).contains(&fd) => 0,
        None => EBADF,
    }
}

/// Notes how far TeX has read an open file.
fn position(mut caller: Caller<'_, HostState>, fd: i32, position: i32) {
    let files = &mut caller.data_mut().files;
    let Some(file) = files.descriptors.get(&fd) else {
        return;
    };
    if matches!(file.source, Source::Project)
        && let Some(path) = in_project(&file.path)
        && let Some(record) = files.reads.get_mut(path)
    {
        let end = usize::try_from(position).map_or(Extent::Whole, Extent::Start);
        record.extent = record.extent.max(end);
    }
}

/// Carries out a command of the document. No other program starts.
fn system(mut caller: Caller<'_, HostState>, command: i32) -> Result<i32> {
    /// Status of a shell that does not find a program, as `system` returns it.
    const NOT_FOUND: i32 = 127 << 8;
    if command == 0 {
        // Whether there is a shell.
        return Ok(1);
    }
    let command = string_up_to(&mut caller, command, MAX_COMMAND)?;
    let status = hlx_shell::run(&command, caller.data_mut())?;
    Ok(status.map_or(NOT_FOUND, |status| status << 8))
}

/// Files for the commands of a document.
impl hlx_shell::Files for HostState {
    type Error = wasmtime::Error;

    fn read(&mut self, name: &str) -> Result<Option<Vec<u8>>> {
        let path = resolve_path(name);
        if self.files.written.contains_key(&path) {
            return Ok(Some(self.output(&path).to_vec()));
        }
        let contents = match in_project(&path) {
            Some(path) => {
                let contents = self.note_read(path)?;
                if let Some(record) = self.files.reads.get_mut(path) {
                    record.extent = Extent::Whole;
                }
                contents
            }
            None => self.tree.read(&path).map_err(fault)?,
        };
        Ok(contents.map(|bytes| bytes.to_vec()))
    }

    fn write(&mut self, name: &str, contents: &[u8]) -> Result<()> {
        let fd = self.open(name, true, false)?;
        let result = Self::write(self, fd, contents);
        self.files.descriptors.remove(&fd);
        self.files.by_command.insert(resolve_path(name));
        result
    }

    fn remove(&mut self, name: &str) -> Result<()> {
        self.files.written.remove(&resolve_path(name));
        Ok(())
    }

    fn request(&mut self, result: &str, job: &str) -> Result<()> {
        if !self.requests.contains_key(result) {
            self.charge(job.len())?;
            self.requests.insert(result.to_owned(), job.to_owned());
        }
        Ok(())
    }
}

fn string_sizes(
    caller: &mut Caller<'_, HostState>,
    strings: &[String],
    count: i32,
    size: i32,
) -> Result<i32> {
    let total: usize = strings.iter().map(|text| text.len() + 1).sum();
    for (address, number) in [(count, strings.len()), (size, total)] {
        let number = u32::try_from(number).unwrap_or(u32::MAX);
        write(caller, address, &number.to_le_bytes())?;
    }
    Ok(0)
}

fn copy_strings(
    caller: &mut Caller<'_, HostState>,
    strings: &[String],
    list: i32,
    buffer: i32,
) -> Result<i32> {
    let (mut list, mut buffer) = (list, buffer);
    for text in strings {
        write(caller, list, &buffer.to_le_bytes())?;
        let mut bytes = text.clone().into_bytes();
        bytes.push(0);
        write(caller, buffer, &bytes)?;
        list = list.wrapping_add(4);
        buffer = buffer.wrapping_add(i32::try_from(bytes.len()).unwrap_or(i32::MAX));
    }
    Ok(0)
}

/// Makes the functions that the engines import. Whatever `module` wants besides, such as pipes and
/// other programs, always fails.
pub(crate) fn linker(module: &Module) -> Result<Linker<HostState>> {
    let mut linker = Linker::<HostState>::new(module.engine());
    linker.allow_shadowing(true);
    for import in module.imports() {
        let ExternType::Func(function) = import.ty() else {
            continue;
        };
        let types: Vec<ValType> = function.results().collect();
        // Only the functions of Emscripten return negative numbers for errors.
        let error = if import.module() == WASI {
            ENOSYS
        } else {
            -ENOSYS
        };
        linker.func_new(
            import.module(),
            import.name(),
            function,
            move |_, _, results| {
                for (result, kind) in results.iter_mut().zip(&types) {
                    *result = match kind {
                        ValType::I32 => Val::I32(error),
                        ValType::I64 => Val::I64(-i64::from(ENOSYS)),
                        _ => return Err(protocol_error("it called an unknown function")),
                    };
                }
                Ok(())
            },
        )?;
    }
    linker.func_wrap(
        "hlx",
        "open",
        |mut caller: Caller<'_, _>, name, write: i32, append: i32| {
            let name = string(&mut caller, name)?;
            HostState::open(caller.data_mut(), &name, write != 0, append != 0)
        },
    )?;
    linker.func_wrap("hlx", "stat", |mut caller: Caller<'_, _>, name, out| {
        let name = string(&mut caller, name)?;
        let (kind, size) = HostState::stat(caller.data_mut(), &name)?;
        let size = i32::try_from(size).unwrap_or(i32::MAX);
        write(&mut caller, out, &size.to_le_bytes())?;
        Ok(kind)
    })?;
    linker.func_wrap("hlx", "fstat", |caller: Caller<'_, HostState>, fd: i32| {
        let size = caller.data().size(fd)?;
        Ok(size.map_or(-1, |size| i32::try_from(size).unwrap_or(i32::MAX)))
    })?;
    linker.func_wrap("hlx", "unlink", |mut caller: Caller<'_, _>, name| {
        let path = resolve_path(&string(&mut caller, name)?);
        let state = HostState::from_caller(&mut caller);
        // The project's own files stay.
        Ok(match state.files.written.remove(&path) {
            Some(_) => 0,
            None => -EPERM,
        })
    })?;
    linker.func_wrap(
        "hlx",
        "watched",
        |caller: Caller<'_, HostState>, fd: i32| {
            let file = caller.data().files.descriptors.get(&fd);
            let watched =
                |file: &Descriptor| in_project(&file.path).is_some() && is_source(&file.path);
            i32::from(file.is_some_and(watched))
        },
    )?;
    linker.func_wrap("hlx", "position", position)?;
    linker.func_wrap("hlx", "safe_point", checkpoint::safe_point)?;
    // The clock of the runtime ends loops that never get to a safe point.
    linker.func_wrap("hlx", "tick", || {})?;

    linker.func_wrap(
        WASI,
        "args_sizes_get",
        |mut caller: Caller<'_, _>, count, size| {
            let strings = HostState::from_caller(&mut caller).arguments.clone();
            string_sizes(&mut caller, &strings, count, size)
        },
    )?;
    linker.func_wrap(
        WASI,
        "args_get",
        |mut caller: Caller<'_, _>, list, buffer| {
            let strings = HostState::from_caller(&mut caller).arguments.clone();
            copy_strings(&mut caller, &strings, list, buffer)
        },
    )?;
    linker.func_wrap(
        WASI,
        "environ_sizes_get",
        |mut caller: Caller<'_, _>, count, size| {
            let strings = HostState::from_caller(&mut caller).environment.clone();
            string_sizes(&mut caller, &strings, count, size)
        },
    )?;
    linker.func_wrap(
        WASI,
        "environ_get",
        |mut caller: Caller<'_, _>, list, buffer| {
            let strings = HostState::from_caller(&mut caller).environment.clone();
            copy_strings(&mut caller, &strings, list, buffer)
        },
    )?;
    linker.func_wrap(
        WASI,
        "clock_time_get",
        |mut caller: Caller<'_, HostState>, _clock: i32, _precision: i64, out: i32| {
            let time = caller.data_mut().time();
            write(&mut caller, out, &time.to_le_bytes())?;
            Ok(0i32)
        },
    )?;
    linker.func_wrap(WASI, "fd_read", fd_read)?;
    linker.func_wrap(WASI, "fd_write", fd_write)?;
    linker.func_wrap(WASI, "fd_seek", fd_seek)?;
    linker.func_wrap(WASI, "fd_close", fd_close)?;
    linker.func_wrap(WASI, "proc_exit", |status: i32| -> Result<()> {
        Err(Signal::Exit(status).into())
    })?;
    linker.func_wrap("env", "emscripten_notify_memory_growth", |_: i32| {})?;
    linker.func_wrap("env", "_emscripten_system", system)?;
    wasi::add_functions(&mut linker)?;
    Ok(linker)
}

impl HostState {
    fn from_caller<'a>(caller: &'a mut Caller<'_, Self>) -> &'a mut Self {
        caller.data_mut()
    }
}

/// Memory of an engine that was started.
pub(crate) fn engine_memory(context: impl AsContext<Data = HostState>) -> Result<Memory> {
    context
        .as_context()
        .data()
        .memory
        .ok_or_else(|| protocol_error("it did not start"))
}

pub(crate) fn set_memory(mut context: impl AsContextMut<Data = HostState>, memory: Memory) {
    context.as_context_mut().data_mut().memory = Some(memory);
}
