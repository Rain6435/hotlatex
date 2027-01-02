//! Pages and checkpoints of a running XeTeX, pdfTeX or LuaHBTeX.
//!
//! TeX keeps its whole state in linear memory, and between two commands it holds nothing on the
//! WebAssembly stack. A copy of the memory from such a safe point is therefore a checkpoint. The
//! first one is a full copy, which lives in the engine's own memory above its heap; the others
//! hold the pages of memory that differ from it. See `tools/xetex-wasm/src/host.c`.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use hlx_backend::CancelToken;
use hlx_backend_tex::TexPageStream;
use wasmtime::{AsContextMut, Caller, Instance, Memory, Store, TypedFunc};

use crate::biber;
use crate::error::WasmTexError;
use crate::host::{
    HostState, SavedFiles, Signal, engine_memory, protocol_error, read_numbers, slice, slice_mut,
};
use crate::project::{Change, WORK, lock};

type Result<T, E = wasmtime::Error> = std::result::Result<T, E>;

/// Bits of the `events` argument of the engine's safe points.
const EVENT_LINE: i32 = 1;
const EVENT_PAGE: i32 = 2;
/// LuaTeX finished a page in the middle of a command, where it can neither pause nor be copied.
const EVENT_PAGE_ONLY: i32 = 4;

/// Typesetting time between two automatic checkpoints.
const CHECKPOINT_INTERVAL: Duration = Duration::from_millis(100);
const MAX_CHECKPOINTS: usize = 32;
/// Size from which a checkpoint takes the place of the full copy, because later ones would have the
/// same differences from it. LuaTeX fills most of its memory only after `\begin{document}`.
const LARGE_CHECKPOINT: usize = 8 << 20;
/// Room for the engine to grow after the first checkpoint, before the copy of its memory.
const HEAP_HEADROOM: u32 = 96 << 20;
/// Space for lists of ranges and pages, after the copy of the memory.
const LIST_SPACE: u32 = 4 << 20;
/// Offset of a second list in that space.
const SECOND_LIST: u32 = 1024;
/// Space for the description of a page, at first and at most.
const FIRST_INFO_SPACE: u32 = 64 << 10;
const MAX_INFO_SPACE: u32 = 16 << 20;
const PAGE: u32 = 4096;
const WASM_PAGE: usize = 65_536;

/// Functions of the engine, besides the usual entry point.
#[derive(Clone)]
struct Functions {
    stack: TypedFunc<(), i32>,
    restore_stack: TypedFunc<i32, ()>,
    resume: TypedFunc<(), ()>,
    flush: TypedFunc<(), ()>,
    positions: TypedFunc<(), ()>,
    heap_end: TypedFunc<(), i32>,
    pending_dvi: TypedFunc<i32, ()>,
    keep_copy: TypedFunc<i32, ()>,
    /// Older engines cannot move the copy.
    copy_address: Option<TypedFunc<(), i32>>,
    copy_moved: Option<TypedFunc<i32, ()>>,
    used_ranges: TypedFunc<(i32, i32), i32>,
    changed_pages: TypedFunc<(i32, i32, i32), i32>,
    written_pages: TypedFunc<i32, i32>,
    /// Only pdfTeX and LuaHBTeX have this.
    page_info: Option<TypedFunc<(i32, i32), i32>>,
}

/// File format in which the engine writes its pages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PageFormat {
    /// XeTeX's variant of DVI.
    Xdv,
    /// DVI for dvips, from pdfTeX.
    Dvi,
    Pdf,
}

impl PageFormat {
    const fn extension(self) -> &'static str {
        match self {
            Self::Xdv => "xdv",
            Self::Dvi => "dvi",
            Self::Pdf => "pdf",
        }
    }
}

/// Pages of the memory with their contents.
#[derive(Default)]
struct Pages {
    addresses: Vec<u32>,
    contents: Vec<u8>,
}

impl Pages {
    /// Copies the pages at `addresses`, each `offset` bytes further on.
    fn read(memory: &[u8], addresses: Vec<u32>, offset: u32) -> Result<Self> {
        let mut contents = Vec::with_capacity(addresses.len() * PAGE as usize);
        for page in &addresses {
            contents.extend_from_slice(slice(memory, page.saturating_add(offset), PAGE)?);
        }
        Ok(Self {
            addresses,
            contents,
        })
    }

    fn is_empty(&self) -> bool {
        self.addresses.is_empty()
    }

    /// Takes over the pages of `other`, in place of its own ones at the same addresses.
    fn overwrite(&mut self, mut other: Self) {
        if other.is_empty() {
            return;
        }
        let known: BTreeSet<u32> = other.addresses.iter().copied().collect();
        let (contents, _) = self.contents.as_chunks::<{ PAGE as usize }>();
        for (page, contents) in self.addresses.iter().zip(contents) {
            if !known.contains(page) {
                other.addresses.push(*page);
                other.contents.extend_from_slice(contents);
            }
        }
        *self = other;
    }

    fn write(&self, memory: &mut [u8], offset: u32) -> Result<()> {
        let (contents, _) = self.contents.as_chunks::<{ PAGE as usize }>();
        for (page, contents) in self.addresses.iter().zip(contents) {
            slice_mut(memory, page.saturating_add(offset), PAGE)?.copy_from_slice(contents);
        }
        Ok(())
    }
}

struct Checkpoint {
    /// Start and end of each part of the memory that was in use.
    ranges: Vec<[u32; 2]>,
    /// Pages that differ from the full copy.
    pages: Pages,
    /// What was in the full copy before this checkpoint became the new one. Earlier checkpoints
    /// need that.
    replaced: Pages,
    /// Whether the last edit was in the next line.
    is_at_edit: bool,
    files: SavedFiles,
    shipped: usize,
    output_end: usize,
    synctex_end: usize,
}

impl Checkpoint {
    /// Bytes of memory that it takes, without small things.
    fn size(&self) -> usize {
        self.pages.contents.len() + self.replaced.contents.len()
    }
}

/// One run of TeX over the document, or what an edit left of it.
pub(crate) struct Pass {
    functions: Option<Functions>,
    stream: TexPageStream,
    /// Name of the output files, as an absolute path without extension.
    output: String,
    format: PageFormat,
    /// Whether the first checkpoint cannot wait for `\begin{document}`, which plain TeX lacks.
    is_plain: bool,
    /// Position of the C stack at safe points.
    stack: Option<i32>,
    /// Where the engine's memory at the first checkpoint is kept.
    copy_address: Option<u32>,
    checkpoints: Vec<Checkpoint>,
    /// Whether the memory has room for checkpoints.
    checkpointing: bool,
    last_checkpoint: Instant,
    /// Last edit, close to which more edits are likely.
    last_edit: Option<Change>,
    pub(crate) shipped: usize,
    output_end: usize,
    synctex_end: usize,
    /// Number of pages after which the engine pauses.
    pub(crate) page_goal: usize,
}

impl Pass {
    pub(crate) fn new(
        stream: TexPageStream,
        job_name: &str,
        format: PageFormat,
        is_plain: bool,
        last_edit: Option<Change>,
    ) -> Self {
        Self {
            functions: None,
            stream,
            output: format!("{WORK}/{job_name}"),
            format,
            is_plain,
            stack: None,
            copy_address: None,
            checkpoints: Vec::new(),
            checkpointing: true,
            last_checkpoint: Instant::now(),
            last_edit,
            shipped: 0,
            output_end: 0,
            synctex_end: 0,
            page_goal: usize::MAX,
        }
    }

    fn functions(&self) -> Result<Functions> {
        self.functions
            .clone()
            .ok_or_else(|| protocol_error("it reached a safe point before its start"))
    }
}

fn pass(state: &mut HostState) -> Result<&mut Pass> {
    state
        .pass
        .as_mut()
        .ok_or_else(|| protocol_error("only TeX makes pages"))
}

/// Looks up the functions of the engine.
pub(crate) fn connect(store: &mut Store<HostState>, instance: &Instance) -> Result<()> {
    macro_rules! function {
        ($name:literal) => {
            instance.get_typed_func(&mut *store, $name)?
        };
    }
    let page_info = match pass(store.data_mut())?.format {
        PageFormat::Xdv | PageFormat::Dvi => None,
        PageFormat::Pdf => Some(function!("hlx_page_info")),
    };
    let functions = Functions {
        stack: function!("hlx_stack"),
        restore_stack: function!("hlx_restore_stack"),
        resume: function!("hlx_resume"),
        flush: function!("hlx_flush"),
        positions: function!("hlx_positions"),
        heap_end: function!("hlx_heap_end"),
        pending_dvi: function!("hlx_pending_dvi"),
        keep_copy: function!("hlx_keep_copy"),
        copy_address: instance
            .get_typed_func(&mut *store, "hlx_copy_address")
            .ok(),
        copy_moved: instance.get_typed_func(&mut *store, "hlx_copy_moved").ok(),
        used_ranges: function!("hlx_used_ranges"),
        changed_pages: function!("hlx_changed_pages"),
        written_pages: function!("hlx_written_pages"),
        page_info,
    };
    pass(store.data_mut())?.functions = Some(functions);
    Ok(())
}

/// Continues at the safe point where the engine was left, or that a checkpoint put back.
pub(crate) fn resume(store: &mut Store<HostState>) -> Result<()> {
    let pass = pass(store.data_mut())?;
    let functions = pass.functions()?;
    let stack = pass
        .stack
        .ok_or_else(|| protocol_error("it was not left at a safe point"))?;
    functions.restore_stack.call(&mut *store, stack)?;
    functions.resume.call(store, ())
}

/// Writes buffered output of the engine.
pub(crate) fn flush(store: &mut Store<HostState>) -> Result<()> {
    pass(store.data_mut())?.functions()?.flush.call(store, ())
}

/// Called by the engine between two commands, if there are `events` or some time has passed.
pub(crate) fn safe_point(mut caller: Caller<'_, HostState>, events: i32) -> Result<()> {
    if caller.data().pass.is_none() {
        return biber::keep(&mut caller);
    }
    // The engine got here, so it could do without the memory that it was denied.
    caller.data_mut().limiter.denied = false;
    let now = Instant::now();
    if events == EVENT_PAGE_ONLY {
        let functions = pass(caller.data_mut())?.functions()?;
        caller.data_mut().watchdog.progress(now);
        return ship(&mut caller, &functions);
    }
    let need_stack = pass(caller.data_mut())?.stack.is_none();
    if need_stack || events != 0 {
        let functions = pass(caller.data_mut())?.functions()?;
        if need_stack {
            let stack = functions.stack.call(&mut caller, ())?;
            pass(caller.data_mut())?.stack = Some(stack);
        }
        if events != 0 {
            caller.data_mut().watchdog.progress(now);
            if events & EVENT_PAGE != 0 {
                ship(&mut caller, &functions)?;
            }
            if pass(caller.data_mut())?.checkpointing
                && let Some(place) = checkpoint_place(&mut caller, &functions, events, now)?
            {
                take_checkpoint(&mut caller, &functions, place)?;
            }
        }
    }
    let pass = pass(caller.data_mut())?;
    let reached = pass.shipped >= pass.page_goal;
    if reached || caller.data().watchdog.is_cancelled() {
        return Err(Signal::Pause.into());
    }
    Ok(())
}

// --- Output ---------------------------------------------------------------------------------------

/// Hands the page that TeX just finished to the stream.
fn ship(caller: &mut Caller<'_, HostState>, functions: &Functions) -> Result<()> {
    let limit = caller.data().limits.pages;
    if pass(caller.data_mut())?.shipped >= limit {
        return Err(Signal::Fault(WasmTexError::PageLimit { limit }).into());
    }
    functions.flush.call(&mut *caller, ())?;
    // The space between the heap and the copy of the memory may be too small.
    let list = match find_copy(&mut *caller, functions)? {
        Some(copy_address) => lists(copy_address).cast_signed(),
        None => functions.heap_end.call(&mut *caller, ())?,
    };
    let end = list.cast_unsigned().saturating_add(16);
    let memory = engine_memory(&mut *caller)?;
    if !reserve(caller, memory, end)? {
        return Err(protocol_error("there is no room behind its heap"));
    }
    functions.pending_dvi.call(&mut *caller, list)?;
    let info = page_info(caller, functions, memory, end)?;

    let (bytes, state) = memory.data_and_store_mut(&mut *caller);
    let pending = read_numbers(bytes, list.cast_unsigned(), 4)?;
    let pass = state.pass.as_ref();
    let pass = pass.ok_or_else(|| protocol_error("only TeX has safe points"))?;
    // The output so far consists of what was written and what TeX still holds in its buffer. Some
    // of the latter may belong to earlier pages.
    let mut xdv = Vec::new();
    let mut skipped = pass.output_end;
    for part in [
        state.output(&format!("{}.{}", pass.output, pass.format.extension())),
        slice(bytes, pending[0], pending[1])?,
        slice(bytes, pending[2], pending[3])?,
    ] {
        xdv.extend_from_slice(part.get(skipped..).unwrap_or_default());
        skipped = skipped.saturating_sub(part.len());
    }
    // SyncTeX renames its file at the end of the document.
    let synctex = state.output(&format!("{}.synctex(busy)", pass.output));
    let synctex_end = synctex.len();
    let synctex = synctex.get(pass.synctex_end..).unwrap_or_default().to_vec();

    if let Some(pass) = state.pass.as_mut() {
        pass.output_end += xdv.len();
        pass.synctex_end = synctex_end;
        pass.shipped += 1;
        match info {
            Some(info) => pass.stream.push_pdf_page(xdv, info, synctex),
            None => pass.stream.push_page(xdv, synctex),
        }
    }
    Ok(())
}

/// Asks an engine that writes PDF about the page. The space from `address` is free.
fn page_info(
    caller: &mut Caller<'_, HostState>,
    functions: &Functions,
    memory: Memory,
    address: u32,
) -> Result<Option<String>> {
    let Some(page_info) = &functions.page_info else {
        return Ok(None);
    };
    let mut capacity = FIRST_INFO_SPACE;
    loop {
        let end = address.saturating_add(capacity);
        if !reserve(caller, memory, end)? {
            return Err(protocol_error("there is no room to describe a page"));
        }
        let arguments = (address.cast_signed(), capacity.cast_signed());
        let length = page_info.call(&mut *caller, arguments)?;
        let length = u32::try_from(length)
            .map_err(|_| protocol_error("it described a page of impossible length"))?;
        if length < capacity {
            let text = slice(memory.data(&*caller), address, length)?;
            return Ok(Some(String::from_utf8_lossy(text).into_owned()));
        }
        if length >= MAX_INFO_SPACE {
            return Err(protocol_error("its description of a page is too long"));
        }
        capacity = length + 1;
    }
}

/// Hands over what an engine wrote to its PDF file after the last page.
pub(crate) fn finish(state: &HostState) {
    if let Some(pass) = &state.pass
        && pass.format == PageFormat::Pdf
    {
        let pdf = state.output(&format!("{}.pdf", pass.output));
        let end = pdf.get(pass.output_end..).unwrap_or_default();
        pass.stream.push_pdf_end(end.to_vec());
    }
}

// --- Checkpoints ----------------------------------------------------------------------------------

/// Why a checkpoint is useful.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Place {
    /// Everything that depends on the `.aux` file starts here.
    Start,
    /// The next line has the last edit, and more are likely there.
    Edit,
    /// Some time after the last one.
    Later,
}

fn checkpoint_place(
    caller: &mut Caller<'_, HostState>,
    functions: &Functions,
    events: i32,
    now: Instant,
) -> Result<Option<Place>> {
    let pass = pass(caller.data_mut())?;
    let is_due = now.duration_since(pass.last_checkpoint) >= CHECKPOINT_INTERVAL;
    if events & EVENT_LINE == 0 && !is_due {
        return Ok(None);
    }
    let has_checkpoints = !pass.checkpoints.is_empty();
    let has_edit = pass.last_edit.is_some();
    if has_checkpoints && !has_edit {
        return Ok(is_due.then_some(Place::Later));
    }
    functions.positions.call(&mut *caller, ())?;

    let state = caller.data();
    let Some(pass) = &state.pass else {
        return Ok(None);
    };
    let mut project = lock(&state.project);
    for (path, position) in state.files.open_sources() {
        if !has_checkpoints {
            let Ok(Some(source)) = project.read(path) else {
                continue;
            };
            let rest = source.get(position..).unwrap_or_default();
            if pass.is_plain || begins_document(rest) {
                return Ok(Some(Place::Start));
            }
            continue;
        }
        let Some(edit) = &pass.last_edit else {
            continue;
        };
        if edit.path != path || edit.offset < position {
            continue;
        }
        let Ok(Some(source)) = project.read(path) else {
            continue;
        };
        let rest = source.get(position..).unwrap_or_default();
        let line = rest.iter().position(|byte| *byte == b'\n');
        let end = position + line.map_or(rest.len() + 1, |line| line + 1);
        if edit.offset < end {
            return Ok(Some(Place::Edit));
        }
    }
    Ok((is_due && has_checkpoints).then_some(Place::Later))
}

fn begins_document(rest: &[u8]) -> bool {
    let line = match rest.iter().position(|&byte| byte == b'\n' || byte == b'\r') {
        Some(end) => &rest[..end],
        None => rest,
    };
    let mut i = 0;
    while i < line.len() {
        match line[i] {
            b'%' => return false,
            b'\\' => {
                let Some(&after) = line.get(i + 1) else {
                    break;
                };
                if matches!(after, b'\\' | b'%') {
                    i += 2;
                    continue;
                }
                if let Some(tail) = line[i..].strip_prefix(b"\\begin") {
                    if tail.trim_ascii_start().starts_with(b"{document}") {
                        return true;
                    }
                    i += 6;
                    continue;
                }
                let word_start = i + 1;
                i += 2;
                if after.is_ascii_alphabetic() {
                    while i < line.len() && line[i].is_ascii_alphabetic() {
                        i += 1;
                    }
                    // `\string\begin{document}` yields characters rather than starting the body.
                    if &line[word_start..i] == b"string" && line.get(i) == Some(&b'\\') {
                        i += 1;
                        if let Some(&next) = line.get(i) {
                            i += 1;
                            if next.is_ascii_alphabetic() {
                                while i < line.len() && line[i].is_ascii_alphabetic() {
                                    i += 1;
                                }
                            }
                        }
                    }
                }
            }
            _ => i += 1,
        }
    }
    false
}

fn take_checkpoint(
    caller: &mut Caller<'_, HostState>,
    functions: &Functions,
    place: Place,
) -> Result<()> {
    functions.flush.call(&mut *caller, ())?;
    let heap_end = functions.heap_end.call(&mut *caller, ())?.cast_unsigned();
    let heap_end = heap_end.next_multiple_of(PAGE);
    let memory = engine_memory(&mut *caller)?;

    let copy_address = find_copy(&mut *caller, functions)?;
    if !pass(caller.data_mut())?.checkpointing {
        return Ok(());
    }
    let (ranges, pages, replaced) = match copy_address {
        None => {
            let address = heap_end.saturating_add(HEAP_HEADROOM);
            let end = address.saturating_mul(2).saturating_add(LIST_SPACE);
            if !reserve(caller, memory, end)? {
                pass(caller.data_mut())?.checkpointing = false;
                return Ok(());
            }
            functions
                .keep_copy
                .call(&mut *caller, address.cast_signed())?;
            pass(caller.data_mut())?.copy_address = Some(address);
            let ranges = used_ranges(caller, functions, memory, address, heap_end)?;
            let bytes = memory.data_mut(&mut *caller);
            for [start, end] in &ranges {
                copy(bytes, *start, address + start, end.saturating_sub(*start))?;
            }
            (ranges, Pages::default(), Pages::default())
        }
        Some(address) => {
            let ranges = used_ranges(caller, functions, memory, address, heap_end)?;
            // The ranges are still where the engine listed them.
            let list = lists(address);
            let count = i32::try_from(ranges.len()).unwrap_or(i32::MAX);
            let arguments = (
                list.cast_signed(),
                count,
                (list + SECOND_LIST).cast_signed(),
            );
            let count = functions.changed_pages.call(&mut *caller, arguments)?;
            let count = list_length(count, 1)?;
            let pages = read_numbers(memory.data(&*caller), list + SECOND_LIST, count)?;
            let bytes = memory.data_mut(&mut *caller);
            let (pages, replaced) = compare(bytes, address, pages, LARGE_CHECKPOINT)?;
            (ranges, pages, replaced)
        }
    };

    let budget = caller.data().limits.checkpoints;
    let files = caller.data_mut().save_files();
    let pass = pass(caller.data_mut())?;
    let added = pages.contents.len() + replaced.contents.len();
    make_space(&mut pass.checkpoints, added, budget);
    pass.checkpoints.push(Checkpoint {
        ranges,
        pages,
        replaced,
        is_at_edit: place == Place::Edit,
        files,
        shipped: pass.shipped,
        output_end: pass.output_end,
        synctex_end: pass.synctex_end,
    });
    pass.stream.checkpoint();
    pass.last_checkpoint = Instant::now();
    Ok(())
}

/// Returns where the copy of the memory is. The engine moves it when its heap gets there, and gives it
/// up if there is no room, with which all checkpoints are lost.
fn find_copy(
    mut context: impl AsContextMut<Data = HostState>,
    functions: &Functions,
) -> Result<Option<u32>> {
    let known = pass(context.as_context_mut().data_mut())?.copy_address;
    let (Some(_), Some(copy_address)) = (known, &functions.copy_address) else {
        return Ok(known);
    };
    let address = copy_address.call(&mut context, ())?.cast_unsigned();
    let found = (address != 0).then_some(address);
    let mut context = context.as_context_mut();
    let pass = pass(context.data_mut())?;
    pass.copy_address = found;
    if found.is_none() {
        pass.checkpoints.clear();
        pass.checkpointing = false;
    }
    Ok(found)
}

fn used_ranges(
    caller: &mut Caller<'_, HostState>,
    functions: &Functions,
    memory: Memory,
    copy_address: u32,
    heap_end: u32,
) -> Result<Vec<[u32; 2]>> {
    let list = lists(copy_address);
    let arguments = (heap_end.cast_signed(), list.cast_signed());
    let count = functions.used_ranges.call(&mut *caller, arguments)?;
    let count = list_length(count, 2)?;
    let numbers = read_numbers(memory.data(&*caller), list, count * 2)?;
    Ok(numbers.as_chunks::<2>().0.to_vec())
}

fn lists(copy_address: u32) -> u32 {
    copy_address.saturating_mul(2)
}

/// Checks the length of a list with `size` numbers per item, which the engine returned.
fn list_length(count: i32, size: u32) -> Result<usize> {
    let limit = (LIST_SPACE - SECOND_LIST) / 4 / size;
    match u32::try_from(count) {
        Ok(count) if count <= limit => Ok(count as usize),
        _ => Err(protocol_error("it returned a list of impossible length")),
    }
}

/// Copies `length` bytes inside the engine's memory.
fn copy(memory: &mut [u8], from: u32, to: u32, length: u32) -> Result<()> {
    slice(memory, from, length)?;
    slice(memory, to, length)?;
    let from = from as usize;
    memory.copy_within(from..from + length as usize, to as usize);
    Ok(())
}

/// Saves the pages that differ from the full copy at `address`. If they take `large` bytes, they go
/// there instead, and what was there is returned second.
fn compare(
    memory: &mut [u8],
    address: u32,
    pages: Vec<u32>,
    large: usize,
) -> Result<(Pages, Pages)> {
    let pages = Pages::read(memory, pages, 0)?;
    if pages.contents.len() < large {
        return Ok((pages, Pages::default()));
    }
    let replaced = Pages::read(memory, pages.addresses.clone(), address)?;
    pages.write(memory, address)?;
    Ok((Pages::default(), replaced))
}

/// Drops the checkpoints that are closest to their neighbours until `added` bytes have space.
fn make_space(checkpoints: &mut Vec<Checkpoint>, added: usize, budget: usize) {
    let mut bytes = added + checkpoints.iter().map(Checkpoint::size).sum::<usize>();
    let mut edited = checkpoints.iter().rposition(|saved| saved.is_at_edit);
    while checkpoints.len() >= MAX_CHECKPOINTS || bytes > budget {
        let gap = |index: &usize| checkpoints[index + 1].shipped - checkpoints[index - 1].shipped;
        // Those that still follow need the full copy that one of them brought.
        let is_free = |index: &usize| {
            Some(*index) != edited
                && (checkpoints[*index].replaced.is_empty()
                    || !checkpoints[index + 1].replaced.is_empty())
        };
        let victim = (1..checkpoints.len().saturating_sub(1))
            .filter(is_free)
            .min_by_key(gap);
        let Some(victim) = victim else {
            return;
        };
        let dropped = checkpoints.remove(victim);
        bytes -= dropped.size();
        edited = edited.map(|index| index - usize::from(victim < index));
        if let Some(next) = checkpoints.get_mut(victim) {
            bytes -= next.size();
            next.replaced.overwrite(dropped.replaced);
            bytes += next.size();
        }
    }
}

/// Goes back to the last checkpoint that the current files would lead to as well. Returns `false`
/// if there is none, in which case the engine has to start again.
pub(crate) fn rewind(store: &mut Store<HostState>, edit: Option<Change>) -> Result<bool> {
    // An engine that fails here must not be used again.
    //
    // The user may have looked at the pages for a long time, which does not count.
    store.data_mut().watchdog.resume(&CancelToken::new());
    store.set_epoch_deadline(1);
    let functions = pass(store.data_mut())?.functions()?;
    find_copy(&mut *store, &functions)?;
    let state = store.data_mut();
    let Some(pass) = state.pass.as_mut() else {
        return Ok(false);
    };
    if edit.is_some() {
        pass.last_edit = edit;
    }
    let mut project = lock(&state.project);
    let mut cached: BTreeMap<String, Option<Arc<[u8]>>> = BTreeMap::new();
    let mut replaced = Vec::new();
    while let Some(checkpoint) = pass.checkpoints.last() {
        let mut valid = true;
        for (path, record) in &checkpoint.files.state.reads {
            let now = match cached.get(path) {
                Some(now) => now,
                None => {
                    let read = project.read(path).map_err(WasmTexError::from);
                    let read = read.map_err(Signal::Fault)?;
                    cached.entry(path.clone()).or_insert(read)
                }
            };
            if !record.allows(now.as_ref()) {
                valid = false;
                break;
            }
        }
        if valid {
            break;
        }
        replaced.extend(pass.checkpoints.pop().map(|checkpoint| checkpoint.replaced));
    }
    drop(project);
    let (Some(address), Some(checkpoint)) = (pass.copy_address, pass.checkpoints.pop()) else {
        return Ok(false);
    };
    let memory = engine_memory(&mut *store)?;
    for pages in replaced {
        pages.write(memory.data_mut(&mut *store), address)?;
    }
    restore(store, &functions, address, &checkpoint)?;
    // The memory may be from before the engine moved the copy.
    if let Some(copy_moved) = &functions.copy_moved {
        copy_moved.call(&mut *store, address.cast_signed())?;
    }

    let state = store.data_mut();
    state.restore_files(&checkpoint.files);
    // From here on, the run depends on the files as they are now.
    let mut project = lock(&state.project);
    for (path, record) in &mut state.files.reads {
        if let Some(now) = cached.get(path) {
            record.contents = now.clone();
        } else if let Ok(now) = project.read(path) {
            record.contents = now;
        }
    }
    drop(project);
    state.watchdog.restart();
    if let Some(pass) = state.pass.as_mut() {
        pass.shipped = checkpoint.shipped;
        pass.output_end = checkpoint.output_end;
        pass.synctex_end = checkpoint.synctex_end;
        pass.last_checkpoint = Instant::now();
        pass.stream.rewind(checkpoint.shipped);
        pass.checkpoints.push(checkpoint);
    }
    Ok(true)
}

fn restore(
    store: &mut Store<HostState>,
    functions: &Functions,
    copy_address: u32,
    checkpoint: &Checkpoint,
) -> Result<()> {
    let list = lists(copy_address);
    let count = functions
        .written_pages
        .call(&mut *store, list.cast_signed())?;
    let count = list_length(count, 1)?;
    let memory = engine_memory(&mut *store)?;
    let written = read_numbers(memory.data(&*store), list, count)?;
    let bytes = memory.data_mut(store);
    let ranges = checkpoint
        .ranges
        .iter()
        .map(|[start, end]| (*start, end.saturating_sub(*start)));
    for (start, length) in ranges.chain(written.into_iter().map(|page| (page, PAGE))) {
        copy(bytes, copy_address.saturating_add(start), start, length)?;
    }
    checkpoint.pages.write(bytes, 0)?;
    Ok(())
}

/// Grows the memory to at least `end` bytes, or returns `false` if it may not get that large.
fn reserve(caller: &mut Caller<'_, HostState>, memory: Memory, end: u32) -> Result<bool> {
    let missing = (end as usize).saturating_sub(memory.data_size(&*caller));
    if missing == 0 {
        return Ok(true);
    }
    caller.data_mut().limiter.by_host = true;
    let grown = memory.grow(&mut *caller, missing.div_ceil(WASM_PAGE) as u64);
    caller.data_mut().limiter.by_host = false;
    Ok(grown.is_ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_start_of_the_document_is_found() {
        assert!(begins_document(b"  \\begin {document}\nx"));
        assert!(begins_document(b"x \\begin{document}"));
        assert!(begins_document(
            b"\\documentclass{article}\\begin{document}Hello"
        ));
        assert!(begins_document(b"\\usepackage{amsmath} \\begin{document}"));
        assert!(begins_document(b"\\input{preamble} \\begin{document}"));
        assert!(begins_document(b"\\begin{document}\r\n"));
        assert!(begins_document(b"\\begin{document} % trailing comment"));
        assert!(begins_document(b"\\% \\begin{document}"));
        assert!(begins_document(b"\\\\\\begin{document}"));
        assert!(begins_document(b"caf\xc3\xa9 \\begin{document}"));

        assert!(!begins_document(b"\\begin{documents}"));
        assert!(!begins_document(b"\\beginx{document}"));
        assert!(!begins_document(b"\\mybegin{document}"));
        assert!(!begins_document(b"\\input{preamble}"));
        assert!(!begins_document(
            b"\\documentclass{article}\n\\begin{document}"
        ));
        assert!(!begins_document(b"% \\begin{document}"));
        assert!(!begins_document(
            b"\\documentclass{article} % \\begin{document}"
        ));
        assert!(!begins_document(b"\\\\% \\begin{document}"));
        assert!(!begins_document(b"\\\\begin{document}"));
        assert!(!begins_document(b"\\string\\begin{document}"));
    }

    #[test]
    fn impossible_lists_are_refused() {
        assert_eq!(list_length(3, 2).unwrap(), 3);
        assert!(list_length(-1, 1).is_err());
        assert!(list_length(i32::MAX, 1).is_err());
        assert!(copy(&mut [0; 16], 8, 0, 9).is_err());
        assert!(copy(&mut [0; 16], 0, u32::MAX, 1).is_err());
    }
    /// Memory of eight pages with a full copy behind it.
    const COPY: u32 = 8 * PAGE;

    fn set(memory: &mut [u8], page: usize, value: u8) {
        memory[page * PAGE as usize..][..PAGE as usize].fill(value);
    }

    fn values(memory: &[u8]) -> Vec<u8> {
        let pages = memory[..COPY as usize].chunks(PAGE as usize);
        pages.map(|page| page[7]).collect()
    }

    fn checkpoint(memory: &mut [u8], shipped: usize, large: usize) -> Checkpoint {
        let changed = |page: &u32| {
            let start = *page as usize;
            memory[start] != memory[start + COPY as usize]
        };
        let pages: Vec<u32> = (0..8).map(|page| page * PAGE).filter(changed).collect();
        let (pages, replaced) = compare(memory, COPY, pages, large).unwrap();
        Checkpoint {
            ranges: Vec::new(),
            pages,
            replaced,
            is_at_edit: shipped == 3,
            files: SavedFiles::default(),
            shipped,
            output_end: 0,
            synctex_end: 0,
        }
    }

    #[test]
    fn any_checkpoint_can_be_restored_after_others_became_the_full_copy() {
        for budget in [4, 9, 14, 100] {
            let mut memory = vec![0; 2 * COPY as usize];
            let mut checkpoints = Vec::new();
            let mut states = Vec::new();
            // Some change few pages, others many.
            for (step, pages) in [0..0, 0..1, 0..6, 6..7, 2..8, 5..6, 0..7, 3..4, 0..1]
                .into_iter()
                .enumerate()
            {
                for page in pages {
                    set(&mut memory, page, step as u8 * 10 + page as u8);
                }
                let saved = checkpoint(&mut memory, step, 4 * PAGE as usize);
                make_space(&mut checkpoints, saved.size(), budget * PAGE as usize);
                checkpoints.push(saved);
                states.push(values(&memory));
            }
            let kept: Vec<usize> = checkpoints.iter().map(|saved| saved.shipped).collect();
            assert!(kept.starts_with(&[0]) && kept.ends_with(&[8]), "{kept:?}");
            assert!(kept.contains(&3), "the one at the edit is lost: {kept:?}");
            assert_eq!(kept.len() == 9, budget == 100, "{kept:?}");
            while let Some(saved) = checkpoints.pop() {
                memory.copy_within(COPY as usize.., 0);
                saved.pages.write(&mut memory, 0).unwrap();
                assert_eq!(values(&memory), states[saved.shipped], "{budget} {kept:?}");
                saved.replaced.write(&mut memory, COPY).unwrap();
            }
        }
    }
}
